//! labdesk-pi (item 4-46): an ACP agent on stdio backed by the pi coding agent.
//!
//! labdesk speaks ACP to its agents. pi speaks its own RPC (`pi --mode rpc`, JSON lines) and
//! serves one session per process. This bridge starts one pi process per ACP session and
//! translates both ways:
//! - session/new, resume, close, cancel, prompt and set_config_option become pi RPC commands;
//! - pi events become session/update notifications (message and thought chunks, tool calls,
//!   usage), and the end of a pi run (`agent_settled`) ends the ACP prompt;
//! - the labdesk pi extension (`pi/labdesk-ext.ts`) asks before every tool that is not
//!   read-only; its `confirm` dialog becomes a session/request_permission to labdesk.
//! The prompt `/compact` becomes pi's compact command, so labdesk's compaction works unchanged.
//! A pi process idle for IDLE_MS is closed; the next prompt starts it again on its session file.
//! With LABDESK_PI_HELPER=1 (labdesk's helpers and side chats, item 4-46 stage 4) pi runs with
//! reading tools only, no session file, no user packages, thinking "high", and a provider
//! error fails the prompt. With LABDESK_PI_WORKER=1 (the goal loop's candidate workers, stage 7)
//! pi has every tool, the user's packages and labdesk's guide, but no session file; thinking
//! "high" and a provider error fails the prompt, as for helpers.
//!
//! pi is found through its managed install (`~/.pi/agent/install/current-version`) and started
//! with node directly. Extensions: only pi's MCP support, labdesk's extension and the user's pi
//! packages except SKIP_PACKAGES (2026-12-01, user: ansys-mcp yes, pi-goal-x no).
//! labdesk starts the agent with no arguments. One-off commands for the settings (stage 7):
//! `version`, `latest` (pi's own check of the newest version), `update` (`pi update --self`) and
//! `skills <folder>` (the skills a session sees there, JSON).
//! Tests set LABDESK_PI_CLI to run another program in pi's place (`pi/fake-pi.mjs`, stage 6).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

const EXTENSION: &str = include_str!("../../pi/labdesk-ext.ts");
const IDLE_MS: u64 = 15 * 60 * 1000;
const SKIP_PACKAGES: &[&str] = &["pi-goal-x"];
const PERMISSION_TITLE: &str = "labdesk-permission";
/// Set by labdesk for its helper processes (review, gate, judge, journal, film, ...).
const HELPER_ENV: &str = "LABDESK_PI_HELPER";
const HELPER_THINKING: &str = "high";
/// Set by labdesk for the goal loop's candidate workers (item 4-46 stage 7).
const WORKER_ENV: &str = "LABDESK_PI_WORKER";
/// labdesk's agent guide (a file), given to session pi processes, not helpers.
const GUIDE_ENV: &str = "LABDESK_PI_GUIDE";
/// Tests only (debug builds): the pi program to run instead of the installed pi (`pi/fake-pi.mjs`).
const TEST_CLI_ENV: &str = "LABDESK_PI_CLI";

type Out = Arc<Mutex<tokio::io::Stdout>>;

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

async fn write_line(out: &Out, v: &Value) {
    let mut line = v.to_string().into_bytes();
    line.push(b'\n');
    let mut o = out.lock().await;
    let _ = o.write_all(&line).await;
    let _ = o.flush().await;
}

/// Where pi is and what it loads.
struct Install {
    cli: PathBuf,
    root: PathBuf,
    version: String,
    extension: PathBuf,
    packages: Vec<PathBuf>,
}

impl Install {
    fn find() -> Result<Self> {
        // labdesk's extension: written next to this program's data, refreshed on every start.
        let dir = std::env::var_os("LABDESK_DATA_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("pi");
        std::fs::create_dir_all(&dir)?;
        let extension = dir.join("labdesk-ext.ts");
        if std::fs::read_to_string(&extension).ok().as_deref() != Some(EXTENSION) {
            std::fs::write(&extension, EXTENSION)?;
        }
        // Tests (item 4-46 stage 6): another pi program, e.g. pi/fake-pi.mjs, without user packages.
        // Debug builds only: the installed (release) program always runs the real pi.
        if let Some(cli) = std::env::var_os(TEST_CLI_ENV).filter(|v| cfg!(debug_assertions) && !v.is_empty()).map(PathBuf::from) {
            if !cli.is_file() {
                bail!("{TEST_CLI_ENV} is not a file: {}", cli.display());
            }
            let root = cli.parent().map(Path::to_path_buf).unwrap_or_default();
            return Ok(Install { cli, root, version: "test".into(), extension, packages: Vec::new() });
        }
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).context("no home folder")?;
        let agent = PathBuf::from(home).join(".pi").join("agent");
        let root = agent.join("install");
        let version = std::fs::read_to_string(root.join("current-version")).context("pi is not installed (no ~/.pi/agent/install/current-version)")?.trim().to_owned();
        if version.is_empty() || !version.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c)) {
            bail!("pi's current-version is invalid");
        }
        let pkg = root.join("releases").join(&version).join("node_modules").join("@earendil-works").join("pi-coding-agent");
        let manifest: Value = serde_json::from_slice(&std::fs::read(pkg.join("package.json"))?)?;
        let bin = manifest.get("bin").and_then(|b| b.as_str().or_else(|| b.get("pi").and_then(|v| v.as_str()))).context("pi has no bin")?;
        let cli = pkg.join(bin);
        if !cli.is_file() {
            bail!("pi's cli is missing: {}", cli.display());
        }
        let packages = user_packages(&agent);
        Ok(Install { cli, root, version, extension, packages })
    }
}

