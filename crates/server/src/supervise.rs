//! `labdesk --supervise [HOME]`: keeps labdesk running. It replaces scripts/watchdog.ps1 (a
//! PowerShell process of about 90 MB) with a small loop in this same program. It starts no async
//! runtime and no threads.
//!
//! - HOME is the folder with start.cmd (start.sh on macOS and Linux; default: the folder above
//!   this exe's `bin`).
//! - Runs that script and waits for labdesk to stop.
//! - Stops on its own when labdesk exits normally (code 0) or when watchdog.stop exists.
//! - Otherwise starts labdesk again after 10 s. Before each start, the old server.log becomes
//!   server.prev.log, so the reason for a crash is kept.
//! - After a stop with an error, server.log is also copied to `server.crash-<UTC time>.log`
//!   (newest 5 kept), because server.prev.log is replaced at the next start or install. The
//!   restart entry names the copy (`log`).
//! - Exit code 75 (`selfupdate::RESTART_CODE`): labdesk installed a new version; it starts again
//!   at once and this does not count as a crash.
//! - More than 3 stops within one minute: it gives up (something is wrong at start).
//! - Records every restart in watchdog.json (the app shows it in Settings -> storage). The file
//!   has the same form as the PowerShell watchdog wrote.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde_json::{Value, json};

const KEEP_RESTARTS: usize = 20;
const KEEP_CRASH_LOGS: usize = 5;

pub fn run(home: Option<String>) -> Result<()> {
    let home = match home {
        Some(h) => PathBuf::from(h),
        None => {
            let exe = std::env::current_exe().context("own path")?;
            exe.parent().and_then(Path::parent).context("no folder above bin")?.to_path_buf()
        }
    };
    let start = home.join(labdesk_core::setup::START_SCRIPT);
    let log = home.join("server.log");
    let prev = home.join("server.prev.log");
    let state = home.join("watchdog.json");
    let stop_flag = home.join("watchdog.stop");

    // One supervisor per folder: the lock file stays open (not shared) while this one runs.
    let Some(_lock) = lock(&home.join("watchdog.lock")) else { return Ok(()) };

    let mut restarts: Vec<Value> = std::fs::read_to_string(&state)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(t.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| match v.get("restarts") {
            Some(Value::Array(a)) => Some(a.clone()),
            Some(o @ Value::Object(_)) => Some(vec![o.clone()]),
            _ => None,
        })
        .unwrap_or_default();
    let mut recent: Vec<Instant> = Vec::new();
    loop {
        if stop_flag.exists() {
            let _ = std::fs::remove_file(&stop_flag);
            save(&state, &restarts, false, "stopped");
            break;
        }
        // Also after a restart, so the note does not stay "restarting" while labdesk runs.
        save(&state, &restarts, false, "running");
        if log.exists() {
            let _ = std::fs::rename(&log, &prev).or_else(|_| std::fs::copy(&log, &prev).map(|_| ()));
        }
        let started = Instant::now();
        let code = run_once(&start);
        if stop_flag.exists() {
            let _ = std::fs::remove_file(&stop_flag);
            save(&state, &restarts, false, "stopped");
            break;
        }
        if code == 0 {
            save(&state, &restarts, false, "stopped normally");
            break;
        }
        // Item 4-62 stage 6: the server installed a new version: start it now, not as a crash.
        if code == i64::from(labdesk_core::selfupdate::RESTART_CODE) {
            restarts.push(json!({ "at": iso_now(), "code": code, "ranSeconds": started.elapsed().as_secs(), "update": true }));
            if restarts.len() > KEEP_RESTARTS {
                restarts.drain(..restarts.len() - KEEP_RESTARTS);
            }
            continue;
        }
        let now = Instant::now();
        recent.push(now);
        recent.retain(|t| now.duration_since(*t) <= Duration::from_secs(60));
        let mut entry = json!({ "at": iso_now(), "code": code, "ranSeconds": started.elapsed().as_secs() });
        if let Some(name) = keep_crash_log(&home, &log) {
            entry["log"] = json!(name);
        }
        restarts.push(entry);
        if restarts.len() > KEEP_RESTARTS {
            restarts.drain(..restarts.len() - KEEP_RESTARTS);
        }
        if recent.len() > 3 {
            save(&state, &restarts, true, "gave up: more than 3 stops within one minute");
            break;
        }
        save(&state, &restarts, false, "restarting");
        std::thread::sleep(Duration::from_secs(10));
    }
    Ok(())
}

