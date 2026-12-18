//! Item 4-62 stage 3: the setup screen a new user sees the first time labdesk opens.
//!
//! Four parts: the harnesses (found and installed with the existing buttons, item 4-47), phone
//! access through Tailscale (check, guide, one button for `tailscale serve`, then a QR code), the
//! project folder, and the start at logon.
//!
//! First access (user, 2026-12-17: "PC 전용 열쇠 링크", "windows의 경우 exe로 열리게"): labdesk
//! keeps a random key in its data folder. Double-clicking labdesk.exe opens the PC's browser at
//! `http://127.0.0.1:<port>/?key=<key>`. The key only works from the PC itself (a loopback
//! address in the Host header and no Tailscale header), so phones and other devices still log in
//! through Tailscale only.
//!
//! Tests (debug builds only): LABDESK_SETUP_TEST=1 shows the screen even with token login.
//! LABDESK_TAILSCALE_TEST=<script.mjs> runs that script with node instead of `tailscale`.
//! LABDESK_STARTUP_TEST=<folder> is the logon folder (on any operating system).

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use crate::AppState;

/// The file in the data folder that holds the PC's own key.
const KEY_FILE: &str = "local-key";
/// The cookie that carries the PC's own key after the first visit.
pub const LOCAL_COOKIE: &str = "labdesk_local";
/// The logon file. Windows: the same name scripts/install-windows.ps1 writes. macOS: a
/// LaunchAgent. Linux: an XDG autostart entry (item 4-62 stage 5).
const STARTUP_FILE: &str = if cfg!(windows) {
    "labdesk.vbs"
} else if cfg!(target_os = "macos") {
    "labdesk.plist"
} else {
    "labdesk.desktop"
};
/// The script in the data folder that starts the server with its options; the supervisor runs it.
pub const START_SCRIPT: &str = if cfg!(windows) { "start.cmd" } else { "start.sh" };

fn debug_env(name: &str) -> Option<String> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

// ---------------------------------------------------------------------------------------------
// The PC's own key

/// The key in `data_dir/local-key`, made the first time (a random token).
pub fn local_key(data_dir: &Path) -> std::io::Result<String> {
    let path = data_dir.join(KEY_FILE);
    if let Ok(t) = std::fs::read_to_string(&path) {
        let t = t.trim();
        if t.len() >= 32 && t.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Ok(t.to_owned());
        }
    }
    std::fs::create_dir_all(data_dir)?;
    let key = crate::random_token();
    std::fs::write(&path, &key)?;
    Ok(key)
}

/// The Host header names this PC itself (not a Tailscale name).
pub fn loopback_host(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host.rsplit_once(':').map_or(host, |(n, port)| if port.chars().all(|c| c.is_ascii_digit()) { n } else { host }),
    };
    matches!(name.to_ascii_lowercase().as_str(), "127.0.0.1" | "localhost" | "::1")
}

/// The address that opens labdesk on this PC with its key.
pub fn local_url(port: u16, key: &str) -> String {
    format!("http://127.0.0.1:{port}/?key={key}")
}

/// Open an address in the PC's default browser.
pub fn open_browser(url: &str) -> std::io::Result<()> {
    let mut cmd;
    if cfg!(windows) {
        // rundll32 hands the address to the default browser; `start` would need cmd quoting.
        cmd = std::process::Command::new("rundll32.exe");
        cmd.args(["url.dll,FileProtocolHandler", url]);
    } else if cfg!(target_os = "macos") {
        cmd = std::process::Command::new("open");
        cmd.arg(url);
    } else {
        cmd = std::process::Command::new("xdg-open");
        cmd.arg(url);
    }
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    cmd.spawn().map(|_| ())
}

// ---------------------------------------------------------------------------------------------
// When the screen shows

