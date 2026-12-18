//! Item 4-47: the harnesses labdesk knows, found and connected with one button.
//!
//! A fixed list (user, 2026-12-02: "일단 정해진 목록만"): for each harness where to find it, its
//! official install command and its login command. The settings' "찾기" button finds what is on
//! this PC and connects it without restarting the app; a missing harness is installed only when
//! the user picks it ("다 설치한다 그렇게 생각하지 말고"), in a new window on the PC, where the user
//! also logs in ("pc에서 로그인임"). labdesk never sees the login.
//!
//! OMP, pi, Antigravity CLI (item 4-48), Codex CLI (item 4-52) and Claude Code (item 4-60).
//!
//! Tests (debug builds only): LABDESK_HARNESS_TEST=<folder> makes `<folder>/<key>.installed` mean
//! "installed", and the install window a hidden script that creates that file and logs its steps
//! to `<folder>/log.txt`.

use std::path::{Path, PathBuf};

use labdesk_agent_acp::AgentConfig;

pub struct Harness {
    pub key: &'static str,
    pub name: &'static str,
    /// PowerShell lines: the official install, then the login (the user answers in the window).
    install: &'static str,
    /// The same for macOS and Linux, as bash lines (the official `curl … | sh` installers).
    install_unix: &'static str,
}

/// pi: its installer (pi README; it installs Node when needed), then a login. Item 4-62 (user
/// decision 3): no Anthropic subscription login here; pi signs in with a ChatGPT plan, or the
/// user sets an API key as pi's documents say.
const PI_INSTALL: &str = r#"irm https://pi.dev/install.ps1 | iex
$pi = Join-Path $env:USERPROFILE '.pi\agent\bin\pi.cmd'
Write-Host ''
Write-Host 'ChatGPT 계정으로 로그인합니다. API 키를 쓰려면 이 창을 닫고 https://pi.dev 문서를 보세요.'
& $pi auth login openai-codex"#;

/// OMP: a global bun package (bun first when missing), then `omp login` (it lets the user pick).
const OMP_INSTALL: &str = r#"$bun = (Get-Command bun -ErrorAction SilentlyContinue).Source
if (-not $bun) { $bun = Join-Path $env:USERPROFILE '.bun\bin\bun.exe' }
if (-not (Test-Path $bun)) { irm bun.sh/install.ps1 | iex }
& $bun install -g @oh-my-pi/pi-coding-agent
& (Join-Path $env:USERPROFILE '.bun\bin\omp.exe') login"#;

/// Antigravity CLI: its official installer (antigravity.google/docs/getting-started, CLI tab),
/// then its terminal sign-in (`agy acp --login`: paste a code, then it exits).
const AGY_INSTALL: &str = r#"irm https://antigravity.google/cli/install.ps1 | iex
$agy = (Get-Command agy -ErrorAction SilentlyContinue).Source
if (-not $agy) { $agy = Join-Path $env:LOCALAPPDATA 'agy\bin\agy.exe' }
& $agy acp --login"#;

