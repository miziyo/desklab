//! Resource monitor: memory and CPU of labdesk and every process it started (agents, MCP
//! servers, reviewers), event-loop lag, database size; plus database backups.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// Worst scheduling delay seen by a 1-second ticker: this minute and the last.
#[derive(Default)]
pub struct Lag {
    current: AtomicU64,
    previous: AtomicU64,
}

impl Lag {
    /// Ticks once a second and records how late each tick woke up.
    pub async fn run(&self) {
        let mut ticks = 0u32;
        loop {
            let start = Instant::now();
            tokio::time::sleep(Duration::from_secs(1)).await;
            let late = start.elapsed().saturating_sub(Duration::from_secs(1)).as_millis() as u64;
            self.current.fetch_max(late, Ordering::Relaxed);
            ticks += 1;
            if ticks % 60 == 0 {
                self.previous.store(self.current.swap(0, Ordering::Relaxed), Ordering::Relaxed);
            }
        }
    }

    /// Worst delay in the last one to two minutes, in ms.
    pub fn worst_ms(&self) -> u64 {
        self.current.load(Ordering::Relaxed).max(self.previous.load(Ordering::Relaxed))
    }
}

pub struct ProcInfo {
    pub pid: u32,
    pub depth: usize,
    pub name: String,
    pub detail: String,
    pub memory: u64,
    /// Percent of the whole machine (all cores).
    pub cpu: f32,
}

/// labdesk's process and all its descendants, parents before children. CPU needs two samples,
/// so this takes about `sample` to run. Blocking: call it on the blocking pool.
pub fn process_tree(sys: &Mutex<System>, sample: Duration) -> (Vec<ProcInfo>, u64, u64) {
    let kind = ProcessRefreshKind::nothing().with_cpu().with_memory().with_cmd(UpdateKind::OnlyIfNotSet);
    let mut sys = sys.lock().unwrap();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    std::thread::sleep(sample);
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    sys.refresh_memory();
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f32;

    let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
    for (pid, p) in sys.processes() {
        if let Some(parent) = p.parent() {
            children.entry(parent).or_default().push(*pid);
        }
    }
    let mut out = Vec::new();
    let mut stack = vec![(Pid::from_u32(std::process::id()), 0usize)];
    while let Some((pid, depth)) = stack.pop() {
        let Some(p) = sys.process(pid) else { continue };
        let name = p.name().to_string_lossy().into_owned();
        // A short hint of what the process is: its arguments, without paths.
        let detail = p
            .cmd()
            .iter()
            .skip(1)
            .map(|a| {
                let a = a.to_string_lossy();
                a.rsplit(['\\', '/']).next().unwrap_or(&a).to_owned()
            })
            .filter(|a| !a.is_empty())
            .take(4)
            .collect::<Vec<_>>()
            .join(" ");
        out.push(ProcInfo { pid: pid.as_u32(), depth, name, detail, memory: p.memory(), cpu: p.cpu_usage() / cores });
        if depth < 8 {
            let mut kids = children.get(&pid).cloned().unwrap_or_default();
            kids.sort();
            for k in kids.into_iter().rev() {
                stack.push((k, depth + 1));
            }
        }
    }
    (out, sys.used_memory(), sys.total_memory())
}

fn file_len(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

pub fn backup_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("backup")
}

/// Backups in the backup folder, newest first: (file name, bytes, modified ms).
pub fn list_backups(data_dir: &Path) -> Vec<(String, u64, i64)> {
    let mut out: Vec<(String, u64, i64)> = std::fs::read_dir(backup_dir(data_dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".db") {
                return None;
            }
            let meta = e.metadata().ok()?;
            let ms = meta
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_millis() as i64;
            Some((name, meta.len(), ms))
        })
        .collect();
    out.sort_by(|a, b| b.2.cmp(&a.2));
    out
}

/// Keep the newest `keep` automatic backups (and their settings copies); delete older ones.
/// Backups made by hand are never deleted.
pub fn prune_auto_backups(data_dir: &Path, keep: usize) {
    let autos: Vec<_> = list_backups(data_dir).into_iter().filter(|b| b.0.starts_with("auto-")).collect();
    for (name, _, _) in autos.into_iter().skip(keep) {
        let db = backup_dir(data_dir).join(&name);
        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_file(db.with_extension("settings.json"));
    }
}

/// JSON for the monitor panel.
pub fn report(procs: &[ProcInfo], used: u64, total: u64, lag_ms: u64, data_dir: &Path) -> Value {
    const MB: f64 = 1024.0 * 1024.0;
    let mine: u64 = procs.iter().map(|p| p.memory).sum();
    let db = data_dir.join("labdesk.db");
    json!({
        "type": "monitor",
        "processes": procs.iter().map(|p| json!({
            "pid": p.pid,
            "depth": p.depth,
            "name": p.name,
            "detail": p.detail,
            "memoryMb": (p.memory as f64 / MB).round(),
            "cpu": (p.cpu * 10.0).round() / 10.0,
        })).collect::<Vec<_>>(),
        "totalMb": (mine as f64 / MB).round(),
        "cpu": ((procs.iter().map(|p| p.cpu).sum::<f32>()) * 10.0).round() / 10.0,
        "systemUsedMb": (used as f64 / MB).round(),
        "systemTotalMb": (total as f64 / MB).round(),
        "lagMs": lag_ms,
        "dbMb": ((file_len(&db) + file_len(&db.with_extension("db-wal"))) as f64 / MB * 10.0).round() / 10.0,
        "backups": list_backups(data_dir).iter().take(20).map(|(name, size, ms)| json!({
            "name": name,
            "mb": (*size as f64 / MB * 10.0).round() / 10.0,
            "ts": ms,
        })).collect::<Vec<_>>(),
        "backupDir": backup_dir(data_dir),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_keeps_newest_auto_and_all_manual() {
        let dir = std::env::temp_dir().join(format!("labdesk-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(backup_dir(&dir)).unwrap();
        let base = std::time::SystemTime::now() - Duration::from_secs(3600);
        let touch = |name: &str, age: u64| {
            let p = backup_dir(&dir).join(name);
            let f = std::fs::File::create(&p).unwrap();
            f.set_modified(base - Duration::from_secs(age)).unwrap();
        };
        for i in 0..9 {
            touch(&format!("auto-labdesk-{i}.db"), i * 10);
            touch(&format!("auto-labdesk-{i}.settings.json"), i * 10);
        }
        touch("labdesk-manual.db", 1000);
        prune_auto_backups(&dir, 7);
        let names: Vec<String> = list_backups(&dir).into_iter().map(|b| b.0).collect();
        assert_eq!(names.len(), 8, "{names:?}");
        assert!(names.contains(&"labdesk-manual.db".to_owned()));
        assert!(!names.contains(&"auto-labdesk-8.db".to_owned()), "oldest auto backups go");
        assert!(!backup_dir(&dir).join("auto-labdesk-8.settings.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