/// Decide at start whether the setup screen is needed. A data folder that already has sessions
/// is an existing install: it is marked done and never sees the screen. Token login is for tests
/// and PCs set up by hand: no screen there either (unless a test asks for it).
pub(crate) fn needed_at_start(data_dir: &Path, sessions: usize, token_login: bool) -> bool {
    let settings: Value = std::fs::read_to_string(data_dir.join("settings.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}));
    if settings.get("setupDone").and_then(Value::as_bool).unwrap_or(false) {
        return false;
    }
    if sessions > 0 {
        return false;
    }
    !token_login || debug_env("LABDESK_SETUP_TEST").is_some()
}

// ---------------------------------------------------------------------------------------------
// Tailscale

/// The Tailscale command line: on PATH, else where the official installers put it.
fn tailscale_program() -> Option<PathBuf> {
    if let Some(p) = crate::harness::on_path("tailscale") {
        return Some(p);
    }
    let known: &[&str] = if cfg!(windows) {
        &[r"C:\Program Files\Tailscale\tailscale.exe"]
    } else if cfg!(target_os = "macos") {
        &["/Applications/Tailscale.app/Contents/MacOS/Tailscale", "/usr/local/bin/tailscale", "/opt/homebrew/bin/tailscale"]
    } else {
        &["/usr/bin/tailscale", "/usr/local/bin/tailscale"]
    };
    known.iter().map(PathBuf::from).find(|p| p.is_file())
}

/// A `tailscale` command (std), or None when Tailscale is not installed.
pub fn tailscale_std(args: &[&str]) -> Option<std::process::Command> {
    let mut cmd = if let Some(script) = debug_env("LABDESK_TAILSCALE_TEST") {
        let mut c = std::process::Command::new("node");
        c.arg(script);
        c
    } else {
        std::process::Command::new(tailscale_program()?)
    };
    cmd.args(args).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    Some(cmd)
}

/// Run a `tailscale` command with a time limit. Err(None): not installed.
async fn tailscale(args: &[&str], secs: u64) -> Result<std::process::Output, Option<String>> {
    let cmd = tailscale_std(args).ok_or(None)?;
    let mut cmd = tokio::process::Command::from(cmd);
    cmd.kill_on_drop(true).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    match tokio::time::timeout(std::time::Duration::from_secs(secs), cmd.output()).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) => Err(Some(e.to_string())),
        Err(_) => Err(Some("시간 초과".into())),
    }
}

/// What the setup screen shows for phone access, from `tailscale status` and `serve status`.
/// `state` is one of: missing, stopped, login, approve, https, ready, other, error, on.
/// The account's login name is never sent to the page.
pub(crate) async fn tailscale_info(port: u16) -> Value {
    let status = match tailscale(&["status", "--json"], 15).await {
        Err(None) => return json!({ "state": "missing" }),
        Err(Some(e)) => return json!({ "state": "stopped", "error": e }),
        Ok(out) => serde_json::from_slice::<Value>(&out.stdout).unwrap_or(Value::Null),
    };
    let backend = status.get("BackendState").and_then(Value::as_str).unwrap_or("");
    if backend != "Running" {
        let state = match backend {
            "NeedsLogin" | "NoState" => "login",
            "NeedsMachineAuth" => "approve",
            _ => "stopped",
        };
        return json!({ "state": state });
    }
    let dns = status.pointer("/Self/DNSName").and_then(Value::as_str).unwrap_or("").trim_end_matches('.').to_ascii_lowercase();
    let https = status.get("CertDomains").and_then(Value::as_array).is_some_and(|d| !d.is_empty());
    if dns.is_empty() {
        return json!({ "state": "login" });
    }
    if !https {
        return json!({ "state": "https" });
    }
    // A serve setting that cannot be read is never taken as empty: the button would overwrite it.
    let serve = match tailscale(&["serve", "status", "--json"], 15).await {
        Ok(out) if out.status.success() && out.stdout.iter().all(u8::is_ascii_whitespace) => json!({}),
        Ok(out) if out.status.success() => match serde_json::from_slice::<Value>(&out.stdout) {
            Ok(v) => v,
            Err(e) => return json!({ "state": "error", "error": e.to_string() }),
        },
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let first = err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("알 수 없는 오류").to_owned();
            return json!({ "state": "error", "error": first });
        }
        Err(e) => return json!({ "state": "error", "error": e.unwrap_or_default() }),
    };
    let url = format!("https://{dns}/");
    match serve_target(&serve, &dns) {
        Some(t) if points_to_port(&t, port) => json!({ "state": "on", "url": url, "qr": qr_svg(&url) }),
        Some(t) => json!({ "state": "other", "target": t }),
        None => json!({ "state": "ready" }),
    }
}

