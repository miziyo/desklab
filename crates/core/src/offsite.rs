//! A copy of the daily backup in a folder outside this disk: a cloud sync folder (Google Drive,
//! OneDrive, Dropbox; their desktop app uploads it, labdesk never signs in), a USB disk or a
//! network share. Once a week the newest copy is restored into a temporary folder and checked
//! against the counts saved beside it.
//!
//! Item 4-62 stage 2: an add-on. It does nothing (no job, no notice) until a folder is set.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::{Result, anyhow};
use labdesk_store::BackupCounts;
use serde_json::{Value, json};

use super::{AppState, make_backup, monitor};

/// Daily copies kept, then one a week for this many weeks.
const KEEP_DAILY: usize = 7;
const KEEP_WEEKS: i64 = 4;
const WEEK_MS: i64 = 7 * 86_400_000;

/// Settings (settings.json `offsite`).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OffsiteSettings {
    /// The full folder path, e.g. `G:\내 드라이브\labdesk-backup`. None: off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// Copy each day's automatic backup, and test a restore weekly.
    #[serde(default = "yes")]
    pub auto: bool,
}

fn yes() -> bool {
    true
}

impl Default for OffsiteSettings {
    fn default() -> Self {
        OffsiteSettings { dir: None, auto: true }
    }
}

impl OffsiteSettings {
    pub(crate) fn load(state: &AppState) -> OffsiteSettings {
        state.read_setting("offsite").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
    }
}

/// What happened last (data_dir/offsite.json).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OffsiteStatus {
    #[serde(default)]
    pub copied_at: Option<i64>,
    #[serde(default)]
    pub copied_file: Option<String>,
    #[serde(default)]
    pub copy_error: Option<String>,
    /// When the last copy failed; an automatic retry waits an hour after it.
    #[serde(default)]
    pub copy_failed_at: Option<i64>,
    #[serde(default)]
    pub tested_at: Option<i64>,
    #[serde(default)]
    pub test_ok: Option<bool>,
    #[serde(default)]
    pub test_note: Option<String>,
}

fn status_path(state: &AppState) -> PathBuf {
    state.data_dir.join("offsite.json")
}

