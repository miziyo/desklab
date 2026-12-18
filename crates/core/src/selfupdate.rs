//! Item 4-62 stage 6: labdesk's own update from GitHub releases.
//!
//! - Which releases: the repository named at build time in `LABDESK_UPDATE_REPO` (the release
//!   workflow sets it to its own repository). A build without it (a person's own `cargo build`,
//!   the PC install) never asks GitHub and shows only its version.
//! - Every 6 hours (and on "지금 확인") it reads `releases/latest` with curl. A newer version is
//!   shown in Settings › General and announced once per version. Nothing installs by itself.
//! - "업데이트" (only when no session, review, film or helper works): downloads this system's zip
//!   (`labdesk-<os>-<arch>.zip`) and `SHA256SUMS.txt`, checks the hash, and swaps the programs
//!   next to this one. A running program cannot be overwritten on Windows but can be renamed,
//!   so each old program becomes `<name>.old` (removed at the next start).
//! - Then labdesk starts again: under the supervisor (`--supervise`) it exits with
//!   `RESTART_CODE` and the supervisor starts the new program at once. Otherwise it starts the
//!   new program itself, which waits until this one has left the port.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::AppState;

/// The exit code that asks the supervisor for a restart now (not counted as a crash).
pub const RESTART_CODE: i32 = 75;
/// Set by the supervisor for the server it starts.
pub const SUPERVISED_ENV: &str = "LABDESK_SUPERVISED";
/// Set for a program started by an update outside the supervisor: the port it must wait for.
pub const UPDATED_ENV: &str = "LABDESK_UPDATED";
const SUMS: &str = "SHA256SUMS.txt";
/// The programs a release carries. Only these names are taken from the zip.
const PROGRAMS: [&str; 5] = ["labdesk", "labdesk-pi", "labdesk-codex", "labdesk-claude", "labdesk-import"];
const CHECK_MS: u64 = 6 * 60 * 60 * 1000;

static RESTART: AtomicBool = AtomicBool::new(false);

/// The server ends its graceful shutdown when this is notified.
pub(crate) fn shutdown() -> &'static tokio::sync::Notify {
    static N: OnceLock<tokio::sync::Notify> = OnceLock::new();
    N.get_or_init(tokio::sync::Notify::new)
}

/// After `run` returns: the server stopped for an update and the supervisor should start it again.
pub fn restart_requested() -> bool {
    RESTART.load(Ordering::SeqCst)
}

/// Test hooks, only in debug builds (like setup.rs).
fn debug_env(name: &str) -> Option<String> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn repo() -> Option<String> {
    debug_env("LABDESK_UPDATE_TEST_REPO").or_else(|| option_env!("LABDESK_UPDATE_REPO").map(str::to_owned)).filter(|r| !r.trim().is_empty())
}

fn api_base() -> String {
    debug_env("LABDESK_UPDATE_TEST_API").unwrap_or_else(|| "https://api.github.com".into())
}

pub fn current_version() -> String {
    debug_env("LABDESK_UPDATE_TEST_VERSION").unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
}

/// This system's release file, e.g. `labdesk-windows-x86_64.zip`.
pub fn asset_name() -> String {
    format!("labdesk-{}-{}.zip", std::env::consts::OS, std::env::consts::ARCH)
}

/// `v1.2.3`, `1.2` or `1.2.3-rc1` → numbers (a missing part is 0, the suffix is ignored).
fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let core = v.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>());
    let major = parts.next()?.ok()?;
    let minor = parts.next().unwrap_or(Ok(0)).ok()?;
    let patch = parts.next().unwrap_or(Ok(0)).ok()?;
    Some((major, minor, patch))
}

fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// What the last check found.
#[derive(Clone, Default, Debug, PartialEq)]
pub(crate) struct Latest {
    pub version: String,
    pub page: String,
    pub asset: Option<String>,
    pub sums: Option<String>,
}

#[derive(Default)]
pub(crate) struct UpdateState {
    latest: std::sync::Mutex<Option<Latest>>,
    checked_at: std::sync::atomic::AtomicU64,
    busy: AtomicBool,
}