/// What `tailscale serve` does for `https://<dns>/`, if anything: the proxy target, or a short
/// name of another handler (a folder, a file, text), which is never taken as free.
fn serve_target(serve: &Value, dns: &str) -> Option<String> {
    let web = serve.get("Web")?.as_object()?;
    let root = web
        .iter()
        .find(|(host, _)| host.eq_ignore_ascii_case(&format!("{dns}:443")))
        .and_then(|(_, v)| v.pointer("/Handlers/~1"))?;
    if let Some(proxy) = root.get("Proxy").and_then(Value::as_str) {
        return Some(proxy.to_owned());
    }
    let kind = root.as_object().and_then(|o| o.keys().next().cloned()).unwrap_or_else(|| "?".into());
    Some(format!("{kind} 설정"))
}

/// `http://127.0.0.1:8737`, `localhost:8737`, `8737` and the like.
fn points_to_port(target: &str, port: u16) -> bool {
    let rest = target.trim_end_matches('/');
    let rest = rest.strip_prefix("http://").unwrap_or(rest);
    let (host, p) = rest.rsplit_once(':').unwrap_or(("127.0.0.1", rest));
    matches!(host, "127.0.0.1" | "localhost" | "[::1]") && p == port.to_string()
}

/// The phone address as a QR code (SVG text).
fn qr_svg(url: &str) -> Option<String> {
    let code = qrcode::QrCode::new(url.as_bytes()).ok()?;
    Some(
        code.render::<qrcode::render::svg::Color>()
            .min_dimensions(200, 200)
            .dark_color(qrcode::render::svg::Color("#000000"))
            .light_color(qrcode::render::svg::Color("#ffffff"))
            .build(),
    )
}

/// "휴대폰 접속 켜기": `tailscale serve` sends `https://<this PC>.ts.net/` to labdesk. Only when
/// nothing else uses that address (the serve setting is one for the whole PC).
pub(crate) async fn turn_on_phone(state: &AppState) -> Result<String, String> {
    let port = state.port;
    let info = tailscale_info(port).await;
    match info["state"].as_str() {
        Some("on") => return Ok("휴대폰 접속이 이미 켜져 있습니다.".into()),
        Some("ready") => {}
        Some("other") => return Err("이 PC의 Tailscale 주소를 다른 프로그램이 쓰고 있습니다. 바꾸지 않았습니다.".into()),
        _ => return Err("먼저 위의 Tailscale 단계를 마치세요.".into()),
    }
    let target = format!("http://127.0.0.1:{port}");
    let out = tailscale(&["serve", "--bg", "--https=443", &target], 30).await.map_err(|e| match e {
        None => "Tailscale을 찾지 못했습니다.".to_owned(),
        Some(e) => format!("휴대폰 접속을 켜지 못했습니다: {e}"),
    })?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let first = err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("알 수 없는 오류");
        return Err(format!("휴대폰 접속을 켜지 못했습니다: {first}"));
    }
    refresh(state).await;
    // The tailnet login is learned when Tailscale answers (detect_login); ask once now too.
    if let Ok(Some(login)) = tokio::task::spawn_blocking(crate::own_tailscale_login).await {
        let mut logins = state.tailscale_logins.write().unwrap();
        if !logins.iter().any(|l| l.eq_ignore_ascii_case(&login)) {
            logins.push(login);
        }
    }
    Ok("휴대폰 접속을 켰습니다. 휴대폰에서 QR 코드를 찍으세요.".into())
}

/// Read Tailscale's state again and keep it for the page.
pub(crate) async fn refresh(state: &AppState) {
    let info = tailscale_info(state.port).await;
    *state.setup_tailscale.lock().unwrap() = info;
}

// ---------------------------------------------------------------------------------------------
// Start at logon. Windows: the Startup folder, like scripts/install-windows.ps1. macOS:
// ~/Library/LaunchAgents. Linux: the XDG autostart folder (GNOME, KDE, Xfce and others read it).

fn startup_dir() -> Option<PathBuf> {
    if let Some(d) = debug_env("LABDESK_STARTUP_TEST") {
        return Some(PathBuf::from(d));
    }
    if cfg!(windows) {
        let appdata = std::env::var_os("APPDATA")?;
        return Some(PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs\Startup"));
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    if cfg!(target_os = "macos") {
        return Some(home.join("Library").join("LaunchAgents"));
    }
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".config"));
    Some(config.join("autostart"))
}