pub(crate) fn load_status(state: &AppState) -> OffsiteStatus {
    std::fs::read_to_string(status_path(state)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_status(state: &AppState, s: &OffsiteStatus) {
    let _ = std::fs::write(status_path(state), serde_json::to_string(s).unwrap_or_default());
}

/// A likely sync folder, shown as a suggestion only (nothing runs until the user saves it).
pub(crate) fn suggest_dir() -> Option<String> {
    let home = super::home_dir();
    // The OneDrive app sets these; personal first, then work or school.
    let onedrive = ["OneDriveConsumer", "OneDrive", "OneDriveCommercial"].iter().find_map(std::env::var_os).map(PathBuf::from);
    // macOS puts Google Drive, OneDrive and Dropbox under ~/Library/CloudStorage.
    let cloud: Vec<String> = home
        .as_ref()
        .and_then(|h| std::fs::read_dir(h.join("Library").join("CloudStorage")).ok())
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    sync_candidates(cfg!(windows), home.as_deref(), onedrive.as_deref(), &cloud)
        .into_iter()
        .find(|p| p.is_dir())
        .map(|p| p.join("labdesk-backup").to_string_lossy().into_owned())
}

/// Sync folders to look for, best first. Google Drive comes first so a PC that already used it
/// keeps the same suggestion: on Windows its desktop app shows "내 드라이브" or "My Drive" at the
/// root of its drive letter. `cloud` is the list of ~/Library/CloudStorage entries (macOS).
fn sync_candidates(windows: bool, home: Option<&std::path::Path>, onedrive: Option<&std::path::Path>, cloud: &[String]) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if windows {
        for letter in 'D'..='Z' {
            for name in ["내 드라이브", "My Drive"] {
                v.push(PathBuf::from(format!("{letter}:\\{name}")));
            }
        }
    }
    if let Some(h) = home {
        let cs = h.join("Library").join("CloudStorage");
        let mut names: Vec<&String> = cloud.iter().collect();
        names.sort();
        for n in names.iter().filter(|n| n.starts_with("GoogleDrive")) {
            v.push(cs.join(n).join("My Drive"));
            v.push(cs.join(n).join("내 드라이브"));
        }
        for prefix in ["OneDrive", "Dropbox"] {
            v.extend(names.iter().filter(|n| n.starts_with(prefix)).map(|n| cs.join(n)));
        }
    }
    v.extend(onedrive.map(|p| p.to_path_buf()));
    if let Some(h) = home {
        v.push(h.join("Dropbox"));
    }
    v
}

/// `labdesk-20261118-150324.db.gz` -> the stamp `20261118-150324`.
pub(crate) fn copy_stamp(name: &str) -> Option<&str> {
    let stamp = name.strip_prefix("labdesk-")?.strip_suffix(".db.gz")?;
    let ok = stamp.len() == 15 && stamp.as_bytes()[8] == b'-' && stamp.bytes().enumerate().all(|(i, b)| i == 8 || b.is_ascii_digit());
    ok.then_some(stamp)
}

/// Days since 1970 of a stamp's date (for weeks; the time of day does not matter).
fn stamp_day(stamp: &str) -> Option<i64> {
    let (y, m, d) = (stamp[0..4].parse::<i64>().ok()?, stamp[4..6].parse::<i64>().ok()?, stamp[6..8].parse::<i64>().ok()?);
    super::iso_utc_ms(&format!("{y:04}-{m:02}-{d:02}T00:00:00Z")).map(|ms| ms / 86_400_000)
}

/// Which copies to remove: keep the newest `KEEP_DAILY`, then the newest of each week for
/// `KEEP_WEEKS` weeks before `now_day`. Names that are not labdesk copies are never listed.
pub(crate) fn to_prune(names: &[String], now_day: i64) -> Vec<String> {
    let mut copies: Vec<(&str, &String)> = names.iter().filter_map(|n| copy_stamp(n).map(|s| (s, n))).collect();
    copies.sort_by(|a, b| b.0.cmp(a.0));
    let mut weeks_kept: Vec<i64> = Vec::new();
    let mut out = Vec::new();
    for (i, (stamp, name)) in copies.iter().enumerate() {
        if i < KEEP_DAILY {
            continue;
        }
        let Some(day) = stamp_day(stamp) else { continue };
        let week = day.div_euclid(7);
        if now_day - day <= KEEP_WEEKS * 7 && !weeks_kept.contains(&week) {
            weeks_kept.push(week);
            continue;
        }
        out.push((*name).clone());
    }
    out
}

fn check_folder(dir: &str) -> Result<PathBuf> {
    let p = PathBuf::from(dir);
    let parent = p.parent().ok_or_else(|| anyhow!("폴더 경로가 아닙니다: {dir}"))?;
    if !parent.is_dir() {
        return Err(anyhow!("{}가 없습니다. 동기화 앱(Google Drive, OneDrive 등)이 켜져 있는지, 외장 디스크가 꽂혀 있는지 확인하세요", parent.display()));
    }
    std::fs::create_dir_all(&p)?;
    Ok(p)
}

/// Copy one backup (the newest, or a new one when `fresh`) to the offsite folder. Any failure,
/// a missing folder included (USB disk unplugged), is saved in the status with its time.
pub(crate) async fn copy_now(state: &Arc<AppState>, fresh: bool) -> Result<String> {
    let r = copy_inner(state, fresh).await;
    if let Err(e) = &r {
        let mut status = load_status(state);
        status.copy_error = Some(format!("{e:#}"));
        status.copy_failed_at = Some(super::now_ms_u64() as i64);
        save_status(state, &status);
    }
    r
}

async fn copy_inner(state: &Arc<AppState>, fresh: bool) -> Result<String> {
    let settings = OffsiteSettings::load(state);
    let dir = settings.dir.clone().ok_or_else(|| anyhow!("외부 백업 폴더를 먼저 정하세요"))?;
    let dir = check_folder(&dir)?;
    if fresh {
        make_backup(state, false).await?;
    }
    let (name, _, _) = monitor::list_backups(&state.data_dir).into_iter().next().ok_or_else(|| anyhow!("복사할 백업이 없습니다"))?;
    let src = monitor::backup_dir(&state.data_dir).join(&name);
    let stem = name.trim_start_matches("auto-").trim_end_matches(".db").to_owned();
    let (dir2, src2, stem2) = (dir.clone(), src.clone(), stem.clone());
    let result = tokio::task::spawn_blocking(move || -> Result<(BackupCounts, u64)> {
        let counts = labdesk_store::backup_counts(&src2)?;
        if counts.integrity != "ok" {
            return Err(anyhow!("백업 파일 검사 실패: {}", counts.integrity));
        }
        let gz = dir2.join(format!("{stem2}.db.gz"));
        let partial = dir2.join(format!("{stem2}.db.gz.partial"));
        let size = labdesk_store::gzip_file(&src2, &partial)?;
        std::fs::rename(&partial, &gz)?;
        let settings = src2.with_extension("settings.json");
        if settings.is_file() {
            let _ = std::fs::copy(&settings, dir2.join(format!("{stem2}.settings.json")));
        }
        Ok((counts, size))
    })
    .await?;
    let (counts, size) = result?;
    let mut status = load_status(state);
    let manifest = json!({
        "file": format!("{stem}.db.gz"),
        "source": name,
        "bytes": std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0),
        "gzBytes": size,
        "counts": counts,
        "app": env!("CARGO_PKG_VERSION"),
        "createdAt": super::now_ms_u64(),
    });
    std::fs::write(dir.join(format!("{stem}.json")), serde_json::to_string_pretty(&manifest)?)?;
    let names: Vec<String> = std::fs::read_dir(&dir)?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    let today = (super::now_ms_u64() as i64) / 86_400_000;
    for old in to_prune(&names, today) {
        let stem = old.trim_end_matches(".db.gz");
        for f in [old.clone(), format!("{stem}.json"), format!("{stem}.settings.json")] {
            let _ = std::fs::remove_file(dir.join(f));
        }
    }
    status.copied_at = Some(super::now_ms_u64() as i64);
    status.copied_file = Some(format!("{stem}.db.gz"));
    status.copy_error = None;
    status.copy_failed_at = None;
    save_status(state, &status);
    Ok(format!("{stem}.db.gz ({:.1} MB)", size as f64 / 1e6))
}