const CODEX_INSTALL: &str = r#"irm https://chatgpt.com/codex/install.ps1 | iex
$codex = (Get-Command codex -ErrorAction SilentlyContinue).Source
if (-not $codex) {
    $bin = if ($env:CODEX_INSTALL_DIR) { $env:CODEX_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\OpenAI\Codex\bin' }
    $codex = Join-Path $bin 'codex.exe'
}
& $codex login"#;

const CLAUDE_INSTALL: &str = r#"irm https://claude.ai/install.ps1 | iex
$claude = (Get-Command claude -ErrorAction SilentlyContinue).Source
if (-not $claude) { $claude = Join-Path $env:USERPROFILE '.local\bin\claude.exe' }
& $claude auth login"#;

// macOS and Linux (item 4-62 stage 5). Each installer's own default folder is the fallback when
// the new program is not on PATH yet (codex: install.sh `CODEX_INSTALL_DIR:-$HOME/.local/bin`).
const PI_INSTALL_UNIX: &str = r#"curl -fsSL https://pi.dev/install.sh | sh
pi="$(command -v pi || echo "$HOME/.pi/agent/bin/pi")"
echo
echo 'ChatGPT 계정으로 로그인합니다. API 키를 쓰려면 이 창을 닫고 https://pi.dev 문서를 보세요.'
"$pi" auth login openai-codex"#;

const OMP_INSTALL_UNIX: &str = r#"bun="$(command -v bun || echo "$HOME/.bun/bin/bun")"
[ -x "$bun" ] || curl -fsSL https://bun.sh/install | bash
"$bun" install -g @oh-my-pi/pi-coding-agent
"$HOME/.bun/bin/omp" login"#;

const AGY_INSTALL_UNIX: &str = r#"curl -fsSL https://antigravity.google/cli/install.sh | bash
agy="$(command -v agy || echo "$HOME/.local/bin/agy")"
"$agy" acp --login"#;

const CODEX_INSTALL_UNIX: &str = r#"curl -fsSL https://chatgpt.com/codex/install.sh | sh
codex="$(command -v codex || echo "${CODEX_INSTALL_DIR:-$HOME/.local/bin}/codex")"
"$codex" login"#;

const CLAUDE_INSTALL_UNIX: &str = r#"curl -fsSL https://claude.ai/install.sh | bash
claude="$(command -v claude || echo "$HOME/.local/bin/claude")"
"$claude" auth login"#;

pub const LIST: [Harness; 5] = [
    Harness { key: "omp", name: "OMP", install: OMP_INSTALL, install_unix: OMP_INSTALL_UNIX },
    Harness { key: "pi", name: "pi", install: PI_INSTALL, install_unix: PI_INSTALL_UNIX },
    Harness { key: "agy", name: "Antigravity", install: AGY_INSTALL, install_unix: AGY_INSTALL_UNIX },
    Harness { key: "codex", name: "Codex", install: CODEX_INSTALL, install_unix: CODEX_INSTALL_UNIX },
    Harness { key: "claude", name: "Claude Code", install: CLAUDE_INSTALL, install_unix: CLAUDE_INSTALL_UNIX },
];

pub fn get(key: &str) -> Option<&'static Harness> {
    LIST.iter().find(|h| h.key == key)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from)
}

/// The test folder (debug builds only).
fn test_dir() -> Option<PathBuf> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var_os("LABDESK_HARNESS_TEST").filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Item 4-52: test a PC with fewer harnesses without changing its installs or PATH.
pub fn hidden(key: &str) -> bool {
    cfg!(debug_assertions) && std::env::var("LABDESK_HIDE_HARNESSES").is_ok_and(|list| list.split(',').any(|h| h.trim() == key))
}

/// `~/.local/bin/<name>` (macOS and Linux installers' default; labdesk started at logon may have
/// a PATH without it).
fn user_bin(name: &str) -> Option<PathBuf> {
    Some(home()?.join(".local").join("bin").join(name))
}

/// A program on PATH (`name.exe`, `name.cmd`, `name`).
pub fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ""] } else { &[""] };
    std::env::split_paths(&path).find_map(|dir| exts.iter().map(|e| dir.join(format!("{name}{e}"))).find(|p| p.is_file()))
}

/// OMP's program: on PATH, else bun's global bin folder (PATH may be older than the install).
pub fn find_omp() -> Option<PathBuf> {
    if hidden("omp") {
        return None;
    }
    if let Some(d) = test_dir() {
        let f = d.join("omp.installed");
        return f.is_file().then_some(f);
    }
    on_path("omp").or_else(|| {
        let p = home()?.join(".bun").join("bin").join(if cfg!(windows) { "omp.exe" } else { "omp" });
        p.is_file().then_some(p)
    })
}