/// The user's pi packages (settings.json `packages`) as folders, without SKIP_PACKAGES.
fn user_packages(agent: &Path) -> Vec<PathBuf> {
    let Ok(raw) = std::fs::read(agent.join("settings.json")) else { return Vec::new() };
    let Ok(settings) = serde_json::from_slice::<Value>(&raw) else { return Vec::new() };
    let mut out = Vec::new();
    for p in settings.get("packages").and_then(|v| v.as_array()).into_iter().flatten() {
        let source = p.as_str().or_else(|| p.get("source").and_then(|v| v.as_str())).unwrap_or("");
        if SKIP_PACKAGES.iter().any(|s| source.contains(s)) {
            continue;
        }
        let dir = if let Some(name) = source.strip_prefix("npm:") {
            let name = match name.rfind('@') {
                Some(i) if i > 0 => &name[..i],
                _ => name,
            };
            agent.join("npm").join("node_modules").join(name)
        } else if let Some(rest) = source.strip_prefix("git:") {
            let rest = rest.split('@').next().unwrap_or(rest);
            let mut d = agent.join("git");
            for part in rest.split('/').filter(|s| !s.is_empty()) {
                d.push(part);
            }
            d
        } else {
            continue;
        };
        if dir.is_dir() {
            out.push(dir);
        }
    }
    out
}

/// One pi process (one session).
struct Proc {
    stdin: Mutex<ChildStdin>,
    child: Mutex<Child>,
    pending: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    seq: AtomicU64,
    alive: AtomicBool,
}

impl Proc {
    async fn send(&self, cmd: Value, wait: Duration) -> Result<Value> {
        if !self.alive.load(Ordering::Relaxed) {
            bail!("pi stopped");
        }
        let id = format!("b{}", self.seq.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id.clone(), tx);
        let mut msg = cmd;
        msg["id"] = json!(id);
        let mut line = msg.to_string().into_bytes();
        line.push(b'\n');
        {
            let mut w = self.stdin.lock().await;
            w.write_all(&line).await?;
            w.flush().await?;
        }
        let resp = tokio::time::timeout(wait, rx).await.map_err(|_| anyhow!("pi did not answer in time"))?.map_err(|_| anyhow!("pi stopped"))?;
        if resp.get("success").and_then(|v| v.as_bool()) == Some(false) {
            bail!("{}", resp.get("error").and_then(|v| v.as_str()).unwrap_or("pi refused the command"));
        }
        Ok(resp.get("data").cloned().unwrap_or(Value::Null))
    }

    async fn raw(&self, msg: Value) {
        let mut line = msg.to_string().into_bytes();
        line.push(b'\n');
        let mut w = self.stdin.lock().await;
        let _ = w.write_all(&line).await;
        let _ = w.flush().await;
    }

    /// Close stdin (pi saves and exits); kill it if it does not exit soon.
    async fn stop(&self) {
        self.alive.store(false, Ordering::Relaxed);
        {
            let mut w = self.stdin.lock().await;
            let _ = w.shutdown().await;
        }
        let mut c = self.child.lock().await;
        if tokio::time::timeout(Duration::from_secs(10), c.wait()).await.is_err() {
            let _ = c.kill().await;
        }
    }
}

struct Sess {
    id: String,
    cwd: PathBuf,
    /// MCP servers in pi's shape, for LABDESK_MCP.
    mcp: Mutex<Value>,
    /// "provider/id" and the thinking level labdesk asked for (re-applied on every start).
    model: Mutex<Option<String>>,
    thinking: Mutex<Option<String>>,
    read_only: AtomicBool,
    proc: Mutex<Option<Arc<Proc>>>,
    last_used: AtomicU64,
    /// Set while a prompt waits for pi's `agent_settled`; gets `aborted`.
    turn: Mutex<Option<oneshot::Sender<bool>>>,
    /// Extension dialogs waiting for labdesk (answered "cancelled" on cancel).
    ui_pending: Mutex<Vec<String>>,
    /// The provider error that ended the current turn, unless pi retried it.
    error: Mutex<Option<String>>,
}

struct Bridge {
    out: Out,
    install: Install,
    sessions: Mutex<HashMap<String, Arc<Sess>>>,
    host_seq: AtomicU64,
    host_pending: Mutex<HashMap<u64, oneshot::Sender<Value>>>,
    models: Mutex<Option<Vec<Value>>>,
    /// A helper process (HELPER_ENV): a provider error fails the prompt, so labdesk does not
    /// read it as the answer and can ask OMP instead.
    helper: bool,
    /// A goal-loop worker (WORKER_ENV): all tools, no session file; errors fail the prompt.
    worker: bool,
}

