//! Item 4-62 stage 2: the Python 3 that labdesk and its agents use on this PC.
//!
//! The wiki tools, the research film's narration and the PDF fallback all need a Python 3. A PC
//! may have only `python3` or the Windows launcher `py`, or a `python` that is the Microsoft Store
//! stub (it prints an install hint and exits). So each candidate is run once to confirm it is a
//! working Python 3: the path in the settings (settings.json `python`), then `python`, `python3`
//! and, on Windows, `py -3`. The answer is kept for a while, since each check starts a process.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A working Python 3.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Python {
    /// The program to start (a full path).
    pub program: PathBuf,
    /// Arguments before the script (`-3` for the Windows launcher).
    pub args: Vec<String>,
    /// How an agent's shell runs it: the bare name for one found on PATH (as before), the quoted
    /// path for one the user set.
    pub shell: String,
    /// The version it reported, e.g. `3.12.4`.
    pub version: String,
}

impl Python {
    pub(crate) fn command(&self) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new(&self.program);
        cmd.args(&self.args);
        cmd
    }
}

/// The message when no Python 3 is found.
pub(crate) const MISSING: &str = "Python 3를 찾지 못했습니다. Python 3를 설치하거나 설정의 Python 경로에 python 실행 파일을 적으세요.";

const PROBE: &str = "import sys; print('%d.%d.%d' % sys.version_info[:3])";
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an answer is kept: long for a found Python, short for none (it may be installed).
const KEEP_FOUND: Duration = Duration::from_secs(600);
const KEEP_MISSING: Duration = Duration::from_secs(60);

type Found = Result<Python, String>;
static CACHE: Mutex<Option<(Option<String>, Instant, Found)>> = Mutex::new(None);