/// pi's managed install (or, in debug builds, a fake pi in LABDESK_PI_CLI).
pub fn pi_installed() -> bool {
    if hidden("pi") {
        return false;
    }
    if let Some(d) = test_dir() {
        return d.join("pi.installed").is_file();
    }
    let managed = home().is_some_and(|h| h.join(".pi").join("agent").join("install").join("current-version").is_file());
    let test_cli = cfg!(debug_assertions) && std::env::var_os("LABDESK_PI_CLI").is_some_and(|p| PathBuf::from(p).is_file());
    managed || test_cli
}

/// How labdesk starts pi: labdesk-pi (installed next to this program) when pi is there.
pub fn pi_config(data_dir: &Path, cwd: &Path) -> Option<AgentConfig> {
    let me = std::env::current_exe().ok()?;
    let bridge = me.with_file_name(if cfg!(windows) { "labdesk-pi.exe" } else { "labdesk-pi" });
    (bridge.is_file() && pi_installed()).then(|| AgentConfig {
        program: bridge,
        args: Vec::new(),
        cwd: cwd.to_path_buf(),
        env: vec![("LABDESK_DATA_DIR".to_owned(), data_dir.to_string_lossy().into_owned())],
    })
}

/// Antigravity CLI's program: on PATH, else its install folder (PATH may be older than the
/// install). In debug builds a fake agy in LABDESK_AGY_CLI (a .mjs run with node).
pub fn find_agy() -> Option<PathBuf> {
    if hidden("agy") {
        return None;
    }
    if let Some(d) = test_dir() {
        let f = d.join("agy.installed");
        return f.is_file().then_some(f);
    }
    if let Some(p) = test_agy_cli() {
        return Some(p);
    }
    on_path("agy").or_else(|| {
        let p = if cfg!(windows) {
            std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?.join("agy").join("bin").join("agy.exe")
        } else {
            user_bin("agy")?
        };
        p.is_file().then_some(p)
    })
}

fn test_agy_cli() -> Option<PathBuf> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var_os("LABDESK_AGY_CLI").map(PathBuf::from).filter(|p| p.is_file())
}

/// agy's own settings folder for labdesk, under ~/.gemini (agy takes only a relative path).
/// The user's own agy settings and conversations stay apart; the sign-in is shared.
pub const AGY_APP_DIR: &str = "labdesk-agy";

/// How labdesk starts agy: `agy acp` in labdesk's settings folder, each session in its own
/// worker process (agy needs that for the HTTP MCP server labdesk gives each session).
pub fn agy_config(cwd: &Path) -> Option<AgentConfig> {
    let found = find_agy()?;
    let mut args = vec!["acp".to_owned(), "--app-data-dir".to_owned(), AGY_APP_DIR.to_owned(), "--process-per-session".to_owned(), "--disable-telemetry".to_owned()];
    // The fake agy for tests is a script for node; in the harness test the "installed" marker
    // file stands for agy and is never started.
    let program = if found.extension().is_some_and(|e| e == "mjs") {
        args.insert(0, found.to_string_lossy().into_owned());
        on_path("node")?
    } else {
        found
    };
    Some(AgentConfig { program, args, cwd: cwd.to_path_buf(), env: Vec::new() })
}

/// Item 4-52: Codex CLI on PATH, in its install folder, or in a test fixture.
pub fn find_codex() -> Option<PathBuf> {
    if hidden("codex") {
        return None;
    }
    // A fake Codex wins over the harness test's marker (tests may set both).
    if let Some(script) = test_codex_cli() {
        return Some(script);
    }
    if let Some(d) = test_dir() {
        let f = d.join("codex.installed");
        return f.is_file().then_some(f);
    }
    // Debug builds (test servers) use the real Codex only when asked (LABDESK_CODEX_CLI=real):
    // labdesk probes Codex at start, and a test must not reach the user's real account.
    if cfg!(debug_assertions) && std::env::var("LABDESK_CODEX_CLI").ok().as_deref() != Some("real") {
        return None;
    }
    on_path("codex").or_else(|| {
        let p = if cfg!(windows) {
            PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Programs/OpenAI/Codex/bin/codex.exe")
        } else {
            match std::env::var_os("CODEX_INSTALL_DIR") {
                Some(d) => PathBuf::from(d).join("codex"),
                None => user_bin("codex")?,
            }
        };
        p.is_file().then_some(p)
    })
}