impl Bridge {
    /// One question that labdesk reads as a result: no session file to come back to, thinking
    /// "high", and a provider error fails the prompt.
    fn one_off(&self) -> bool {
        self.helper || self.worker
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let out: Out = Arc::new(Mutex::new(tokio::io::stdout()));
    let install = Install::find()?;
    // Item 4-46 stage 7: one-off commands for labdesk's settings (skills, version, update).
    // labdesk starts the ACP agent with no arguments.
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("version") => {
            println!("{}", install.version);
            return Ok(());
        }
        Some("latest") => return latest_version(&install).await,
        Some("update") => return update(&install).await,
        Some("skills") => return skills(&install, args.get(1).map(PathBuf::from)).await,
        _ => {}
    }
    let bridge = Arc::new(Bridge {
        out,
        install,
        sessions: Mutex::new(HashMap::new()),
        host_seq: AtomicU64::new(1),
        host_pending: Mutex::new(HashMap::new()),
        models: Mutex::new(None),
        helper: std::env::var_os(HELPER_ENV).is_some_and(|v| v == "1"),
        worker: std::env::var_os(WORKER_ENV).is_some_and(|v| v == "1"),
    });
    // A helper process has no session file to come back to; labdesk ends it (a side chat after
    // 30 idle minutes), so it is never closed for being idle.
    if !bridge.one_off() {
        tokio::spawn(reap_idle(bridge.clone()));
    }
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let method = msg.get("method").and_then(|v| v.as_str()).map(str::to_owned);
        match (method, msg.get("id").cloned()) {
            (Some(method), Some(id)) => {
                let b = bridge.clone();
                tokio::spawn(async move {
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    let reply = match handle(&b, &method, params).await {
                        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                        Err(e) => {
                            let code = if e.to_string().starts_with("unknown method") { -32601 } else { -32603 };
                            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": format!("{e:#}") } })
                        }
                    };
                    write_line(&b.out, &reply).await;
                });
            }
            (Some(method), None) => {
                let b = bridge.clone();
                tokio::spawn(async move {
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    if method == "session/cancel" {
                        cancel(&b, &params).await;
                    }
                });
            }
            (None, Some(id)) => {
                if let Some(n) = id.as_u64()
                    && let Some(tx) = bridge.host_pending.lock().await.remove(&n)
                {
                    let _ = tx.send(msg);
                }
            }
            (None, None) => {}
        }
    }
    // labdesk closed our stdin: stop every pi.
    let sessions: Vec<_> = bridge.sessions.lock().await.values().cloned().collect();
    for s in sessions {
        if let Some(p) = s.proc.lock().await.take() {
            p.stop().await;
        }
    }
    Ok(())
}

fn node(install: &Install) -> Command {
    let mut cmd = Command::new("node");
    cmd.env("PI_MANAGED_INSTALL_ROOT", &install.root).stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

/// `labdesk-pi latest`: the newest pi version, asked the way pi asks (its own version check:
/// pi.dev/api/latest-version, honouring PI_OFFLINE). Prints nothing when it cannot tell.
async fn latest_version(install: &Install) -> Result<()> {
    if std::env::var_os(TEST_CLI_ENV).is_some() && cfg!(debug_assertions) {
        println!("{}", std::env::var("FAKE_PI_LATEST").unwrap_or_default());
        return Ok(());
    }
    // pi's cli may sit in dist/bundle; the check is dist/utils/version-check.js.
    let check = install.cli.ancestors().map(|d| d.join("utils").join("version-check.js")).find(|p| p.is_file()).context("pi's version check is missing")?;
    let script = format!(
        "import('node:url').then(u => import(u.pathToFileURL({:?}).href)).then(m => m.getLatestPiVersion({:?})).then(v => console.log(v || ''), e => {{ console.error(String(e)); console.log('') }})",
        check.to_string_lossy(),
        install.version
    );
    let out = tokio::time::timeout(Duration::from_secs(30), node(install).args(["--input-type=module", "-e", &script]).output()).await.context("pi version check timed out")??;
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    Ok(())
}

/// `labdesk-pi update`: pi updates itself (`pi update --self`). labdesk runs it only when the
/// user asks and nothing runs.
async fn update(install: &Install) -> Result<()> {
    let out = tokio::time::timeout(Duration::from_secs(600), node(install).arg(&install.cli).args(["update", "--self"]).output()).await.context("pi update timed out")??;
    print!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if !out.status.success() {
        bail!("pi update failed ({})", out.status);
    }
    Ok(())
}

/// `labdesk-pi skills <folder>`: the skills a session pi in that folder sees (with the user's
/// packages, as a session gets them), as JSON `{ "skills": [{ name, description, source, dir }] }`.
async fn skills(install: &Install, dir: Option<PathBuf>) -> Result<()> {
    let dir = dir.filter(|d| d.is_dir()).context("skills: no such folder")?;
    let mut cmd = node(install);
    cmd.arg(&install.cli).args(["--mode", "rpc", "-ne", "--no-session", "-np", "-nc"]);
    for p in &install.packages {
        cmd.arg("-e").arg(p);
    }
    cmd.current_dir(&dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().context("could not start pi (node)")?;
    let mut stdin = child.stdin.take().context("pi stdin")?;
    stdin.write_all(b"{\"type\":\"get_commands\",\"id\":\"skills\"}\n").await?;
    stdin.flush().await?;
    let mut lines = BufReader::new(child.stdout.take().context("pi stdout")?).lines();
    let found = tokio::time::timeout(Duration::from_secs(60), async {
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
            if m.get("id").and_then(|v| v.as_str()) == Some("skills") {
                return Some(m);
            }
        }
        None
    })
    .await
    .ok()
    .flatten();
    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
    let _ = child.kill().await;
    let m = found.context("pi did not list its commands")?;
    let list: Vec<Value> = m
        .pointer("/data/commands")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter(|c| c.get("source").and_then(|v| v.as_str()) == Some("skill"))
        .filter_map(|c| {
            let name = c.get("name")?.as_str()?;
            let file = c.pointer("/sourceInfo/path").and_then(|v| v.as_str());
            Some(json!({
                "name": name.strip_prefix("skill:").unwrap_or(name),
                "description": c.get("description"),
                "source": c.pointer("/sourceInfo/scope"),
                "dir": file.and_then(|f| Path::new(f).parent()).map(|p| p.to_string_lossy().into_owned()),
            }))
        })
        .collect();
    println!("{}", json!({ "skills": list }));
    Ok(())
}

async fn handle(b: &Arc<Bridge>, method: &str, params: Value) -> Result<Value> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": 1,
            "agentInfo": { "name": "pi", "title": "pi", "version": b.install.version },
            "authMethods": [],
            "agentCapabilities": {
                "loadSession": false,
                "mcpCapabilities": { "http": true, "sse": false },
                "promptCapabilities": { "image": true, "embeddedContext": true },
                "sessionCapabilities": { "resume": {}, "close": {} }
            }
        })),
        "session/new" => new_session(b, &params).await,
        "session/resume" | "session/load" => resume_session(b, &params).await,
        "session/set_config_option" => set_option(b, &params).await,
        "session/prompt" => prompt(b, &params).await,
        "session/close" => {
            let id = str_param(&params, "sessionId")?;
            if let Some(s) = b.sessions.lock().await.remove(&id)
                && let Some(p) = s.proc.lock().await.take()
            {
                p.stop().await;
            }
            Ok(json!({}))
        }
        "session/list" => Ok(json!({ "sessions": [] })),
        other => bail!("unknown method {other}"),
    }
}