/// The Python path set in the settings (blank: none).
pub(crate) fn configured(data_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(data_dir.join("settings.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get("python")?.as_str().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// The Python 3 to use (kept for a while). Err is a Korean message for the user.
pub(crate) fn find(data_dir: &Path) -> Found {
    let set = configured(data_dir);
    if let Some((key, at, found)) = &*CACHE.lock().unwrap() {
        let keep = if found.is_ok() { KEEP_FOUND } else { KEEP_MISSING };
        if *key == set && at.elapsed() < keep {
            return found.clone();
        }
    }
    let found = detect(set.as_deref());
    *CACHE.lock().unwrap() = Some((set, Instant::now(), found.clone()));
    found
}

/// One look at a time, so callers that miss the kept answer together start one set of checks.
static LOOKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// `find` for async code: the checks start processes and wait for them, so they run on a
/// blocking thread rather than a server worker.
pub(crate) async fn find_async(data_dir: &Path) -> Found {
    let _one = LOOKING.lock().await;
    let dir = data_dir.to_owned();
    tokio::task::spawn_blocking(move || find(&dir)).await.unwrap_or_else(|_| Err(MISSING.to_owned()))
}

/// Forget the kept answer (the setting changed, or the user asked to look again).
pub(crate) fn forget() {
    *CACHE.lock().unwrap() = None;
}

/// Look for a Python 3 now. A path the user set is the only candidate: when it does not work,
/// that is reported rather than quietly using another Python.
pub(crate) fn detect(set: Option<&str>) -> Found {
    if let Some(set) = set {
        let path = PathBuf::from(set.trim_matches('"'));
        if !path.is_file() {
            return Err(format!("설정한 Python 경로에 파일이 없습니다: {}", path.display()));
        }
        return probe(&path, &[])
            .map(|version| Python { shell: path.to_string_lossy().into_owned(), program: path.clone(), args: vec![], version })
            .ok_or_else(|| format!("설정한 Python 경로가 Python 3로 실행되지 않습니다: {}", path.display()));
    }
    let mut names: Vec<(&str, &[&str])> = vec![("python", &[]), ("python3", &[])];
    if cfg!(windows) {
        names.push(("py", &["-3"]));
    }
    for (name, args) in names {
        let Some(path) = super::film::which(name) else { continue };
        if let Some(version) = probe(&path, args) {
            let shell = std::iter::once(name).chain(args.iter().copied()).collect::<Vec<_>>().join(" ");
            return Ok(Python { program: path, args: args.iter().map(|a| (*a).to_owned()).collect(), shell, version });
        }
    }
    Err(MISSING.to_owned())
}

/// Run the candidate and read its version: Some only for a Python 3 that answers in time.
fn probe(program: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args).args(["-I", "-c", PROBE]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().ok()?;
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() < PROBE_TIMEOUT => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let mut out = String::new();
    std::io::Read::read_to_string(child.stdout.as_mut()?, &mut out).ok()?;
    parse_version(&out)
}

fn parse_version(out: &str) -> Option<String> {
    let v = out.trim();
    let mut parts = v.split('.');
    (parts.next() == Some("3") && parts.clone().count() == 2 && parts.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())))
        .then(|| v.to_owned())
}

/// The line for agent instructions that run the wiki tools.
pub(crate) fn instruction(py: &Python) -> String {
    if py.shell == "python" {
        String::new()
    } else {
        // A path the user set may hold spaces. The keeper's shell can be bash or PowerShell
        // (Codex on Windows), which call a quoted path differently.
        // Bash drops the backslashes of a Windows path, so a set path is shown with forward
        // slashes, which both shells and Windows accept.
        let shown = if py.args.is_empty() { py.shell.replace('\\', "/") } else { py.shell.clone() };
        let how = if !py.args.is_empty() || !shown.contains(' ') {
            String::new()
        } else {
            format!(" 경로에 빈칸이 있으므로 bash에서는 `\"{0}\"`, PowerShell에서는 `& '{0}'`로 씁니다.", shown)
        };
        format!("이 PC의 Python은 `{}`입니다. 규칙과 이 지시의 `python` 명령은 모두 이것으로 바꿔 실행합니다.{how}\n", shown)
    }
}

/// The settings screen's view: what is set and what was found.
pub(crate) async fn status(data_dir: &Path) -> serde_json::Value {
    let set = configured(data_dir);
    match find_async(data_dir).await {
        Ok(py) => serde_json::json!({ "path": set, "found": py.program.to_string_lossy(), "shell": py.shell, "version": py.version }),
        Err(e) => serde_json::json!({ "path": set, "error": e }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("3.12.4\n"), Some("3.12.4".into()));
        assert_eq!(parse_version("2.7.18"), None);
        assert_eq!(parse_version("Python was not found"), None);
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("3.12"), None);
    }

    #[test]
    fn instruction_only_when_not_plain_python() {
        let mut py = Python { program: "/usr/bin/python".into(), args: vec![], shell: "python".into(), version: "3.12.0".into() };
        assert_eq!(instruction(&py), "");
        py.shell = "python3".into();
        assert!(instruction(&py).contains("`python3`"));
        assert!(!instruction(&py).contains("PowerShell"));
        py.shell = "py -3".into();
        py.args = vec!["-3".into()];
        assert!(!instruction(&py).contains("PowerShell"));
        py.shell = r"C:\Program Files\Python312\python.exe".into();
        py.args = vec![];
        let i = instruction(&py);
        assert!(i.contains(r#"`"C:/Program Files/Python312/python.exe"`"#) && i.contains(r"`& 'C:/Program Files/Python312/python.exe'`"), "{i}");
        // bash drops backslashes, so a path without spaces is shown with forward slashes too
        py.shell = r"C:\Python312\python.exe".into();
        let i = instruction(&py);
        assert!(i.contains("`C:/Python312/python.exe`") && !i.contains('\\'), "{i}");
    }

    #[test]
    fn set_path_is_the_only_candidate() {
        let e = detect(Some("/surely/missing/python")).unwrap_err();
        assert!(e.contains("파일이 없습니다"), "{e}");
        // A file that is not a Python.
        let dir = std::env::temp_dir().join(format!("labdesk-pyfind-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("notpython.txt");
        std::fs::write(&fake, "x").unwrap();
        let e = detect(Some(&fake.to_string_lossy())).unwrap_err();
        assert!(e.contains("Python 3로 실행되지 않습니다"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_a_python_on_path_when_there_is_one() {
        // The build machines have a Python 3; skip quietly where there is none.
        if let Ok(py) = detect(None) {
            assert!(py.version.starts_with("3."));
            assert!(["python", "python3", "py -3"].contains(&py.shell.as_str()));
            if let Some(p) = detect(Some(&py.program.to_string_lossy())).ok() {
                assert_eq!(p.version, py.version);
            }
        }
    }
}