/// Run the start script with no window and return its exit code (-1 when it could not start).
fn run_once(start: &Path) -> i64 {
    let mut cmd = std::process::Command::new(if cfg!(windows) { "cmd.exe" } else { "sh" });
    // Item 4-62 stage 6: the server knows it may stop for an update and be started again here.
    cmd.env(labdesk_core::selfupdate::SUPERVISED_ENV, "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // cmd /c ""C:\path with spaces\start.cmd"": the outer quotes are cmd's own.
        cmd.raw_arg(format!("/c \"\"{}\"\"", start.display())).creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    cmd.arg(start);
    match cmd.status() {
        Ok(s) => s.code().map(i64::from).unwrap_or(-1),
        Err(e) => {
            eprintln!("supervise: cannot run {}: {e}", start.display());
            -1
        }
    }
}

/// Copy server.log to `server.crash-<UTC time>.log` and remove the oldest copies beyond
/// `KEEP_CRASH_LOGS`. Returns the copy's file name.
fn keep_crash_log(home: &Path, log: &Path) -> Option<String> {
    if !log.exists() {
        return None;
    }
    let name = crash_log_name(&iso_now());
    std::fs::copy(log, home.join(&name)).ok()?;
    let names: Vec<String> = std::fs::read_dir(home)
        .map(|d| d.filter_map(|e| e.ok()).filter_map(|e| e.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    for old in crash_logs_to_remove(&names, KEEP_CRASH_LOGS) {
        let _ = std::fs::remove_file(home.join(old));
    }
    Some(name)
}

/// 2026-11-22T10:51:35Z -> server.crash-20261122-105135Z.log (sorts by time).
fn crash_log_name(iso: &str) -> String {
    let digits: String = iso.chars().filter(char::is_ascii_digit).collect();
    let split = 8.min(digits.len());
    format!("server.crash-{}-{}Z.log", &digits[..split], &digits[split..])
}

/// The crash-log copies beyond the newest `keep`. Other files are never listed.
fn crash_logs_to_remove(names: &[String], keep: usize) -> Vec<String> {
    let mut logs: Vec<&String> = names.iter().filter(|n| n.starts_with("server.crash-") && n.ends_with(".log")).collect();
    logs.sort();
    let extra = logs.len().saturating_sub(keep);
    logs.into_iter().take(extra).cloned().collect()
}

fn lock(path: &Path) -> Option<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
    }
    let file = o.open(path).ok()?;
    // Elsewhere an open file is not exclusive: take an advisory lock (released when it closes).
    // Only another holder stops this one; a folder without locks still gets a supervisor.
    #[cfg(not(windows))]
    if let Err(std::fs::TryLockError::WouldBlock) = file.try_lock() {
        return None;
    }
    Some(file)
}

fn save(path: &Path, restarts: &[Value], gave_up: bool, note: &str) {
    let v = json!({ "restarts": restarts, "gaveUp": gave_up, "note": note, "updated": iso_now() });
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_string_pretty(&v).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// UTC time as ISO 8601, for example 2026-11-18T13:05:09Z.
fn iso_now() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    iso_utc(secs)
}

fn iso_utc(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    #[test]
    fn iso_dates() {
        assert_eq!(super::iso_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(super::iso_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(super::iso_utc(1_795_000_000), "2026-11-18T11:06:40Z");
    }

    #[test]
    fn crash_log_names_and_pruning() {
        assert_eq!(super::crash_log_name("2026-11-22T10:51:35Z"), "server.crash-20261122-105135Z.log");
        let names: Vec<String> = [
            "server.log",
            "server.prev.log",
            "server.crash-20261122-105135Z.log",
            "server.crash-20261118-144819Z.log",
            "server.crash-20261123-000000Z.log",
            "server.crash-notes.txt",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(super::crash_logs_to_remove(&names, 2), vec!["server.crash-20261118-144819Z.log".to_string()]);
        assert!(super::crash_logs_to_remove(&names, 5).is_empty());
    }
}