fn str_param(params: &Value, key: &str) -> Result<String> {
    params.get(key).and_then(|v| v.as_str()).map(str::to_owned).with_context(|| format!("{key} missing"))
}

/// ACP `mcpServers` (a list) in pi's `mcp.json` shape (a map by name).
fn mcp_for_pi(list: &Value) -> Value {
    let mut map = serde_json::Map::new();
    for s in list.as_array().into_iter().flatten() {
        let Some(name) = s.get("name").and_then(|v| v.as_str()) else { continue };
        let pairs = |key: &str| -> serde_json::Map<String, Value> {
            s.get(key)
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|p| Some((p.get("name")?.as_str()?.to_owned(), json!(p.get("value")?.as_str()?))))
                .collect()
        };
        if let Some(url) = s.get("url").and_then(|v| v.as_str()) {
            map.insert(name.to_owned(), json!({ "url": url, "headers": pairs("headers") }));
        } else if let Some(cmd) = s.get("command").and_then(|v| v.as_str()) {
            map.insert(name.to_owned(), json!({ "command": cmd, "args": s.get("args").cloned().unwrap_or(json!([])), "env": pairs("env") }));
        }
    }
    Value::Object(map)
}

/// Start a pi process. Returns it and its event stream.
async fn start_pi(b: &Bridge, cwd: &Path, mcp: &Value, session: Option<&str>, model: Option<&str>, thinking: Option<&str>) -> Result<(Arc<Proc>, mpsc::UnboundedReceiver<Value>)> {
    let mut cmd = Command::new("node");
    cmd.arg(&b.install.cli).args(["--mode", "rpc", "-ne", "-e", "builtin:mcp", "-e"]).arg(&b.install.extension);
    if b.helper {
        // Item 4-46 stage 4: one question with reading tools only. No session file, no user
        // packages, skills, prompt templates or AGENTS.md.
        cmd.args(["--no-session", "-ns", "-np", "-nc", "--tools", "read,grep,find,ls"]);
    } else {
        for p in &b.install.packages {
            cmd.arg("-e").arg(p);
        }
        // labdesk's agent guide on top of pi's own prompt, as OMP gets it (item 4-46 stage 7).
        if let Some(guide) = std::env::var_os(GUIDE_ENV).map(PathBuf::from).filter(|p| p.is_file()) {
            cmd.arg("--append-system-prompt").arg(guide);
        }
        if b.worker {
            cmd.arg("--no-session");
        }
    }
    if let Some(id) = session {
        cmd.args(["--session", id]);
    }
    if let Some((provider, id)) = model.and_then(|m| m.split_once('/')) {
        cmd.args(["--provider", provider, "--model", id]);
    }
    // labdesk's OMP helpers think at "high" (OMP's default, checked 2026-12-01); pi's default
    // is "xhigh", which would make every review slower and dearer.
    let thinking = thinking.or(b.one_off().then_some(HELPER_THINKING));
    if let Some(t) = thinking.filter(|t| *t != "auto") {
        cmd.args(["--thinking", t]);
    }
    cmd.current_dir(cwd)
        .env("PI_MANAGED_INSTALL_ROOT", &b.install.root)
        .env("LABDESK_MCP", mcp.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = cmd.spawn().context("could not start pi (node)")?;
    let stdin = child.stdin.take().context("pi stdin")?;
    let stdout = child.stdout.take().context("pi stdout")?;
    let proc = Arc::new(Proc { stdin: Mutex::new(stdin), child: Mutex::new(child), pending: Mutex::new(HashMap::new()), seq: AtomicU64::new(1), alive: AtomicBool::new(true) });
    let (tx, rx) = mpsc::unbounded_channel();
    let p = proc.clone();
    tokio::spawn(async move {
        // pi writes strict JSON lines (LF); text inside never holds a raw newline.
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
            if m.get("type").and_then(|v| v.as_str()) == Some("response")
                && let Some(id) = m.get("id").and_then(|v| v.as_str())
                && let Some(w) = p.pending.lock().await.remove(id)
            {
                let _ = w.send(m);
                continue;
            }
            if tx.send(m).is_err() {
                break;
            }
        }
        p.alive.store(false, Ordering::Relaxed);
        p.pending.lock().await.clear();
    });
    Ok((proc, rx))
}