/// Restore the newest offsite copy into a temporary folder and compare it with its manifest.
pub(crate) async fn restore_test(state: &Arc<AppState>) -> Result<String> {
    let settings = OffsiteSettings::load(state);
    let dir = PathBuf::from(settings.dir.clone().ok_or_else(|| anyhow!("외부 백업 폴더를 먼저 정하세요"))?);
    let work = state.data_dir.join("restore-test");
    let work2 = work.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<String> {
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .map_err(|e| anyhow!("{}를 읽지 못했습니다: {e}", dir.display()))?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| copy_stamp(n).is_some())
            .collect();
        names.sort();
        let newest = names.pop().ok_or_else(|| anyhow!("외부 백업 폴더에 백업이 없습니다"))?;
        let stem = newest.trim_end_matches(".db.gz");
        let manifest: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(format!("{stem}.json")))?)?;
        let want: BackupCounts = serde_json::from_value(manifest["counts"].clone())?;
        let _ = std::fs::remove_dir_all(&work2);
        std::fs::create_dir_all(&work2)?;
        let db = work2.join("restored.db");
        let r = (|| -> Result<String> {
            labdesk_store::gunzip_file(&dir.join(&newest), &db)?;
            let got = labdesk_store::backup_counts(&db)?;
            if got.integrity != "ok" {
                return Err(anyhow!("{newest}: 무결성 검사 실패 ({})", got.integrity));
            }
            if got != want {
                return Err(anyhow!("{newest}: 복원한 내용이 기록과 다릅니다 (세션 {}/{}, 메시지 {}/{}, 기억 {}/{})", got.sessions, want.sessions, got.events, want.events, got.memories, want.memories));
            }
            Ok(format!("{newest}: 복원 확인 (세션 {}, 메시지 {}, 기억 {})", got.sessions, got.events, got.memories))
        })();
        let _ = std::fs::remove_dir_all(&work2);
        r
    })
    .await?;
    let mut status = load_status(state);
    status.tested_at = Some(super::now_ms_u64() as i64);
    status.test_ok = Some(result.is_ok());
    status.test_note = Some(match &result {
        Ok(t) => t.clone(),
        Err(e) => format!("{e:#}"),
    });
    save_status(state, &status);
    let _ = work;
    result
}

pub(crate) fn frame(state: &AppState) -> Value {
    let s = OffsiteSettings::load(state);
    json!({
        "type": "offsite",
        "dir": s.dir,
        "auto": s.auto,
        "suggested": suggest_dir(),
        "status": load_status(state),
        "busy": state.offsite_busy.load(Ordering::SeqCst),
    })
}