fn test_codex_cli() -> Option<PathBuf> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var_os("LABDESK_CODEX_CLI").map(PathBuf::from).filter(|p| p.is_file())
}

/// Item 4-52: the chat bridge ships beside the server, like labdesk-pi.
pub fn codex_config(data_dir: &Path, cwd: &Path) -> Option<AgentConfig> {
    let program = std::env::current_exe().ok()?.with_file_name(if cfg!(windows) { "labdesk-codex.exe" } else { "labdesk-codex" });
    if !program.is_file() {
        return None;
    }
    let (command, script) = codex_cli()?;
    let mut env = vec![
        ("LABDESK_DATA_DIR".into(), std::path::absolute(data_dir).ok()?.to_string_lossy().into_owned()),
        ("LABDESK_CODEX_COMMAND".into(), command.to_string_lossy().into_owned()),
    ];
    if let Some(script) = script {
        env.push(("LABDESK_CODEX_SCRIPT".into(), script.to_string_lossy().into_owned()));
    }
    Some(AgentConfig { program, args: Vec::new(), cwd: cwd.to_path_buf(), env })
}

/// Item 4-60: prefer the native Claude Code binary, including its installer's default location.
pub fn find_claude() -> Option<PathBuf> {
    if hidden("claude") {
        return None;
    }
    if let Some(script) = test_claude_cli() {
        return Some(script);
    }
    if let Some(d) = test_dir() {
        let p = d.join("claude.installed");
        return p.is_file().then_some(p);
    }
    // Debug test servers never reach the user's real, logged-in Claude Code unless asked to.
    if cfg!(debug_assertions) && std::env::var("LABDESK_CLAUDE_CLI").ok().as_deref() != Some("real") {
        return None;
    }
    if cfg!(windows) {
        let path_exe = std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path).map(|dir| dir.join("claude.exe")).find(|p| p.is_file())
        });
        let installed = || home().map(|h| h.join(".local/bin/claude.exe")).filter(|p| p.is_file());
        path_exe.or_else(installed).or_else(|| on_path("claude"))
    } else {
        on_path("claude").or_else(|| user_bin("claude").filter(|p| p.is_file()))
    }
}

fn test_claude_cli() -> Option<PathBuf> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var_os("LABDESK_CLAUDE_CLI").map(PathBuf::from).filter(|p| p.is_file())
}

pub fn claude_config(data_dir: &Path, cwd: &Path) -> Option<AgentConfig> {
    let program = std::env::current_exe().ok()?.with_file_name(if cfg!(windows) { "labdesk-claude.exe" } else { "labdesk-claude" });
    if !program.is_file() {
        return None;
    }
    let (command, script) = claude_cli()?;
    let mut env = vec![
        ("LABDESK_DATA_DIR".into(), std::path::absolute(data_dir).ok()?.to_string_lossy().into_owned()),
        ("LABDESK_CLAUDE_COMMAND".into(), command.to_string_lossy().into_owned()),
    ];
    if let Some(script) = script {
        env.push(("LABDESK_CLAUDE_SCRIPT".into(), script.to_string_lossy().into_owned()));
    }
    Some(AgentConfig { program, args: Vec::new(), cwd: cwd.to_path_buf(), env })
}

/// Item 4-60: the test install marker is discoverable but is never executed.
pub fn claude_cli() -> Option<(PathBuf, Option<PathBuf>)> {
    let cli = find_claude()?;
    if test_claude_cli().as_ref() == Some(&cli) {
        return Some((std::path::absolute(on_path("node")?).ok()?, Some(std::path::absolute(cli).ok()?)));
    }
    if test_dir().is_some() {
        return None;
    }
    Some((std::path::absolute(cli).ok()?, None))
}