/// `{ supported, on }`.
pub(crate) fn autostart_info() -> Value {
    match startup_dir() {
        Some(d) => json!({ "supported": true, "on": d.join(STARTUP_FILE).is_file() }),
        None => json!({ "supported": false, "on": false }),
    }
}

/// The start script that runs this server again with the same options: start.cmd on Windows,
/// start.sh elsewhere.
fn start_cmd_text(state: &AppState, exe: &Path) -> String {
    let q = |p: &Path| if cfg!(windows) { format!("\"{}\"", p.display()) } else { sh_quote(&p.to_string_lossy()) };
    let agent = state.agent_cfg();
    let mut args = vec![q(exe), "--agent".into(), q(&agent.program)];
    if let Some(mode) = agent.args.iter().position(|a| a == "--approval-mode").and_then(|i| agent.args.get(i + 1)) {
        args.push("--approval-mode".into());
        args.push(if cfg!(windows) { mode.clone() } else { sh_quote(mode) });
    }
    args.push("--data-dir".into());
    args.push(q(&state.data_dir));
    for p in &state.projects {
        args.push("--project".into());
        args.push(q(p));
    }
    let log = state.data_dir.join("server.log");
    if !cfg!(windows) {
        return format!("#!/bin/sh\n# Written by labdesk's setup screen.\nexec {} > {} 2>&1\n", args.join(" "), q(&log));
    }
    // cmd reads a batch file in the console code page; chcp 65001 lets the UTF-8 lines after it
    // carry paths with Korean and other non-ASCII names.
    format!("@echo off\r\nchcp 65001 >nul\r\nrem Written by labdesk's setup screen.\r\n{} > {} 2>&1\r\n", args.join(" "), q(&log))
}

/// A word inside single quotes for sh.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// A word for a desktop entry's Exec line (the XDG desktop entry spec's quoting).
fn desktop_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A string inside a property list.
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The logon file's bytes: it runs `exe --supervise data_dir` with no window.
fn startup_file_bytes(exe: &Path, data_dir: &Path) -> Vec<u8> {
    let (exe, data) = (exe.to_string_lossy(), data_dir.to_string_lossy());
    if cfg!(windows) {
        let text = format!(
            "' Starts labdesk with no window. Written by labdesk's setup screen.\r\nCreateObject(\"WScript.Shell\").Run \"\"\"{exe}\"\" --supervise \"\"{data}\"\"\", 0, False\r\n"
        );
        return utf16_bom(&text);
    }
    if cfg!(target_os = "macos") {
        return format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<!-- Written by labdesk's setup screen. -->\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  <string>labdesk</string>\n  <key>ProgramArguments</key>\n  <array>\n    <string>{}</string>\n    <string>--supervise</string>\n    <string>{}</string>\n  </array>\n  <key>RunAtLoad</key>\n  <true/>\n</dict>\n</plist>\n",
            xml_escape(&exe),
            xml_escape(&data)
        )
        .into_bytes();
    }
    format!(
        "[Desktop Entry]\nType=Application\nName=labdesk\nComment=Written by labdesk's setup screen.\nExec={} --supervise {}\nTerminal=false\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
        desktop_quote(&exe),
        desktop_quote(&data)
    )
    .into_bytes()
}

/// Windows Script Host reads a .vbs in the ANSI code page unless it is UTF-16 with a BOM.
fn utf16_bom(text: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE];
    for u in text.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// Turn the start at logon on or off. On: the supervisor starts start.cmd at logon (start.cmd