/// Run one job (copy or test) at a time and tell every page.
pub(crate) async fn run_job(state: &Arc<AppState>, test: bool, fresh: bool, auto: bool) {
    if state.offsite_busy.swap(true, Ordering::SeqCst) {
        return;
    }
    state.broadcast_all(frame(state));
    let r = if test { restore_test(state).await } else { copy_now(state, fresh).await };
    state.offsite_busy.store(false, Ordering::SeqCst);
    match (&r, auto) {
        (Ok(_), true) => {}
        (Ok(t), false) => state.broadcast_all(json!({ "type": "notice", "text": format!("☁️ {}", if test { t.clone() } else { format!("외부 백업 폴더에 복사했습니다: {t}") }) })),
        (Err(e), _) => {
            let what = if test { "외부 백업 복원 시험" } else { "외부 백업 복사" };
            tracing::warn!("{what}: {e:#}");
            state.broadcast_all(json!({ "type": "notice", "text": format!("☁️ {what}에 실패했습니다: {e:#}") }));
        }
    }
    state.broadcast_all(frame(state));
}

/// From the 5-minute loop, after the daily backup: copy a new automatic backup once a day, and
/// test a restore once a week.
pub(crate) async fn tick(state: &Arc<AppState>) {
    let s = OffsiteSettings::load(state);
    if s.dir.is_none() || !s.auto || state.offsite_busy.load(Ordering::SeqCst) {
        return;
    }
    let status = load_status(state);
    let newest = monitor::list_backups(&state.data_dir).into_iter().next();
    let newest_stem = newest.as_ref().map(|b| b.0.trim_start_matches("auto-").trim_end_matches(".db").to_owned());
    if let Some(test) = due_job(&s, &status, newest_stem.as_deref(), super::now_ms_u64() as i64) {
        run_job(state, test, false, true).await;
    }
}