/// A `releases/latest` answer → the version, its page and this system's files.
fn read_release(v: &Value) -> Option<Latest> {
    let version = v.get("tag_name")?.as_str()?.trim().to_owned();
    parse_version(&version)?;
    let page = v.get("html_url").and_then(Value::as_str).unwrap_or_default().to_owned();
    let url_of = |name: &str| {
        v.get("assets")?.as_array()?.iter().find(|a| a.get("name").and_then(Value::as_str) == Some(name))?.get("browser_download_url")?.as_str().map(str::to_owned)
    };
    Some(Latest { version, page, asset: url_of(&asset_name()), sums: url_of(SUMS) })
}

/// The `settings` frame's `selfUpdate` field.
pub(crate) fn frame(state: &AppState) -> Value {
    let u = &state.self_update;
    let latest = u.latest.lock().unwrap().clone();
    let current = current_version();
    let newer = latest.as_ref().is_some_and(|l| is_newer(&l.version, &current));
    json!({
        "version": current,
        "repo": repo().is_some(),
        "latest": latest.as_ref().map(|l| l.version.clone()),
        "newer": newer,
        "url": latest.as_ref().map(|l| l.page.clone()).filter(|p| p.starts_with("https://")),
        "ready": newer && latest.as_ref().is_some_and(|l| l.asset.is_some() && l.sums.is_some()),
        "checkedAt": u.checked_at.load(Ordering::Relaxed),
        "busy": u.busy.load(Ordering::Relaxed),
    })
}

fn curl() -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("curl");
    // Plain http only for the fake GitHub of the tests.
    let proto = if api_base().starts_with("http://") { "=https,http" } else { "=https" };
    cmd.args(["-fsSL", "--proto", proto, "-H", "User-Agent: labdesk", "--connect-timeout", "20"]);
    cmd
}

async fn run(cmd: tokio::process::Command, secs: u64) -> Result<String> {
    let (_tx, rx) = tokio::sync::watch::channel(false);
    crate::film::run(cmd, Duration::from_secs(secs), rx, |_| {}).await
}

async fn fetch_latest(repo: &str) -> Result<Latest> {
    let mut cmd = curl();
    cmd.args(["-H", "Accept: application/vnd.github+json", "--max-time", "60"]).arg(format!("{}/repos/{repo}/releases/latest", api_base().trim_end_matches('/')));
    let text = run(cmd, 90).await?;
    let v: Value = serde_json::from_str(&text).context("GitHub answer")?;
    read_release(&v).ok_or_else(|| anyhow!("no version in the answer"))
}

/// Every 6 hours, or now when `force`. Returns the line for the person ("" when skipped).
pub(crate) async fn tick(state: &Arc<AppState>, force: bool) -> String {
    let Some(repo) = repo() else {
        return if force { "이 labdesk는 직접 빌드한 판이라 업데이트를 확인하지 않습니다.".into() } else { String::new() };
    };
    let u = &state.self_update;
    let now = crate::now_ms_u64();
    if !force && now.saturating_sub(u.checked_at.load(Ordering::SeqCst)) < CHECK_MS {
        return String::new();
    }
    u.checked_at.store(now, Ordering::SeqCst);
    let found = fetch_latest(&repo).await;
    let current = current_version();
    let text = match &found {
        Ok(l) if is_newer(&l.version, &current) => format!("labdesk 새 판 {}이(가) 있습니다 (지금 {current}). ⚙ 설정 › 일반에서 '업데이트'를 누르세요.", l.version),
        Ok(_) => format!("labdesk가 최신판입니다 ({current})."),
        // curl -f fails with "error: 404" when the repository has no release yet.
        Err(e) if format!("{e:#}").contains("error: 404") => "아직 공개된 labdesk 릴리스가 없습니다.".into(),
        Err(e) => {
            tracing::info!("labdesk update check: {e:#}");
            "labdesk의 새 판을 확인하지 못했습니다 (인터넷 연결을 확인하세요).".into()
        }
    };
    if let Ok(l) = found {
        let newer = is_newer(&l.version, &current);
        let version = l.version.clone();
        *u.latest.lock().unwrap() = Some(l);
        // Announced once per version, also when nobody asked (the 6-hour check).
        if newer && !force && state.read_setting("updateNotified").and_then(|v| v.as_str().map(str::to_owned)).as_deref() != Some(version.as_str()) {
            state.save_setting("updateNotified", json!(version));
            state.broadcast_all(json!({ "type": "notice", "text": text }));
        }
    }
    state.broadcast_sessions().await;
    text
}