/// The session's pi process, started again on its session file when it was closed.
async fn ensure_proc(b: &Arc<Bridge>, s: &Arc<Sess>) -> Result<Arc<Proc>> {
    let mut slot = s.proc.lock().await;
    if let Some(p) = slot.as_ref()
        && p.alive.load(Ordering::Relaxed)
    {
        return Ok(p.clone());
    }
    let mcp = s.mcp.lock().await.clone();
    let model = s.model.lock().await.clone();
    let thinking = s.thinking.lock().await.clone();
    let (proc, rx) = start_pi(b, &s.cwd, &mcp, Some(&s.id), model.as_deref(), thinking.as_deref()).await?;
    let state = proc.send(json!({ "type": "get_state" }), Duration::from_secs(60)).await?;
    if state.get("sessionId").and_then(|v| v.as_str()) != Some(s.id.as_str()) {
        proc.stop().await;
        bail!("pi could not open session {}", s.id);
    }
    tokio::spawn(pump(b.clone(), s.clone(), rx));
    if s.read_only.load(Ordering::Relaxed) {
        proc.send(json!({ "type": "prompt", "message": "/labdesk-readonly on" }), Duration::from_secs(30)).await?;
    }
    *slot = Some(proc.clone());
    Ok(proc)
}

async fn new_session(b: &Arc<Bridge>, params: &Value) -> Result<Value> {
    let cwd = PathBuf::from(str_param(params, "cwd")?);
    let mcp = mcp_for_pi(params.get("mcpServers").unwrap_or(&Value::Null));
    let (proc, rx) = start_pi(b, &cwd, &mcp, None, None, None).await?;
    let state = proc.send(json!({ "type": "get_state" }), Duration::from_secs(60)).await?;
    let id = state.get("sessionId").and_then(|v| v.as_str()).context("pi gave no session id")?.to_owned();
    let s = Arc::new(Sess {
        id: id.clone(),
        cwd,
        mcp: Mutex::new(mcp),
        model: Mutex::new(None),
        thinking: Mutex::new(b.one_off().then(|| HELPER_THINKING.to_owned())),
        read_only: AtomicBool::new(false),
        proc: Mutex::new(Some(proc.clone())),
        last_used: AtomicU64::new(now_ms()),
        turn: Mutex::new(None),
        ui_pending: Mutex::new(Vec::new()),
        error: Mutex::new(None),
    });
    b.sessions.lock().await.insert(id.clone(), s.clone());
    tokio::spawn(pump(b.clone(), s.clone(), rx));
    let options = config_options(b, &s, &proc).await?;
    tokio::spawn(announce_commands(b.clone(), s.clone()));
    Ok(json!({ "sessionId": id, "configOptions": options }))
}

async fn resume_session(b: &Arc<Bridge>, params: &Value) -> Result<Value> {
    let id = str_param(params, "sessionId")?;
    let mcp = mcp_for_pi(params.get("mcpServers").unwrap_or(&Value::Null));
    let known = b.sessions.lock().await.get(&id).cloned();
    let s = match known {
        Some(s) => {
            *s.mcp.lock().await = mcp;
            s
        }
        None => {
            let cwd = PathBuf::from(str_param(params, "cwd")?);
            let s = Arc::new(Sess {
                id: id.clone(),
                cwd,
                mcp: Mutex::new(mcp),
                model: Mutex::new(None),
                thinking: Mutex::new(b.one_off().then(|| HELPER_THINKING.to_owned())),
                read_only: AtomicBool::new(false),
                proc: Mutex::new(None),
                last_used: AtomicU64::new(now_ms()),
                turn: Mutex::new(None),
                ui_pending: Mutex::new(Vec::new()),
                error: Mutex::new(None),
            });
            s
        }
    };
    let proc = ensure_proc(b, &s).await.map_err(|e| anyhow!("session not found: {e:#}"))?;
    b.sessions.lock().await.insert(id, s.clone());
    let options = config_options(b, &s, &proc).await?;
    tokio::spawn(announce_commands(b.clone(), s.clone()));
    Ok(json!({ "configOptions": options }))
}

async fn models(b: &Bridge, proc: &Proc) -> Vec<Value> {
    if let Some(m) = b.models.lock().await.clone() {
        return m;
    }
    let list: Vec<Value> = proc
        .send(json!({ "type": "get_available_models" }), Duration::from_secs(60))
        .await
        .ok()
        .and_then(|d| d.get("models").and_then(|v| v.as_array()).cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|m| {
            let value = format!("{}/{}", m.get("provider")?.as_str()?, m.get("id")?.as_str()?);
            let name = m.get("name").and_then(|v| v.as_str()).unwrap_or(&value).to_owned();
            Some(json!({ "value": value, "name": name }))
        })
        .collect();
    if !list.is_empty() {
        *b.models.lock().await = Some(list.clone());
    }
    list
}