/// The harness test marker stands for the install and is never executed.
pub fn codex_cli() -> Option<(PathBuf, Option<PathBuf>)> {
    if hidden("codex") {
        return None;
    }
    if let Some(script) = test_codex_cli() {
        return Some((std::path::absolute(on_path("node")?).ok()?, Some(std::path::absolute(script).ok()?)));
    }
    if test_dir().is_some() {
        return None;
    }
    Some((std::path::absolute(find_codex()?).ok()?, None))
}

/// The install script's file name. macOS opens a `.command` file in Terminal.
pub fn install_script_name(h: &Harness) -> String {
    let ext = if cfg!(windows) {
        "ps1"
    } else if cfg!(target_os = "macos") {
        "command"
    } else {
        "sh"
    };
    format!("harness-install-{}.{ext}", h.key)
}

/// The file the macOS and Linux script creates when it ends (its window is another process).
pub fn install_done_marker(script: &Path) -> PathBuf {
    script.with_extension("done")
}

/// The file the macOS and Linux script creates first, so labdesk can tell a window that never ran
/// the script from one the user keeps open.
pub fn install_start_marker(script: &Path) -> PathBuf {
    script.with_extension("started")
}

/// A path inside single quotes for sh.
fn sh_quote(p: &Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', r"'\''"))
}

/// The script the install window runs: PowerShell on Windows (UTF-8 with BOM, so Windows
/// PowerShell reads the Korean), bash elsewhere. `done` is created when a bash script ends.
pub fn install_script(h: &Harness, done: &Path) -> String {
    if cfg!(windows) {
        return install_script_windows(h);
    }
    if let Some(d) = test_dir() {
        let d = sh_quote(&d);
        return format!(
            "#!/bin/sh\ncd {d} || exit 1\necho 'install {k}' >> log.txt\necho x > '{k}.installed'\necho 'login {k}' >> log.txt\n: > {done}\n",
            k = h.key,
            done = sh_quote(done)
        );
    }
    format!(
        "#!/bin/bash\n: > {started}\ntrap ': > {done}' EXIT\nexport PATH=\"$HOME/.local/bin:$HOME/.bun/bin:$HOME/.pi/agent/bin:$PATH\"\necho 'labdesk: {name} 설치와 로그인'\n{body}\necho\nread -r -p '끝났으면 Enter를 누르세요 (labdesk가 다시 찾습니다) ' _\n",
        done = sh_quote(done).replace('\'', r"'\''"),
        started = sh_quote(&install_start_marker(done)),
        name = h.name,
        body = h.install_unix
    )
}

fn install_script_windows(h: &Harness) -> String {
    if let Some(d) = test_dir() {
        let d = d.to_string_lossy();
        return format!(
            "\u{feff}Add-Content -Path '{d}\\log.txt' -Value 'install {k}'\r\nSet-Content -Path '{d}\\{k}.installed' -Value x\r\nAdd-Content -Path '{d}\\log.txt' -Value 'login {k}'\r\n",
            k = h.key
        );
    }
    format!(
        "\u{feff}$ErrorActionPreference = 'Continue'\r\nWrite-Host 'labdesk: {name} 설치와 로그인' -ForegroundColor Cyan\r\n{body}\r\nWrite-Host ''\r\nRead-Host '끝났으면 Enter를 누르세요 (labdesk가 다시 찾습니다)'\r\n",
        name = h.name,
        body = h.install.replace('\n', "\r\n")
    )
}

/// The exit code of the macOS and Linux install command when the window never ran the script.
pub const NEVER_STARTED: i32 = 3;

/// A terminal program on this Linux PC and the arguments before the command it runs.
fn linux_terminal() -> Option<(PathBuf, &'static [&'static str])> {
    const TERMINALS: [(&str, &[&str]); 8] = [
        ("x-terminal-emulator", &["-e"]),
        ("gnome-terminal", &["--"]),
        ("konsole", &["-e"]),
        ("xfce4-terminal", &["-x"]),
        ("kitty", &[]),
        ("alacritty", &["-e"]),
        ("foot", &[]),
        ("xterm", &["-e"]),
    ];
    TERMINALS.iter().find_map(|(name, args)| Some((on_path(name)?, *args)))
}