/// "업데이트": download, check, swap the programs and start again.
pub(crate) async fn install(state: &Arc<AppState>) -> String {
    let u = &state.self_update;
    if u.busy.swap(true, Ordering::SeqCst) {
        return "labdesk를 이미 업데이트하고 있습니다.".into();
    }
    state.broadcast_sessions().await;
    let result = install_inner(state).await;
    match result {
        Ok((version, program)) => {
            if let Err(e) = restart(&program, state.port) {
                u.busy.store(false, Ordering::SeqCst);
                state.broadcast_sessions().await;
                tracing::warn!("labdesk could not start the new program: {e:#}");
                return format!("labdesk {version}을(를) 설치했지만 다시 시작하지 못했습니다. labdesk를 끄고 다시 여세요.");
            }
            let text = format!("labdesk {version}을(를) 설치했습니다. 다시 시작합니다. 잠시 뒤 화면이 저절로 다시 연결됩니다.");
            tracing::info!("{text}");
            text
        }
        Err(e) => {
            // Nothing half-downloaded waits for the next try.
            let _ = std::fs::remove_dir_all(state.data_dir.join("update"));
            u.busy.store(false, Ordering::SeqCst);
            state.broadcast_sessions().await;
            tracing::warn!("labdesk update failed: {e:#}");
            format!("labdesk를 업데이트하지 못했습니다: {}", crate::cut_chars(&format!("{e:#}"), 300))
        }
    }
}

/// Returns the new version and the program to start.
async fn install_inner(state: &Arc<AppState>) -> Result<(String, PathBuf)> {
    let latest = state.self_update.latest.lock().unwrap().clone().ok_or_else(|| anyhow!("먼저 '지금 확인'을 누르세요"))?;
    if !is_newer(&latest.version, &current_version()) {
        bail!("이미 최신판입니다 ({})", current_version());
    }
    let (Some(asset), Some(sums)) = (latest.asset.clone(), latest.sums.clone()) else {
        bail!("이 릴리스에 이 시스템용 파일({})이 없습니다", asset_name());
    };
    const WORKING: &str = "작업 중인 세션이나 보조 작업(검토, 곁가지, 목표 순환 일꾼 등)이 있습니다. 모두 끝난 뒤 다시 누르세요";
    if !crate::agent_idle(state).await {
        bail!(WORKING);
    }
    let bin = std::env::current_exe().context("labdesk 위치")?.parent().context("labdesk 폴더")?.to_path_buf();
    let work = state.data_dir.join("update");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).context("내려받을 폴더")?;
    let zip = work.join(asset_name());
    for (url, to, secs) in [(&asset, &zip, 900u64), (&sums, &work.join(SUMS), 120)] {
        let mut cmd = curl();
        cmd.args(["--max-time", &secs.to_string(), "-o"]).arg(to).arg(url);
        run(cmd, secs + 30).await.with_context(|| format!("{url}를 내려받지 못했습니다"))?;
    }
    let sums_text = std::fs::read_to_string(work.join(SUMS)).context(SUMS)?;
    let want = expected_hash(&sums_text, &asset_name()).ok_or_else(|| anyhow!("{SUMS}에 {}가 없습니다", asset_name()))?;
    let got = file_sha256(&zip)?;
    if got != want {
        bail!("내려받은 파일의 해시가 맞지 않습니다 ({SUMS})");
    }
    let staged = work.join("new");
    let names = extract(&zip, &staged)?;
    // A program that does not run here (wrong system, missing library) must not replace this one:
    // without the supervisor nothing would start labdesk again.
    let mut cmd = tokio::process::Command::new(staged.join(program_file("labdesk")));
    cmd.arg("--version").env_remove("LABDESK_UPDATE_TEST_VERSION");
    let said = run(cmd, 30).await.map_err(|e| anyhow!("새 프로그램이 이 PC에서 실행되지 않습니다: {e:#}"))?;
    if parse_version(said.trim().trim_start_matches("labdesk").trim()) != parse_version(&latest.version) {
        bail!("새 프로그램의 판 번호가 릴리스와 다릅니다 ({})", said.trim());
    }
    // The download can take minutes: work that began meanwhile must not be cut by the restart.
    if !crate::agent_idle(state).await {
        bail!(WORKING);
    }
    swap(&bin, &staged, &names)?;
    let _ = std::fs::remove_dir_all(&work);
    // Not `current_exe()` after the swap: on Linux that follows the rename to `labdesk.old`.
    Ok((latest.version, bin.join(program_file("labdesk"))))
}