async fn config_options(b: &Bridge, s: &Sess, proc: &Proc) -> Result<Value> {
    let state = proc.send(json!({ "type": "get_state" }), Duration::from_secs(60)).await?;
    let model = state.get("model").and_then(|m| Some(format!("{}/{}", m.get("provider")?.as_str()?, m.get("id")?.as_str()?))).unwrap_or_default();
    let thinking = state.get("thinkingLevel").and_then(|v| v.as_str()).unwrap_or("off").to_owned();
    let levels: Vec<Value> = proc
        .send(json!({ "type": "get_available_thinking_levels" }), Duration::from_secs(30))
        .await
        .ok()
        .and_then(|d| d.get("levels").and_then(|v| v.as_array()).cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|l| l.as_str().map(|l| json!({ "value": l, "name": l })))
        .collect();
    let mode = if s.read_only.load(Ordering::Relaxed) { "plan" } else { "default" };
    Ok(json!([
        { "id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": mode,
          "options": [ { "value": "default", "name": "Default" }, { "value": "plan", "name": "Plan", "description": "Read-only tools" } ] },
        { "id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": model, "options": models(b, proc).await },
        { "id": "thinking", "name": "Thinking", "category": "thought_level", "type": "select", "currentValue": thinking, "options": levels }
    ]))
}

async fn session(b: &Bridge, params: &Value) -> Result<Arc<Sess>> {
    let id = str_param(params, "sessionId")?;
    b.sessions.lock().await.get(&id).cloned().with_context(|| format!("unknown session {id}"))
}

async fn set_option(b: &Arc<Bridge>, params: &Value) -> Result<Value> {
    let s = session(b, params).await?;
    let key = str_param(params, "configId")?;
    let value = params.get("value").and_then(|v| v.as_str()).unwrap_or("").to_owned();
    let proc = ensure_proc(b, &s).await?;
    match key.as_str() {
        "model" => {
            let (provider, id) = value.split_once('/').context("model must be provider/id")?;
            proc.send(json!({ "type": "set_model", "provider": provider, "modelId": id }), Duration::from_secs(60)).await?;
            *s.model.lock().await = Some(value);
            // pi resets the thinking level to its default on a model change.
            if let Some(t) = s.thinking.lock().await.clone().filter(|t| t != "auto") {
                let _ = proc.send(json!({ "type": "set_thinking_level", "level": t }), Duration::from_secs(30)).await;
            }
        }
        "thinking" => {
            if value != "auto" {
                // A level the model lacks is refused; labdesk reads back the level in use.
                let _ = proc.send(json!({ "type": "set_thinking_level", "level": value }), Duration::from_secs(30)).await;
            }
            *s.thinking.lock().await = Some(value);
        }
        "mode" => {
            let on = value == "plan";
            s.read_only.store(on, Ordering::Relaxed);
            proc.send(json!({ "type": "prompt", "message": if on { "/labdesk-readonly on" } else { "/labdesk-readonly off" } }), Duration::from_secs(30)).await?;
        }
        other => bail!("unknown option {other}"),
    }
    Ok(json!({ "configOptions": config_options(b, &s, &proc).await? }))
}

async fn notify(b: &Bridge, session: &str, update: Value) {
    write_line(&b.out, &json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": session, "update": update } })).await;
}

async fn say(b: &Bridge, session: &str, text: &str) {
    notify(b, session, json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } })).await;
}

async fn announce_commands(b: Arc<Bridge>, s: Arc<Sess>) {
    let Some(proc) = s.proc.lock().await.clone() else { return };
    let Ok(data) = proc.send(json!({ "type": "get_commands" }), Duration::from_secs(30)).await else { return };
    let list: Vec<Value> = data
        .get("commands")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let name = c.get("name")?.as_str()?;
            (!name.starts_with("labdesk-")).then(|| json!({ "name": name, "description": c.get("description").and_then(|v| v.as_str()).unwrap_or("") }))
        })
        .chain(std::iter::once(json!({ "name": "compact", "description": "대화를 압축합니다" })))
        .collect();
    notify(&b, &s.id, json!({ "sessionUpdate": "available_commands_update", "availableCommands": list })).await;
}

async fn prompt(b: &Arc<Bridge>, params: &Value) -> Result<Value> {
    let s = session(b, params).await?;
    s.last_used.store(now_ms(), Ordering::Relaxed);
    let mut text = String::new();
    let mut images = Vec::new();
    for block in params.get("prompt").and_then(|v| v.as_array()).into_iter().flatten() {
        match block.get("type").and_then(|v| v.as_str()) {
            Some("text") => text.push_str(block.get("text").and_then(|v| v.as_str()).unwrap_or("")),
            Some("image") => images.push(json!({ "type": "image", "data": block.get("data"), "mimeType": block.get("mimeType") })),
            Some("resource") => {
                if let Some(t) = block.pointer("/resource/text").and_then(|v| v.as_str()) {
                    text.push_str("\n\n");
                    text.push_str(t);
                }
            }
            Some("resource_link") => {
                if let Some(u) = block.get("uri").and_then(|v| v.as_str()) {
                    text.push_str("\n");
                    text.push_str(u);
                }
            }
            _ => {}
        }
    }
    let proc = ensure_proc(b, &s).await?;
    let trimmed = text.trim();
    if trimmed == "/compact" {
        match proc.send(json!({ "type": "compact" }), Duration::from_secs(900)).await {
            Ok(_) => say(b, &s.id, "대화를 압축했습니다.").await,
            Err(e) => say(b, &s.id, &format!("압축하지 못했습니다: {e:#}")).await,
        }
        usage(b, &s, &proc).await;
        return Ok(json!({ "stopReason": "end_turn" }));
    }
    if trimmed.starts_with("/advisor") {
        say(b, &s.id, "pi에는 조언자(advisor)가 없습니다.").await;
        return Ok(json!({ "stopReason": "end_turn" }));
    }
    let (tx, rx) = oneshot::channel();
    *s.turn.lock().await = Some(tx);
    s.error.lock().await.take();
    let mut cmd = json!({ "type": "prompt", "message": text });
    if !images.is_empty() {
        cmd["images"] = json!(images);
    }
    let accepted = proc.send(cmd, Duration::from_secs(120)).await;
    let disposition = match accepted {
        Ok(d) => d.get("disposition").and_then(|v| v.as_str()).unwrap_or("started").to_owned(),
        Err(e) => {
            s.turn.lock().await.take();
            return Err(e);
        }
    };
    let aborted = if disposition == "handled" {
        s.turn.lock().await.take();
        false
    } else {
        rx.await.map_err(|_| anyhow!("pi stopped during the turn"))?
    };
    s.last_used.store(now_ms(), Ordering::Relaxed);
    // The cost first: a failed answer can cost money too.
    usage(b, &s, &proc).await;
    if let Some(err) = s.error.lock().await.take() {
        if b.one_off() {
            // A helper's or worker's answer is read as a result: fail the prompt so labdesk asks
            // OMP (a helper) or tries the next model (a worker).
            bail!("pi: {err}");
        }
        // A session shows it at the end of the answer, as OMP does (rate limits switch the
        // goal loop's model).
        say(b, &s.id, &format!("\n\n{err}")).await;
    }
    Ok(json!({ "stopReason": if aborted { "cancelled" } else { "end_turn" } }))
}