/// The automatic job that is due: Some(false) copy, Some(true) restore test, None nothing.
/// No folder means nothing, ever (item 4-62 stage 2: off for a new user).
fn due_job(s: &OffsiteSettings, status: &OffsiteStatus, newest_stem: Option<&str>, now: i64) -> Option<bool> {
    if s.dir.is_none() || !s.auto {
        return None;
    }
    let copied = status.copied_file.as_deref().map(|f| f.trim_end_matches(".db.gz"));
    // A failed copy is tried again an hour after the failure (not every 5-minute tick).
    let retry_ok = status.copy_error.is_none() || status.copy_failed_at.is_none_or(|t| now - t > 3_600_000);
    if newest_stem.is_some() && newest_stem != copied && retry_ok && status.copied_at.is_none_or(|t| now - t > 20 * 3_600_000) {
        return Some(false);
    }
    if status.copied_at.is_some() && status.tested_at.is_none_or(|t| now - t > WEEK_MS) {
        return Some(true);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_without_a_folder() {
        // A new home folder: no setting saved, no status file.
        let s = OffsiteSettings::default();
        assert!(s.dir.is_none());
        let fresh = OffsiteStatus::default();
        let now = 1_800_000_000_000;
        assert_eq!(due_job(&s, &fresh, Some("labdesk-20261216-030000"), now), None);
        // A saved setting without a folder (e.g. only the auto switch touched) is still off.
        let only_auto: OffsiteSettings = serde_json::from_str(r#"{"auto":true}"#).unwrap();
        assert_eq!(due_job(&only_auto, &fresh, Some("labdesk-20261216-030000"), now), None);
    }

    #[test]
    fn jobs_with_a_folder() {
        let s = OffsiteSettings { dir: Some("E:\\labdesk-backup".into()), auto: true };
        let now = 1_800_000_000_000;
        let fresh = OffsiteStatus::default();
        // First run: copy the newest backup; nothing to copy without one.
        assert_eq!(due_job(&s, &fresh, Some("labdesk-20261216-030000"), now), Some(false));
        assert_eq!(due_job(&s, &fresh, None, now), None);
        // Copied today: the restore test comes next, then nothing until a new backup.
        let mut st = OffsiteStatus { copied_at: Some(now - 60_000), copied_file: Some("labdesk-20261216-030000.db.gz".into()), ..Default::default() };
        assert_eq!(due_job(&s, &st, Some("labdesk-20261216-030000"), now), Some(true));
        st.tested_at = Some(now);
        assert_eq!(due_job(&s, &st, Some("labdesk-20261216-030000"), now), None);
        // Auto off: the buttons still work, nothing runs by itself.
        let manual = OffsiteSettings { auto: false, ..s.clone() };
        assert_eq!(due_job(&manual, &fresh, Some("labdesk-20261216-030000"), now), None);
        // A copy failed (USB disk unplugged) a day after the last good copy: wait an hour after
        // the failure, then try again.
        let failed = OffsiteStatus {
            copied_at: Some(now - 86_400_000),
            copied_file: Some("labdesk-20261215-030000.db.gz".into()),
            copy_error: Some("E:\\가 없습니다".into()),
            copy_failed_at: Some(now - 300_000),
            tested_at: Some(now - 86_400_000),
            ..Default::default()
        };
        assert_eq!(due_job(&s, &failed, Some("labdesk-20261216-030000"), now), None);
        let later = OffsiteStatus { copy_failed_at: Some(now - 3_700_000), ..failed };
        assert_eq!(due_job(&s, &later, Some("labdesk-20261216-030000"), now), Some(false));
    }

    #[test]
    fn sync_folder_order() {
        use std::path::Path;
        let home = Path::new("/Users/me");
        let cloud = vec!["Dropbox".to_string(), "OneDrive-Personal".to_string(), "GoogleDrive-me@example.com".to_string()];
        let v = sync_candidates(false, Some(home), Some(Path::new("/od")), &cloud);
        let cs = home.join("Library").join("CloudStorage");
        // Google Drive first, then OneDrive, then Dropbox; the plain ~/Dropbox last.
        assert_eq!(v[0], cs.join("GoogleDrive-me@example.com").join("My Drive"));
        assert_eq!(v[2], cs.join("OneDrive-Personal"));
        assert_eq!(v[3], cs.join("Dropbox"));
        assert_eq!(v[4], Path::new("/od"));
        assert_eq!(v.last().unwrap(), &home.join("Dropbox"));
        // Windows: drive letters come before OneDrive, so a Google Drive PC keeps its suggestion.
        let w = sync_candidates(true, None, Some(Path::new("C:\\Users\\me\\OneDrive")), &[]);
        assert_eq!(w[0], PathBuf::from("D:\\내 드라이브"));
        assert_eq!(w.last().unwrap(), Path::new("C:\\Users\\me\\OneDrive"));
        // Nothing known: nothing suggested.
        assert!(sync_candidates(false, None, None, &[]).is_empty());
    }

    #[test]
    fn copy_names() {
        assert_eq!(copy_stamp("labdesk-20261118-150324.db.gz"), Some("20261118-150324"));
        assert_eq!(copy_stamp("labdesk-20261118-150324.json"), None);
        assert_eq!(copy_stamp("labdesk-2026111-150324.db.gz"), None);
        assert_eq!(copy_stamp("my-photo.db.gz"), None);
        assert_eq!(copy_stamp("labdesk-20261118x150324.db.gz"), None);
    }

    #[test]
    fn pruning_keeps_seven_days_then_weeks() {
        // 40 daily copies from 2026-10-10 to 2026-11-18, plus files that are not labdesk copies.
        // October has 31 days: day 10 + i, rolling into November.
        let mut names: Vec<String> = (0..40)
            .map(|i| {
                let d = 10 + i;
                let (m, dd) = if d > 31 { (11, d - 31) } else { (10, d) };
                format!("labdesk-2026{m:02}{dd:02}-030000.db.gz")
            })
            .collect();
        assert!(names.last().unwrap().contains("20261118"));
        names.push("notes.txt".into());
        names.push("labdesk-20261118-030000.json".into());
        let today = stamp_day("20261118-000000").unwrap();
        let gone = to_prune(&names, today);
        let kept: Vec<&String> = names.iter().filter(|n| copy_stamp(n).is_some() && !gone.contains(n)).collect();
        // 7 newest + one per week for 4 weeks before them.
        assert!(kept.len() >= 7 + 3 && kept.len() <= 7 + 5, "{kept:?}");
        assert!(kept.iter().any(|n| n.contains("20261118")) && kept.iter().any(|n| n.contains("20261112")));
        assert!(gone.iter().all(|n| copy_stamp(n).is_some()));
        assert!(gone.iter().any(|n| n.contains("20261010")));
        assert!(to_prune(&names[..5].to_vec(), today).is_empty());
    }
}