/// The hash for `name` in a `sha256sum` list (`<hex>  <name>` or `<hex> *<name>`).
fn expected_hash(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.trim().split_once(char::is_whitespace)?;
        let file = file.trim().trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hash.to_ascii_lowercase())
    })
}

fn file_sha256(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h)?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn program_file(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// Take the known programs from the zip's top level into `to`. Other entries are ignored.
fn extract(zip: &Path, to: &Path) -> Result<Vec<String>> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip)?).context("zip 파일")?;
    std::fs::create_dir_all(to)?;
    let wanted: Vec<String> = PROGRAMS.iter().map(|p| program_file(p)).collect();
    let mut names = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name()?.into_owned();
        if !entry.is_file() || !wanted.contains(&name) || names.contains(&name) {
            continue;
        }
        let path = to.join(&name);
        let mut out = std::fs::File::create(&path)?;
        std::io::copy(&mut entry, &mut out)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        }
        names.push(name);
    }
    if !names.contains(&program_file("labdesk")) {
        bail!("zip에 {}이(가) 없습니다", program_file("labdesk"));
    }
    Ok(names)
}

/// Put each staged program in `bin`: the old one becomes `<name>.old`. On a failure the programs
/// already swapped get their old files back.
fn swap(bin: &Path, staged: &Path, names: &[String]) -> Result<()> {
    let mut done: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let undo = |done: &[(PathBuf, Option<PathBuf>)]| {
        for (target, old) in done.iter().rev() {
            let _ = std::fs::remove_file(target);
            if let Some(old) = old {
                let _ = std::fs::rename(old, target);
            }
        }
    };
    for name in names {
        let target = bin.join(name);
        let new = bin.join(format!("{name}.new"));
        if let Err(e) = std::fs::copy(staged.join(name), &new) {
            let _ = std::fs::remove_file(&new);
            undo(&done);
            return Err(anyhow!("{}에 쓰지 못했습니다: {e}", bin.display()));
        }
        let old = if target.exists() {
            // On Windows a supervisor started before an earlier update may still run from
            // `<name>.old`; then that file cannot go and the old program gets another name.
            let mut old = bin.join(format!("{name}.old"));
            if old.exists() && std::fs::remove_file(&old).is_err() {
                old = bin.join(format!("{name}.{}.old", crate::now_ms_u64()));
            }
            if let Err(e) = std::fs::rename(&target, &old) {
                let _ = std::fs::remove_file(&new);
                undo(&done);
                return Err(anyhow!("{}를 바꾸지 못했습니다: {e}", target.display()));
            }
            Some(old)
        } else {
            None
        };
        if let Err(e) = std::fs::rename(&new, &target) {
            if let Some(old) = &old {
                let _ = std::fs::rename(old, &target);
            }
            undo(&done);
            return Err(anyhow!("{}를 바꾸지 못했습니다: {e}", target.display()));
        }
        done.push((target, old));
    }
    Ok(())
}

/// At start: remove the `.old` programs past updates left. One that still runs (an old
/// supervisor on Windows) cannot be removed and stays until a later start.
pub fn clean_old() {
    let Some(bin) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) else { return };
    let Ok(dir) = std::fs::read_dir(&bin) else { return };
    for entry in dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".old") && PROGRAMS.iter().any(|p| name.starts_with(&format!("{}.", program_file(p)))) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Stop the server so the new program runs. When the new one cannot start, this one stays.
fn restart(program: &Path, port: u16) -> Result<()> {
    if std::env::var_os(SUPERVISED_ENV).is_some() {
        RESTART.store(true, Ordering::SeqCst);
    } else {
        start_new(program, port)?;
    }
    // Let the notice reach the pages first.
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        shutdown().notify_one();
    });
    Ok(())
}