/// Context use and the session's cumulative cost, as OMP reports them.
async fn usage(b: &Bridge, s: &Sess, proc: &Proc) {
    let Ok(st) = proc.send(json!({ "type": "get_session_stats" }), Duration::from_secs(30)).await else { return };
    let used = st.pointer("/contextUsage/tokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let size = st.pointer("/contextUsage/contextWindow").and_then(|v| v.as_u64()).unwrap_or(0);
    let cost = st.get("cost").and_then(|v| v.as_f64()).unwrap_or(0.0);
    notify(b, &s.id, json!({ "sessionUpdate": "usage_update", "used": used, "size": size, "cost": { "amount": cost, "currency": "USD" } })).await;
}

async fn cancel(b: &Arc<Bridge>, params: &Value) {
    let Ok(s) = session(b, params).await else { return };
    let proc = s.proc.lock().await.clone();
    if let Some(p) = proc {
        let pending: Vec<String> = std::mem::take(&mut *s.ui_pending.lock().await);
        for id in pending {
            p.raw(json!({ "type": "extension_ui_response", "id": id, "cancelled": true })).await;
        }
        let _ = p.send(json!({ "type": "abort" }), Duration::from_secs(30)).await;
    }
}

fn tool_kind(tool: &str) -> &'static str {
    match tool {
        "read" => "read",
        "write" | "edit" => "edit",
        "bash" | "powershell" => "execute",
        "grep" | "find" | "ls" => "search",
        _ => "other",
    }
}

fn tool_paths(cwd: &Path, args: &Value) -> Vec<Value> {
    ["path", "file_path"]
        .iter()
        .filter_map(|k| args.get(*k).and_then(|v| v.as_str()))
        .filter(|p| !p.is_empty())
        .map(|p| json!({ "path": cwd.join(p).to_string_lossy() }))
        .collect()
}

fn tool_title(tool: &str, args: &Value) -> String {
    let detail = ["command", "path", "file_path", "pattern"].iter().find_map(|k| args.get(*k).and_then(|v| v.as_str())).unwrap_or("");
    let detail: String = detail.chars().take(80).collect();
    if detail.is_empty() { tool.to_owned() } else { format!("{tool} {detail}") }
}

/// pi events of one session's process.
async fn pump(b: Arc<Bridge>, s: Arc<Sess>, mut rx: mpsc::UnboundedReceiver<Value>) {
    while let Some(m) = rx.recv().await {
        let kind = m.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "message_update" => {
                let e = m.get("assistantMessageEvent").unwrap_or(&Value::Null);
                let delta = e.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                match e.get("type").and_then(|v| v.as_str()) {
                    Some("text_delta") if !delta.is_empty() => say(&b, &s.id, delta).await,
                    Some("thinking_delta") if !delta.is_empty() => {
                        notify(&b, &s.id, json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": delta } })).await
                    }
                    _ => {}
                }
            }
            "message_end" => {
                // A provider error ends the run unless pi retries it (auto_retry_start). It is
                // kept until the run ends; prompt() then reports it.
                let msg = m.get("message").unwrap_or(&Value::Null);
                if msg.get("role").and_then(|v| v.as_str()) == Some("assistant") {
                    let err = (msg.get("stopReason").and_then(|v| v.as_str()) == Some("error"))
                        .then(|| msg.get("errorMessage").and_then(|v| v.as_str()).unwrap_or("provider error").to_owned());
                    *s.error.lock().await = err;
                }
            }
            "auto_retry_start" => {
                s.error.lock().await.take();
            }
            "tool_execution_start" => {
                let tool = m.get("toolName").and_then(|v| v.as_str()).unwrap_or("tool");
                let args = m.get("args").cloned().unwrap_or(Value::Null);
                notify(&b, &s.id, json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": m.get("toolCallId"),
                    "title": tool_title(tool, &args),
                    "kind": tool_kind(tool),
                    "status": "pending",
                    "rawInput": args,
                    "locations": tool_paths(&s.cwd, &args),
                }))
                .await;
            }
            "tool_execution_end" => {
                let failed = m.get("isError").and_then(|v| v.as_bool()).unwrap_or(false);
                notify(&b, &s.id, json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": m.get("toolCallId"),
                    "status": if failed { "failed" } else { "completed" },
                    "rawOutput": m.get("result"),
                }))
                .await;
            }
            "agent_settled" => {
                let aborted = m.get("aborted").and_then(|v| v.as_bool()).unwrap_or(false);
                if let Some(tx) = s.turn.lock().await.take() {
                    let _ = tx.send(aborted);
                }
            }
            "extension_ui_request" => {
                let b2 = b.clone();
                let s2 = s.clone();
                tokio::spawn(async move { ui_request(b2, s2, m).await });
            }
            _ => {}
        }
    }
    // The process ended: a waiting prompt fails instead of hanging.
    s.turn.lock().await.take();
}