/// The install window: a new, visible window on the PC (hidden in tests). Windows: PowerShell.
/// macOS: Terminal. Linux: the first terminal program found. On macOS and Linux the window is
/// another process, so the command returned waits for the script's `done` file instead.
pub fn install_command(script: &Path) -> Result<tokio::process::Command, String> {
    if cfg!(windows) {
        let mut cmd = tokio::process::Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(script);
        #[cfg(windows)]
        cmd.creation_flags(if test_dir().is_some() { 0x0800_0000 } else { 0x0000_0010 }); // CREATE_NO_WINDOW : CREATE_NEW_CONSOLE
        return Ok(cmd);
    }
    if test_dir().is_some() {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg(script);
        return Ok(cmd);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755));
    }
    let done = install_done_marker(script);
    let started = install_start_marker(script);
    let _ = std::fs::remove_file(&done);
    let _ = std::fs::remove_file(&started);
    let open = if cfg!(target_os = "macos") {
        r#"open -a Terminal "$1" || exit 1"#.to_owned()
    } else {
        let (term, args) = linux_terminal().ok_or_else(|| {
            format!("터미널 프로그램을 찾지 못했습니다. 터미널에서 직접 실행하세요: bash {}", sh_quote(script))
        })?;
        let mut line = sh_quote(&term);
        for a in args {
            line.push(' ');
            line.push_str(a);
        }
        line + r#" bash "$1" >/dev/null 2>&1 &"#
    };
    // Wait for the script's end: the terminal program may return at once. A window that has not
    // run the script after 2 minutes never opened: exit with NEVER_STARTED.
    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c")
        .arg(format!(
            r#"{open}
n=0
while [ ! -e "$2" ]; do
  [ -e "$3" ] || [ $n -lt 60 ] || exit {NEVER_STARTED}
  n=$((n+1)); sleep 2
done"#
        ))
        .arg("labdesk-install")
        .arg(script)
        .arg(&done)
        .arg(&started);
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_and_scripts() {
        assert_eq!(LIST.iter().map(|h| h.key).collect::<Vec<_>>(), ["omp", "pi", "agy", "codex", "claude"]);
        if !cfg!(windows) {
            let s = install_script(get("codex").unwrap(), Path::new("/tmp/x.done"));
            assert!(s.starts_with("#!/bin/bash\n: > '/tmp/x.started'\ntrap ': > '\\''/tmp/x.done'\\''' EXIT\n"), "{s}");
            assert!(s.contains("chatgpt.com/codex/install.sh | sh") && s.contains("\"$codex\" login") && s.contains("read -r"));
            for h in LIST {
                assert!(h.install_unix.contains("curl -fsSL https://") && !h.install_unix.contains("irm "));
            }
            assert!(get("pi").unwrap().install_unix.contains("auth login openai-codex") && !get("pi").unwrap().install_unix.contains("anthropic"));
            return;
        }
        let a = install_script_windows(get("agy").unwrap());
        assert!(a.contains("antigravity.google/cli/install.ps1") && a.contains("acp --login"));
        let s = install_script_windows(get("pi").unwrap());
        assert!(s.starts_with('\u{feff}') && s.contains("pi.dev/install.ps1") && s.contains("auth login") && s.contains("Read-Host"));
        assert!(s.contains("auth login openai-codex") && !s.contains("anthropic"));
        assert!(install_script_windows(get("omp").unwrap()).contains("@oh-my-pi/pi-coding-agent"));
        let c = install_script_windows(get("codex").unwrap());
        assert!(c.contains("chatgpt.com/codex/install.ps1") && c.contains("& $codex login"));
        let claude = install_script_windows(get("claude").unwrap());
        assert!(claude.contains("https://claude.ai/install.ps1") && claude.contains(r".local\bin\claude.exe") && claude.contains("& $claude auth login"));
    }
}