/// Outside the supervisor: start the new program with the same arguments. It waits until this
/// process has left the port (`UPDATED_ENV`).
fn start_new(program: &Path, port: u16) -> Result<()> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(std::env::args_os().skip(1)).env(UPDATED_ENV, port.to_string()).stdin(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    // The server's children end with it (a job object); the new program must not.
    #[cfg(windows)]
    labdesk_agent_acp::leave_job(&mut cmd)?;
    cmd.spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("0.2"), Some((0, 2, 0)));
        assert_eq!(parse_version("1.0.0-rc1"), Some((1, 0, 0)));
        assert_eq!(parse_version("latest"), None);
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("v0.10.0", "0.9.9"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.0.9", "0.1.0"));
        assert!(!is_newer("nightly", "0.1.0"));
    }

    #[test]
    fn release_answer() {
        let name = asset_name();
        let v = json!({
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/o/desklab/releases/tag/v0.2.0",
            "assets": [
                { "name": "labdesk-other-os.zip", "browser_download_url": "https://x/other.zip" },
                { "name": name, "browser_download_url": "https://x/mine.zip" },
                { "name": "SHA256SUMS.txt", "browser_download_url": "https://x/sums" },
            ]
        });
        let l = read_release(&v).unwrap();
        assert_eq!(l.version, "v0.2.0");
        assert_eq!(l.asset.as_deref(), Some("https://x/mine.zip"));
        assert_eq!(l.sums.as_deref(), Some("https://x/sums"));
        assert!(read_release(&json!({ "tag_name": "weekly" })).is_none());
    }

    #[test]
    fn sums_lines() {
        let h = "a".repeat(64);
        let text = format!("{}  labdesk-linux-x86_64.zip\n{h} *labdesk-windows-x86_64.zip\n", "b".repeat(64));
        assert_eq!(expected_hash(&text, "labdesk-windows-x86_64.zip"), Some(h));
        assert_eq!(expected_hash(&text, "labdesk-macos-aarch64.zip"), None);
        assert_eq!(expected_hash("short labdesk.zip", "labdesk.zip"), None);
    }

    fn make_zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut w = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, data) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut w, data).unwrap();
        }
        w.finish().unwrap();
    }

    #[test]
    fn extract_and_swap() {
        let dir = std::env::temp_dir().join(format!("labdesk-selfupdate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let (main, pi) = (program_file("labdesk"), program_file("labdesk-pi"));
        std::fs::write(bin.join(&main), b"old main").unwrap();
        std::fs::write(bin.join("notes.txt"), b"mine").unwrap();
        let zip = dir.join("r.zip");
        make_zip(&zip, &[(&main, b"new main"), (&pi, b"new pi"), ("../evil", b"x"), ("sub/labdesk", b"x"), ("README.md", b"x")]);
        let names = extract(&zip, &dir.join("new")).unwrap();
        assert_eq!(names, vec![main.clone(), pi.clone()]);
        assert!(!dir.join("evil").exists());
        swap(&bin, &dir.join("new"), &names).unwrap();
        assert_eq!(std::fs::read(bin.join(&main)).unwrap(), b"new main");
        assert_eq!(std::fs::read(bin.join(&pi)).unwrap(), b"new pi");
        assert_eq!(std::fs::read(bin.join(format!("{main}.old"))).unwrap(), b"old main");
        assert_eq!(std::fs::read(bin.join("notes.txt")).unwrap(), b"mine");
        // A zip without the main program is refused.
        let bad = dir.join("bad.zip");
        make_zip(&bad, &[(&pi, b"only pi")]);
        assert!(extract(&bad, &dir.join("new2")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn swap_undoes_on_failure() {
        let dir = std::env::temp_dir().join(format!("labdesk-selfupdate-undo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (bin, staged) = (dir.join("bin"), dir.join("new"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::write(bin.join("a"), b"old a").unwrap();
        std::fs::write(staged.join("a"), b"new a").unwrap();
        // "b" is not staged: the copy fails after "a" was swapped.
        let err = swap(&bin, &staged, &["a".into(), "b".into()]);
        assert!(err.is_err());
        assert_eq!(std::fs::read(bin.join("a")).unwrap(), b"old a");
        assert!(!bin.join("a.old").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