/// A dialog from a pi extension. labdesk's permission dialog goes to labdesk as an ACP
/// permission request; other dialogs are dismissed (labdesk has no place to show them).
async fn ui_request(b: Arc<Bridge>, s: Arc<Sess>, m: Value) {
    let Some(id) = m.get("id").and_then(|v| v.as_str()).map(str::to_owned) else { return };
    let method = m.get("method").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(method, "select" | "confirm" | "input" | "editor") {
        return; // fire-and-forget (notify, status, widgets)
    }
    let Some(proc) = s.proc.lock().await.clone() else { return };
    if method != "confirm" || m.get("title").and_then(|v| v.as_str()) != Some(PERMISSION_TITLE) {
        proc.raw(json!({ "type": "extension_ui_response", "id": id, "cancelled": true })).await;
        return;
    }
    s.ui_pending.lock().await.push(id.clone());
    let ask: Value = m.get("message").and_then(|v| v.as_str()).and_then(|t| serde_json::from_str(t).ok()).unwrap_or(Value::Null);
    let tool = ask.get("tool").and_then(|v| v.as_str()).unwrap_or("tool").to_owned();
    let input = ask.get("input").cloned().unwrap_or(Value::Null);
    let locations: Vec<Value> = ask.get("paths").and_then(|v| v.as_array()).into_iter().flatten().filter_map(|p| p.as_str().map(|p| json!({ "path": p }))).collect();
    let n = b.host_seq.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    b.host_pending.lock().await.insert(n, tx);
    write_line(&b.out, &json!({
        "jsonrpc": "2.0",
        "id": n,
        "method": "session/request_permission",
        "params": {
            "sessionId": s.id,
            "toolCall": { "toolCallId": ask.get("toolCallId"), "title": tool_title(&tool, &input), "kind": tool_kind(&tool), "rawInput": input, "locations": locations },
            "options": [
                { "optionId": "allow_once", "name": "허용", "kind": "allow_once" },
                { "optionId": "reject_once", "name": "거부", "kind": "reject_once" }
            ]
        }
    }))
    .await;
    let reply = rx.await.unwrap_or(Value::Null);
    let allowed = reply.pointer("/result/outcome/outcome").and_then(|v| v.as_str()) == Some("selected")
        && reply.pointer("/result/outcome/optionId").and_then(|v| v.as_str()).is_some_and(|o| o.starts_with("allow"));
    // Cancelled meanwhile (the id is gone): pi already got its answer.
    let still = {
        let mut list = s.ui_pending.lock().await;
        let before = list.len();
        list.retain(|x| x != &id);
        list.len() != before
    };
    if still {
        proc.raw(json!({ "type": "extension_ui_response", "id": id, "confirmed": allowed })).await;
    }
}

/// Close pi processes nobody used for IDLE_MS (not during a turn).
async fn reap_idle(b: Arc<Bridge>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let sessions: Vec<_> = b.sessions.lock().await.values().cloned().collect();
        for s in sessions {
            if s.turn.lock().await.is_some() || now_ms().saturating_sub(s.last_used.load(Ordering::Relaxed)) < IDLE_MS {
                continue;
            }
            let p = s.proc.lock().await.take();
            if let Some(p) = p {
                p.stop().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acp_mcp_list_becomes_pi_map() {
        let list = json!([
            { "type": "http", "name": "labdesk", "url": "http://127.0.0.1:8737/mcp/k", "headers": [{ "name": "X", "value": "1" }] },
            { "name": "files", "command": "node", "args": ["s.js"], "env": [{ "name": "A", "value": "b" }] }
        ]);
        let m = mcp_for_pi(&list);
        assert_eq!(m["labdesk"]["url"], "http://127.0.0.1:8737/mcp/k");
        assert_eq!(m["labdesk"]["headers"]["X"], "1");
        assert_eq!(m["files"]["command"], "node");
        assert_eq!(m["files"]["env"]["A"], "b");
    }

    #[test]
    fn packages_skip_goal_x() {
        let dir = std::env::temp_dir().join(format!("labdesk-pi-test-{}", now_ms()));
        std::fs::create_dir_all(dir.join("npm/node_modules/pi-goal-x")).unwrap();
        std::fs::create_dir_all(dir.join("git/github.com/me/ansys-mcp")).unwrap();
        std::fs::write(dir.join("settings.json"), r#"{"packages":["npm:pi-goal-x","git:github.com/me/ansys-mcp@v0.13.0"]}"#).unwrap();
        let p = user_packages(&dir);
        assert_eq!(p, vec![dir.join("git").join("github.com").join("me").join("ansys-mcp")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tools_map_to_acp_kinds() {
        assert_eq!(tool_kind("write"), "edit");
        assert_eq!(tool_kind("powershell"), "execute");
        assert_eq!(tool_kind("mcp__x__y"), "other");
        let paths = tool_paths(Path::new("C:/p"), &json!({ "path": "a.txt" }));
        assert_eq!(paths.len(), 1);
    }
}