/// is written only when the install did not write one).
pub(crate) fn set_autostart(state: &AppState, on: bool) -> Result<String, String> {
    let dir = startup_dir().ok_or("자동 시작 폴더를 찾지 못했습니다 (HOME이 없습니다).")?;
    let vbs = dir.join(STARTUP_FILE);
    if !on {
        if vbs.is_file() {
            std::fs::remove_file(&vbs).map_err(|e| format!("자동 시작을 끄지 못했습니다: {e}"))?;
        }
        return Ok("자동 시작을 껐습니다.".into());
    }
    let exe = std::env::current_exe().map_err(|e| format!("labdesk 위치를 모릅니다: {e}"))?;
    let start = state.data_dir.join(START_SCRIPT);
    if !start.is_file() {
        std::fs::write(&start, start_cmd_text(state, &exe)).map_err(|e| format!("{START_SCRIPT}를 쓰지 못했습니다: {e}"))?;
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("자동 시작 폴더를 만들지 못했습니다: {e}"))?;
    std::fs::write(&vbs, startup_file_bytes(&exe, &state.data_dir)).map_err(|e| format!("자동 시작을 켜지 못했습니다: {e}"))?;
    Ok("자동 시작을 켰습니다. 다음 로그인부터 labdesk가 저절로 켜집니다.".into())
}

// ---------------------------------------------------------------------------------------------
// The page's part

/// The `setup` field of the sessions frame.
pub(crate) fn frame(state: &AppState) -> Value {
    json!({
        "needed": state.setup_needed.load(Ordering::Relaxed),
        "tailscale": state.setup_tailscale.lock().unwrap().clone(),
        "autostart": autostart_info(),
    })
}

/// "시작하기": the screen does not show again (settings can open it).
pub(crate) fn done(state: &AppState) {
    state.setup_needed.store(false, Ordering::Relaxed);
    state.save_setting("setupDone", json!(true));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_and_ports() {
        assert!(loopback_host("127.0.0.1:8737") && loopback_host("localhost") && loopback_host("[::1]:8737"));
        assert!(!loopback_host("pc.tail123.ts.net") && !loopback_host("evil.example:8737"));
        assert!(points_to_port("http://127.0.0.1:8737", 8737) && points_to_port("http://localhost:8737/", 8737));
        assert!(!points_to_port("http://127.0.0.1:3000", 8737) && !points_to_port("http://10.0.0.2:8737", 8737));
    }

    #[test]
    fn serve_target_reads_the_root_handler() {
        let serve = json!({ "TCP": { "443": { "HTTPS": true } }, "Web": { "pc.example.ts.net:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:8737" } } } } });
        assert_eq!(serve_target(&serve, "pc.example.ts.net").as_deref(), Some("http://127.0.0.1:8737"));
        assert_eq!(serve_target(&json!({}), "pc.example.ts.net"), None);
        let folder = json!({ "Web": { "pc.example.ts.net:443": { "Handlers": { "/": { "Path": "C:/site" } } } } });
        assert_eq!(serve_target(&folder, "pc.example.ts.net").as_deref(), Some("Path 설정"));
    }

    #[test]
    fn qr_is_svg() {
        let svg = qr_svg("https://pc.example.ts.net/").unwrap();
        assert!(svg.contains("<svg") && svg.contains("#000000"));
    }

    #[test]
    fn key_is_kept() {
        let dir = std::env::temp_dir().join(format!("labdesk-key-{}", std::process::id()));
        let a = local_key(&dir).unwrap();
        assert!(a.len() >= 32);
        assert_eq!(local_key(&dir).unwrap(), a);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn existing_installs_skip_the_screen() {
        let dir = std::env::temp_dir().join(format!("labdesk-setup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(needed_at_start(&dir, 0, false));
        assert!(!needed_at_start(&dir, 3, false));
        std::fs::write(dir.join("settings.json"), r#"{"setupDone":true}"#).unwrap();
        assert!(!needed_at_start(&dir, 0, false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn logon_file_runs_the_supervisor() {
        let text = String::from_utf8_lossy(&startup_file_bytes(Path::new("/opt/lab desk/labdesk"), Path::new("/home/a/.labdesk"))).into_owned();
        if cfg!(windows) {
            return;
        }
        if cfg!(target_os = "macos") {
            assert!(text.contains("<string>/opt/lab desk/labdesk</string>\n    <string>--supervise</string>") && text.contains("<key>RunAtLoad</key>"));
        } else {
            assert!(text.contains("Exec=\"/opt/lab desk/labdesk\" --supervise \"/home/a/.labdesk\"\n"), "{text}");
        }
        assert_eq!(desktop_quote(r#"a"$`\%b"#), r#""a\"\$\`\\%%b""#);
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        assert_eq!(xml_escape("a&<b>"), "a&amp;&lt;b&gt;");
    }
}
