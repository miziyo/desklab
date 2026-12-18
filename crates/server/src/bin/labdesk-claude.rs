//! Item 4-60: ACP over stdin/stdout, with one Claude Code stream-json child per chat.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex as SyncMutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Stdout};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until, timeout};

const MISSING: &str = "Claude Code를 실행하지 못했습니다.";
const LOGGED_OUT: &str = "Claude Code에 로그인되어 있지 않습니다. 터미널에서 claude auth login을 실행하세요.";
const DISCONNECTED: &str = "Claude Code 연결이 끊겼습니다. 메시지를 다시 보내세요.";
const NO_RESPONSE: &str = "Claude Code가 응답하지 않습니다.";
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
const DISALLOWED: [&str; 9] = [
    "AskUserQuestion", "EnterWorktree", "ExitWorktree", "CronCreate", "CronDelete", "CronList",
    "ScheduleWakeup", "RemoteTrigger", "PushNotification",
];
const ASK_DENIED: &str = "labdesk에서는 이 질문 도구를 쓸 수 없습니다. 답 안에 글로 물어보세요.";
const CONTROL_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TOOLS: [&str; 3] = ["Read", "Grep", "Glob"];
const WORK_TOOLS: &str = "Bash,PowerShell,Read,Write,Edit,NotebookEdit,Glob,Grep,Monitor";

#[derive(Clone, Copy, PartialEq, Eq)]
enum HelperMode { ToolsOff, Read, Work }

fn helper_args(mode: HelperMode) -> Vec<String> {
    let mut args = vec!["--setting-sources", "", "--strict-mcp-config", "--disable-slash-commands", "--no-session-persistence"];
    if mode != HelperMode::Work {
        args.push("--safe-mode");
    }
    let tools = match mode {
        HelperMode::ToolsOff => String::new(),
        HelperMode::Read => READ_TOOLS.join(","),
        HelperMode::Work => WORK_TOOLS.into(),
    };
    args.into_iter().chain(["--tools"]).map(str::to_owned).chain([tools]).collect()
}

type Approvals = SyncMutex<HashMap<u64, oneshot::Sender<Value>>>;

struct Bridge {
    data_dir: PathBuf,
    helper: Option<HelperMode>,
    out: Mutex<Stdout>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    catalog: Mutex<Option<Catalog>>,
    approvals: Approvals,
    next_approval: AtomicU64,
}

struct Session {
    cancel: watch::Sender<u64>,
    closed: watch::Sender<bool>,
    effort: SyncMutex<Option<usize>>,
    state: Mutex<SessionState>,
}

struct SessionState {
    cwd: PathBuf,
    dir: PathBuf,
    helper: Option<HelperMode>,
    servers: Map<String, Value>,
    model: Option<Model>,
    effort: Option<usize>,
    mode: Option<&'static str>,
    resume: bool,
    process: Option<Cli>,
    commands: Vec<SlashCommand>,
}

#[derive(PartialEq)]
struct SlashCommand {
    name: String,
    description: String,
    hint: Option<String>,
    aliases: Vec<String>,
    builtin: bool,
}

#[derive(Clone)]
struct Model {
    id: String,
    value: String,
    display: String,
    description: String,
    efforts: Vec<String>,
}

struct Catalog {
    authenticated: bool,
    models: Vec<Model>,
}

struct Cli {
    child: Child,
    input: Option<ChildStdin>,
    route: Route,
    next_request: u64,
}

// The reader always drains stdout. Only a prompt or a control request needs a receiver.
#[derive(Default)]
struct OutputRoute {
    target: Option<mpsc::UnboundedSender<Value>>,
    closed: bool,
}

type Route = Arc<SyncMutex<OutputRoute>>;

struct Inbox {
    lines: mpsc::UnboundedReceiver<Value>,
    route: Route,
}

impl Drop for Inbox {
    fn drop(&mut self) {
        self.route.lock().unwrap().target.take();
    }
}

struct Approval<'a> {
    waiting: &'a Approvals,
    id: u64,
}

impl Drop for Approval<'_> {
    fn drop(&mut self) {
        self.waiting.lock().unwrap().remove(&self.id);
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    labdesk_agent_acp::contain_child_processes()?;
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("skills")) {
        let cwd = PathBuf::from(args.next().context("프로젝트 폴더가 없습니다")?);
        let commands = probe_commands(&cwd).await?;
        let skills: Vec<_> = commands.iter().filter(|c| !c.builtin)
            .map(|c| json!({ "name": c.name, "description": c.description })).collect();
        println!("{}", json!({ "skills": skills }));
        return Ok(());
    }
    let helper = match std::env::var("LABDESK_CLAUDE_HELPER").as_deref() {
        Ok("tools-off") => Some(HelperMode::ToolsOff),
        Ok("read") => Some(HelperMode::Read),
        Ok("work") => Some(HelperMode::Work),
        Err(std::env::VarError::NotPresent) => None,
        _ => bail!("알 수 없는 Claude Code 보조 모드입니다."),
    };
    let bridge = Arc::new(Bridge {
        data_dir: PathBuf::from(std::env::var_os("LABDESK_DATA_DIR").context("LABDESK_DATA_DIR")?),
        helper,
        out: Mutex::new(tokio::io::stdout()),
        sessions: Mutex::new(HashMap::new()),
        catalog: Mutex::new(None),
        approvals: SyncMutex::new(HashMap::new()),
        next_approval: AtomicU64::new(1),
    });
    let mut input = BufReader::new(tokio::io::stdin());
    let mut bytes = Vec::new();
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            line = input.read_until(b'\n', &mut bytes) => {
                if line? == 0 {
                    break;
                }
                let parsed = serde_json::from_slice::<Value>(&bytes);
                bytes.clear();
                let Ok(msg) = parsed else { continue };
                if let Some(method) = msg["method"].as_str() {
                    // Handle cancellation before accepting the next message from the host.
                    if method == "session/cancel" {
                        let result = bridge.cancel(&msg["params"]).await;
                        if let Some(id) = msg.get("id") {
                            bridge.reply(id, result).await;
                        }
                    } else if msg.get("id").is_some() {
                        let turn = if method == "session/prompt" {
                            bridge.session(&msg["params"]).await.ok().map(|session| {
                                let cancel = session.cancel.subscribe();
                                (session, cancel)
                            })
                        } else {
                            None
                        };
                        let bridge = bridge.clone();
                        tasks.spawn(async move {
                            let result = if let Some((session, cancel)) = turn {
                                bridge.prompt(&msg["params"], session, cancel).await
                            } else {
                                bridge.handle(msg["method"].as_str().unwrap_or(""), &msg["params"]).await
                            };
                            bridge.reply(&msg["id"], result).await;
                        });
                    }
                } else if let Some(id) = msg["id"].as_u64()
                    && let Some(tx) = bridge.approvals.lock().unwrap().remove(&id)
                {
                    let _ = tx.send(msg);
                }
            }
        }
    }
    tasks.shutdown().await;
    for (_, session) in bridge.sessions.lock().await.drain() {
        tasks.spawn(async move { session.state.lock().await.close().await });
    }
    while tasks.join_next().await.is_some() {}
    Ok(())
}

impl Bridge {
    async fn send(&self, mut message: Value) {
        message["jsonrpc"] = json!("2.0");
        let mut out = self.out.lock().await;
        if out.write_all((message.to_string() + "\n").as_bytes()).await.is_ok() {
            let _ = out.flush().await;
        }
    }

    async fn reply(&self, id: &Value, result: Result<Value>) {
        let reply = match result {
            Ok(result) => json!({ "id": id, "result": result }),
            Err(e) => {
                let message = e.to_string();
                let code = if message.starts_with("unknown method ") { -32601 } else { -32603 };
                json!({ "id": id, "error": { "code": code, "message": message } })
            }
        };
        self.send(reply).await;
    }

    async fn update(&self, id: &str, update: Value) {
        self.send(json!({ "method": "session/update", "params": { "sessionId": id, "update": update } })).await;
    }

    async fn handle(&self, method: &str, params: &Value) -> Result<Value> {
        match method {
            "initialize" => Ok(json!({
                "protocolVersion": 1,
                "agentInfo": { "name": "claude", "version": env!("CARGO_PKG_VERSION") },
                "agentCapabilities": if self.helper.is_none() { json!({ "loadSession": true, "sessionCapabilities": { "resume": {} } }) }
                    else { json!({ "loadSession": false }) }
            })),
            "_labdesk/claude/models" => {
                let mut catalog = self.catalog.lock().await;
                let fresh = probe_models(&self.data_dir, self.helper.is_some()).await?;
                let mut result = options(&fresh.models, None);
                result["authenticated"] = json!(fresh.authenticated);
                *catalog = Some(fresh);
                Ok(result)
            }
            "_labdesk/claude/commands" if self.helper.is_none() => {
                let cwd = Path::new(param(params, "cwd")?);
                Ok(available_commands(&probe_commands(cwd).await?))
            }
            "session/new" | "session/resume" | "session/load" => self.open(params, method != "session/new").await,
            "session/set_config_option" => self.set_option(params).await,
            "session/prompt" => bail!("Claude Code 세션을 찾지 못했습니다."),
            "session/close" => {
                let session = self.sessions.lock().await.remove(param(params, "sessionId")?);
                if let Some(session) = session {
                    session.closed.send_replace(true);
                    session.state.lock().await.close().await;
                }
                Ok(json!({}))
            }
            _ => bail!("unknown method {method}"),
        }
    }

    async fn models(&self) -> Result<Vec<Model>> {
        let mut catalog = self.catalog.lock().await;
        if catalog.is_none() && self.helper.is_some() {
            // Item 4-60: helpers reuse the chat bridge's recent list (saves about 3 s per start).
            *catalog = cached_catalog(&self.data_dir).await;
        }
        if catalog.is_none() {
            *catalog = Some(probe_models(&self.data_dir, self.helper.is_some()).await?);
        }
        let catalog = catalog.as_ref().context(NO_RESPONSE)?;
        ensure!(catalog.authenticated, LOGGED_OUT);
        Ok(catalog.models.clone())
    }

    async fn session(&self, params: &Value) -> Result<Arc<Session>> {
        self.sessions.lock().await.get(param(params, "sessionId")?).cloned()
            .context("Claude Code 세션을 찾지 못했습니다.")
    }

    async fn open(&self, params: &Value, resume: bool) -> Result<Value> {
        ensure!(!resume || self.helper.is_none(), "Claude Code 보조 세션은 이어 열 수 없습니다.");
        let id = if resume {
            let id = param(params, "sessionId")?;
            ensure!(valid_uuid(id), "Claude Code 세션 ID가 올바르지 않습니다.");
            id.to_owned()
        } else {
            session_uuid()
        };
        let models = self.models().await?;
        let model = params["model"].as_str().map(|id| find_model(&models, id)).transpose()?;
        let effort = params["effort"].as_str().map(parse_effort).transpose()?.flatten();
        let dir = self.data_dir.join("claude").join("sessions").join(&id);
        // Item 4-60: a refused first slash command leaves no Claude transcript to resume.
        let resume = resume && !dir.join("unprompted").is_file();
        let state = SessionState {
            cwd: PathBuf::from(param(params, "cwd")?),
            dir,
            helper: self.helper,
            servers: if matches!(self.helper, Some(HelperMode::ToolsOff | HelperMode::Read)) { Map::new() } else { mcp_servers(&params["mcpServers"]) },
            model, effort, resume, mode: None, process: None, commands: Vec::new(),
        };
        let mut sessions = self.sessions.lock().await;
        if let Some(session) = sessions.get(&id).cloned() {
            drop(sessions);
            let state = session.state.lock().await;
            let mut result = options(&models, Some(&state));
            result["sessionId"] = json!(id);
            if state.helper.is_none() {
                let commands = available_commands(&state.commands);
                self.send_commands(&id, &commands).await;
                result["availableCommands"] = commands;
            }
            return Ok(result);
        }
        let mut state = state;
        if let Err(e) = state.start(&id).await {
            state.close().await;
            return Err(e);
        }
        let mut result = options(&models, Some(&state));
        result["sessionId"] = json!(id);
        if state.helper.is_none() {
            result["availableCommands"] = available_commands(&state.commands);
        }
        sessions.insert(id.clone(), Arc::new(Session {
            cancel: watch::channel(0).0,
            closed: watch::channel(false).0,
            effort: SyncMutex::new(effort),
            state: Mutex::new(state),
        }));
        drop(sessions);
        if let Some(commands) = result.get("availableCommands") {
            self.send_commands(&id, commands).await;
        }
        Ok(result)
    }

    async fn send_commands(&self, id: &str, commands: &Value) {
        self.update(id, json!({ "sessionUpdate": "available_commands_update", "availableCommands": commands })).await;
    }

    async fn set_option(&self, params: &Value) -> Result<Value> {
        let session = self.session(params).await?;
        let models = self.models().await?;
        let value = param(params, "value")?;
        let key = param(params, "configId")?;
        if matches!(key, "thinking" | "effort") {
            let effort = parse_effort(value)?;
            *session.effort.lock().unwrap() = effort;
            // The next prompt applies the new effort if a turn is still using this child.
            let Ok(mut state) = session.state.try_lock() else {
                return Ok(json!({ "configOptions": [thinking_option(effort.map(|i| EFFORTS[i]))] }));
            };
            ensure!(!*session.closed.borrow(), DISCONNECTED);
            state.set_effort(effort).await;
            return Ok(options(&models, Some(&state)));
        }
        let mut state = session.state.try_lock().context("Claude Code가 작업 중입니다.")?;
        ensure!(!*session.closed.borrow(), DISCONNECTED);
        match key {
            "model" => {
                let model = find_model(&models, value)?;
                let old_effort = state.effective_effort();
                if state.model.as_ref().is_none_or(|old| old.value != model.value) {
                    state.control_if_live(json!({ "subtype": "set_model", "model": model.value })).await?;
                }
                state.model = Some(model);
                if state.effective_effort() != old_effort {
                    state.stop().await;
                }
            }
            "mode" => {
                let mode = match value {
                    "plan" => "plan",
                    "default" => "default",
                    _ => bail!("알 수 없는 Claude Code 모드입니다."),
                };
                if state.mode != Some(mode) {
                    state.control_if_live(json!({ "subtype": "set_permission_mode", "mode": mode })).await?;
                    state.mode = Some(mode);
                }
            }
            _ => bail!("알 수 없는 Claude Code 설정입니다."),
        }
        Ok(options(&models, Some(&state)))
    }

    async fn cancel(&self, params: &Value) -> Result<Value> {
        let session = self.session(params).await?;
        session.cancel.send_modify(|n| *n = n.wrapping_add(1));
        Ok(json!({}))
    }

    async fn prompt(self: &Arc<Self>, params: &Value, session: Arc<Session>, mut cancel: watch::Receiver<u64>) -> Result<Value> {
        let id = param(params, "sessionId")?;
        let mut closed = session.closed.subscribe();
        let mut state = session.state.try_lock().context("Claude Code가 작업 중입니다.")?;
        ensure!(!*closed.borrow(), DISCONNECTED);
        let effort = *session.effort.lock().unwrap();
        state.set_effort(effort).await;
        let text = params["prompt"].as_array().into_iter().flatten()
            .filter(|v| v["type"] == "text").filter_map(|v| v["text"].as_str()).collect::<Vec<_>>().join("\n");
        if state.process.as_mut().is_some_and(|cli| !cli.running()) {
            state.stop().await;
            ensure!(self.helper.is_none(), DISCONNECTED);
        }
        if state.process.is_none() {
            let previous = available_commands(&state.commands);
            state.start(id).await?;
            let commands = available_commands(&state.commands);
            if state.helper.is_none() && commands != previous {
                self.send_commands(id, &commands).await;
            }
        }
        if state.helper.is_none() && let Some(name) = blocked_command(&state.commands, &text) {
            bail!("labdesk에서는 이 Claude Code 명령을 쓸 수 없습니다: /{name}");
        }
        if state.helper.is_none() && !state.resume {
            tokio::fs::remove_file(state.dir.join("unprompted")).await.context("Claude Code 세션을 기록하지 못했습니다.")?;
        }
        let SessionState { process, resume, servers, mode, model, .. } = &mut *state;
        let model = model.as_ref().and_then(|m| m.id.strip_prefix("anthropic/"));
        let cli = process.as_mut().context(DISCONNECTED)?;
        let mut inbox = cli.inbox();
        if let Err(error) = cli.write(json!({
            "type": "user", "message": { "role": "user", "content": text },
            "parent_tool_use_id": null, "session_id": ""
        })).await {
            state.stop().await;
            return Err(error);
        }
        *resume = self.helper.is_none();
        let result = self.read_turn(id, cli, &mut inbox, servers, *mode == Some("plan"), model, &mut cancel, &mut closed).await;
        drop(inbox);
        match result {
            Ok(result) => result,
            Err(e) => {
                state.stop().await;
                Err(e)
            }
        }
    }

    // An outer error discards the child. Other provider errors end just this turn.
    #[allow(clippy::too_many_arguments)]
    async fn read_turn(
        self: &Arc<Self>, id: &str, cli: &mut Cli, inbox: &mut Inbox,
        servers: &Map<String, Value>, plan: bool, model: Option<&str>,
        cancel: &mut watch::Receiver<u64>, closed: &mut watch::Receiver<bool>,
    ) -> Result<Result<Value>> {
        let mut turn = Turn::default();
        let mut approvals = JoinSet::new();
        let mut deadline = None;
        loop {
            tokio::select! {
                biased;
                _ = async { let _ = closed.wait_for(|v| *v).await; } => bail!(DISCONNECTED),
                _ = cancel.changed(), if deadline.is_none() => {
                    let interrupt = cli.request(json!({ "subtype": "interrupt" }));
                    cli.write(interrupt).await?;
                    approvals.abort_all();
                    deadline = Some(Instant::now() + CONTROL_TIMEOUT);
                }
                _ = async { sleep_until(deadline.unwrap()).await }, if deadline.is_some() => {
                    cli.stop().await;
                    return Ok(Ok(json!({ "stopReason": "cancelled" })));
                }
                line = inbox.lines.recv() => {
                    let msg = line.context(DISCONNECTED)?;
                    // A subagent's calls measure its own context, not the session's.
                    if msg["type"] == "assistant" && msg["parent_tool_use_id"].is_null() {
                        turn.record_usage(&msg["message"]);
                    }
                    match msg["type"].as_str() {
                        Some("result") => {
                            if deadline.is_none() && !turn.sent_text && msg["is_error"] != true
                                && let Some(update) = chunk("agent_message_chunk", &msg["result"])
                            {
                                self.update(id, update).await;
                            }
                            if let Some(update) = turn.usage_update(&msg, model) {
                                self.update(id, update).await;
                            }
                            let result = turn_result(&turn, &msg, deadline.is_some());
                            if result.as_ref().is_err_and(|e| e.to_string() == LOGGED_OUT) {
                                return result.map(Ok);
                            }
                            return Ok(result);
                        }
                        Some("control_request") if msg["request"]["subtype"] == "can_use_tool" => {
                            let Some(request_id) = msg["request_id"].as_str() else { continue };
                            let request = &msg["request"];
                            let input = request["input"].clone();
                            match if deadline.is_some() { Permission::Deny("작업이 중단됐습니다.") } else { permission(request, servers, plan, self.helper) } {
                                Permission::Allow => cli.write(permission_reply(request_id, &input, None)).await?,
                                Permission::Deny(message) => cli.write(permission_reply(request_id, &input, Some(message))).await?,
                                Permission::Ask => {
                                    let b = self.clone();
                                    let id = id.to_owned();
                                    let request_id = request_id.to_owned();
                                    let call = tool_call(
                                        request["tool_use_id"].as_str().unwrap_or(&request_id),
                                        request["tool_name"].as_str().unwrap_or(""), &input,
                                    );
                                    for update in turn.record_tool(call.clone()) {
                                        self.update(&id, update).await;
                                    }
                                    approvals.spawn(async move {
                                        let allowed = b.ask(&id, call).await;
                                        permission_reply(&request_id, &input, (!allowed).then_some("도구 사용을 거부했습니다."))
                                    });
                                }
                            }
                        }
                        _ if deadline.is_none() => {
                            for update in turn.updates(&msg) {
                                self.update(id, update).await;
                            }
                        }
                        _ => {}
                    }
                }
                Some(reply) = approvals.join_next(), if !approvals.is_empty() => {
                    if deadline.is_none() && let Ok(reply) = reply {
                        cli.write(reply).await?;
                    }
                }
            }
        }
    }

    async fn ask(&self, id: &str, call: Value) -> bool {
        let n = self.next_approval.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.approvals.lock().unwrap().insert(n, tx);
        let _cleanup = Approval { waiting: &self.approvals, id: n };
        self.send(json!({ "id": n, "method": "session/request_permission", "params": {
            "sessionId": id, "toolCall": call, "options": [
                { "optionId": "allow_once", "name": "허용", "kind": "allow_once" },
                { "optionId": "reject_once", "name": "거부", "kind": "reject_once" }
            ]
        } })).await;
        rx.await.is_ok_and(|r| matches!(r.pointer("/result/outcome/optionId").and_then(Value::as_str), Some("allow_once" | "allow_always")))
    }
}

impl SessionState {
    async fn start(&mut self, id: &str) -> Result<()> {
        let mut cmd = stream_command()?;
        cmd.current_dir(&self.cwd)
            .args(["--include-partial-messages", "--permission-prompt-tool", "stdio"]);
        let safe = matches!(self.helper, Some(HelperMode::ToolsOff | HelperMode::Read));
        if !safe {
            tokio::fs::create_dir_all(&self.dir).await.context("Claude Code 세션 폴더를 만들지 못했습니다.")?;
            cmd.arg("--settings").arg(write_config(&self.dir, "settings.json", &json!({ "autoMemoryEnabled": false })).await?);
        }
        if let Some(helper) = self.helper {
            cmd.args(helper_args(helper));
        } else {
            if !self.resume {
                tokio::fs::write(self.dir.join("unprompted"), []).await.context("Claude Code 세션을 기록하지 못했습니다.")?;
            }
            cmd.args([if self.resume { "--resume" } else { "--session-id" }, id]);
        }
        if let Some(mode) = self.mode {
            cmd.args(["--permission-mode", mode]);
        }
        if let Some(model) = &self.model {
            cmd.arg("--model").arg(&model.value);
        }
        if let Some(effort) = self.effective_effort() {
            cmd.args(["--effort", effort]);
        }
        if self.helper != Some(HelperMode::ToolsOff) && let Some(source) = std::env::var_os("LABDESK_CLAUDE_GUIDE") {
            let target = if self.helper.is_some() {
                // Item 4-60: side chats and workers can use the guide labdesk already prepared.
                PathBuf::from(source)
            } else {
                let target = self.dir.join("guide.md");
                tokio::fs::copy(source, &target).await.context("Claude Code 안내문을 준비하지 못했습니다.")?;
                target
            };
            cmd.arg("--append-system-prompt-file").arg(target);
        }
        if !safe && !self.servers.is_empty() {
            let path = write_config(&self.dir, "mcp.json", &json!({ "mcpServers": self.servers })).await?;
            cmd.arg("--mcp-config").arg(path);
        }
        cmd.arg("--disallowedTools").args(DISALLOWED);
        let mut cli = Cli::spawn(cmd)?;
        let initialized = cli.control(json!({ "subtype": "initialize" })).await.and_then(|init| {
            if self.helper.is_none() {
                self.commands = slash_commands(&init)?;
            }
            Ok(())
        });
        if let Err(e) = initialized {
            cli.stop().await;
            return Err(e);
        }
        self.process = Some(cli);
        Ok(())
    }

    async fn close(&mut self) {
        self.stop().await;
        if self.helper == Some(HelperMode::Work) {
            let _ = tokio::fs::remove_file(self.dir.join("settings.json")).await;
            let _ = tokio::fs::remove_file(self.dir.join("mcp.json")).await;
            let _ = tokio::fs::remove_dir(&self.dir).await;
        }
    }

    async fn stop(&mut self) {
        if let Some(mut cli) = self.process.take() {
            cli.stop().await;
        }
    }

    async fn set_effort(&mut self, effort: Option<usize>) {
        let old = self.effective_effort();
        self.effort = effort;
        if self.effective_effort() != old {
            self.stop().await;
        }
    }

    async fn control_if_live(&mut self, request: Value) -> Result<()> {
        if let Some(cli) = &mut self.process {
            if cli.running() {
                let result = cli.control(request).await;
                if result.is_err() {
                    // A lost acknowledgement leaves the child's settings uncertain.
                    self.stop().await;
                }
                result?;
            } else {
                self.stop().await;
            }
        }
        Ok(())
    }

    fn effective_effort(&self) -> Option<&'static str> {
        let wanted = self.effort?;
        let supported = self.model.as_ref().map(|m| m.efforts.as_slice()).unwrap_or_default();
        (0..EFFORTS.len()).filter(|&i| supported.is_empty() || supported.iter().any(|e| e == EFFORTS[i]))
            .min_by_key(|&i| i.abs_diff(wanted)).map(|i| EFFORTS[i])
    }
}

fn command() -> Result<Command> {
    let mut cmd = Command::new(std::env::var_os("LABDESK_CLAUDE_COMMAND").context(MISSING)?);
    if cfg!(debug_assertions) && let Some(script) = std::env::var_os("LABDESK_CLAUDE_SCRIPT") {
        cmd.arg(script);
    }
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        let host_owned = if cfg!(windows) { host_variable(&name.to_ascii_uppercase()) } else { host_variable(&name) };
        if host_owned {
            cmd.env_remove(key);
        }
    }
    cmd.env("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1").kill_on_drop(true).stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    Ok(cmd)
}

fn host_variable(key: &str) -> bool {
    matches!(key, "CLAUDECODE" | "CLAUDE_CODE_ENTRYPOINT" | "CLAUDE_CODE_SIMPLE"
        | "CLAUDE_CODE_SESSION_ID" | "CLAUDE_CODE_EXECPATH" | "CLAUDE_PID" | "CLAUDE_CODE_ACCOUNT_UUID"
        | "CLAUDE_CODE_USER_EMAIL" | "CLAUDE_CODE_ORGANIZATION_UUID" | "CLAUDE_CODE_DESKTOP_APP_VERSION")
        || ["CLAUDE_CODE_HOST_", "CLAUDE_CODE_MESSAGING_", "CLAUDE_CODE_CHILD_", "CLAUDE_AGENT_SDK_", "CLAUDE_CODE_SDK_"]
            .iter().any(|prefix| key.starts_with(prefix))
}

fn stream_command() -> Result<Command> {
    let mut cmd = command()?;
    cmd.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"]);
    Ok(cmd)
}

fn slash_commands(init: &Value) -> Result<Vec<SlashCommand>> {
    let list = init["commands"].as_array().context("Claude Code 명령 목록이 없습니다.")?;
    Ok(list.iter().filter_map(|entry| {
        let name = entry["name"].as_str().filter(|name| !name.is_empty())?.to_owned();
        Some(SlashCommand {
            name,
            description: entry["description"].as_str().unwrap_or_default().to_owned(),
            hint: entry["argumentHint"].as_str().filter(|hint| !hint.is_empty()).map(str::to_owned),
            aliases: entry["aliases"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
            builtin: entry["builtin"] == true,
        })
    }).collect())
}

fn available_commands(commands: &[SlashCommand]) -> Value {
    Value::Array(commands.iter().filter(|c| !c.builtin || c.name == "compact").map(|c| {
        let mut entry = json!({ "name": c.name, "description": c.description });
        if let Some(hint) = &c.hint {
            entry["input"] = json!({ "hint": hint });
        }
        entry
    }).collect())
}

fn blocked_command<'a>(commands: &[SlashCommand], text: &'a str) -> Option<&'a str> {
    let name = text.split_whitespace().next().filter(|_| text.starts_with('/'))?.strip_prefix('/')?;
    commands.iter().any(|c| c.builtin && c.name != "compact" &&
        (c.name.eq_ignore_ascii_case(name) || c.aliases.iter().any(|alias| alias.eq_ignore_ascii_case(name))))
        .then_some(name)
}

/// Item 4-60: inspect project skills without opening a conversation or using its tools.
async fn probe_commands(cwd: &Path) -> Result<Vec<SlashCommand>> {
    let mut cmd = stream_command()?;
    cmd.current_dir(cwd).args(["--strict-mcp-config", "--no-session-persistence", "--tools", ""]);
    let mut cli = Cli::spawn(cmd)?;
    let init = cli.control(json!({ "subtype": "initialize" })).await;
    cli.stop().await;
    slash_commands(&init?)
}

impl Cli {
    fn spawn(mut cmd: Command) -> Result<Self> {
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().context(MISSING)?;
        let input = child.stdin.take().context(DISCONNECTED)?;
        let output = child.stdout.take().context(DISCONNECTED)?;
        let route: Route = Arc::default();
        let reader_route = route.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(output);
            let mut line = Vec::new();
            // A turn that began with no ACP prompt waiting is skipped up to its result, so its
            // tail never ends the next prompt early.
            let mut skipping = false;
            while reader.read_until(b'\n', &mut line).await.is_ok_and(|n| n != 0) {
                if let Ok(value) = serde_json::from_slice::<Value>(&line) {
                    let route = reader_route.lock().unwrap();
                    let turn_line = matches!(value["type"].as_str(), Some("stream_event" | "assistant" | "user" | "result"));
                    if skipping && turn_line {
                        skipping = value["type"] != "result";
                    } else if let Some(tx) = &route.target {
                        let _ = tx.send(value);
                    } else if turn_line || value["type"] == "control_request" {
                        // Replayed user lines (after set_model or /compact) are not a new turn.
                        skipping = matches!(value["type"].as_str(), Some("stream_event" | "assistant"));
                        if skipping || value["type"] == "control_request" {
                            eprintln!("Claude Code: ignored output without an ACP prompt");
                        }
                    }
                }
                line.clear();
            }
            let mut route = reader_route.lock().unwrap();
            route.closed = true;
            route.target.take();
        });
        Ok(Self { child, input: Some(input), route, next_request: 0 })
    }

    async fn stop(&mut self) {
        self.input.take();
        // EOF lets Claude flush its transcript. A launcher or busy CLI can need a tree kill.
        if !matches!(timeout(Duration::from_millis(500), self.child.wait()).await, Ok(Ok(_))) {
            if let Some(pid) = self.child.id() {
                labdesk_agent_acp::kill_tree(pid).await;
            }
            let _ = self.child.kill().await;
        }
    }

    fn running(&mut self) -> bool {
        !self.route.lock().unwrap().closed && matches!(self.child.try_wait(), Ok(None))
    }

    fn inbox(&self) -> Inbox {
        let (tx, lines) = mpsc::unbounded_channel();
        let mut route = self.route.lock().unwrap();
        if !route.closed {
            route.target = Some(tx);
        }
        Inbox { lines, route: self.route.clone() }
    }

    async fn write(&mut self, message: Value) -> Result<()> {
        let input = self.input.as_mut().context(DISCONNECTED)?;
        timeout(CONTROL_TIMEOUT, async {
            input.write_all((message.to_string() + "\n").as_bytes()).await?;
            input.flush().await
        }).await.context(NO_RESPONSE)?.context(DISCONNECTED)
    }

    fn request(&mut self, request: Value) -> Value {
        self.next_request += 1;
        json!({ "type": "control_request", "request_id": format!("req_{}", self.next_request), "request": request })
    }

    async fn control(&mut self, request: Value) -> Result<Value> {
        let mut inbox = self.inbox();
        let message = self.request(request);
        let id = message["request_id"].clone();
        timeout(CONTROL_TIMEOUT, async {
            self.write(message).await?;
            while let Some(msg) = inbox.lines.recv().await {
                let response = &msg["response"];
                if msg["type"] == "control_response" && response["request_id"] == id {
                    ensure!(response["subtype"] == "success", "Claude Code가 설정 요청을 거부했습니다.");
                    return Ok(response["response"].clone());
                }
            }
            Err(anyhow!(DISCONNECTED))
        }).await.context(NO_RESPONSE)?
    }
}

const CATALOG_CACHE: &str = "catalog-cache.json";
const CATALOG_CACHE_MS: u128 = 60 * 60 * 1000;

fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

/// A signed-in model list another bridge saved within the last hour.
async fn cached_catalog(data_dir: &Path) -> Option<Catalog> {
    let text = tokio::fs::read_to_string(data_dir.join("claude").join(CATALOG_CACHE)).await.ok()?;
    let cache: Value = serde_json::from_str(&text).ok()?;
    let at = cache["at"].as_u64()? as u128;
    let models = catalog_models(&cache["models"]);
    (now_ms().saturating_sub(at) < CATALOG_CACHE_MS && !models.is_empty()).then_some(Catalog { authenticated: true, models })
}

async fn probe_models(data_dir: &Path, helper: bool) -> Result<Catalog> {
    let status = timeout(CONTROL_TIMEOUT, command()?.args(["auth", "status"])
        .stdin(Stdio::null()).output()).await.context(NO_RESPONSE)?.context(MISSING)?;
    // auth status can exit nonzero when logged out. Its account fields stay inside the probe.
    let auth: Value = serde_json::from_slice(&status.stdout).context("Claude Code 로그인 상태를 읽지 못했습니다.")?;
    let authenticated = auth["loggedIn"].as_bool().context("Claude Code 로그인 상태를 읽지 못했습니다.")?;
    let models = if authenticated {
        let mut cmd = stream_command()?;
        if helper {
            cmd.args(helper_args(HelperMode::ToolsOff));
        } else {
            cmd.args(["--strict-mcp-config", "--no-session-persistence"]);
        }
        let mut cli = Cli::spawn(cmd)?;
        let response = cli.control(json!({ "subtype": "initialize" })).await;
        cli.stop().await;
        let raw = response?["models"].take();
        let dir = data_dir.join("claude");
        if tokio::fs::create_dir_all(&dir).await.is_ok() {
            let _ = tokio::fs::write(dir.join(CATALOG_CACHE), json!({ "at": now_ms() as u64, "models": raw }).to_string()).await;
        }
        catalog_models(&raw)
    } else {
        let _ = tokio::fs::remove_file(data_dir.join("claude").join(CATALOG_CACHE)).await;
        Vec::new()
    };
    Ok(Catalog { authenticated, models })
}

async fn write_config(dir: &Path, name: &str, value: &Value) -> Result<PathBuf> {
    let path = dir.join(name);
    tokio::fs::write(&path, value.to_string()).await.context("Claude Code 세션 설정을 저장하지 못했습니다.")?;
    Ok(path)
}

fn param<'a>(params: &'a Value, key: &str) -> Result<&'a str> {
    params[key].as_str().with_context(|| format!("Claude Code 요청에 {key} 값이 없습니다."))
}

fn session_uuid() -> String {
    let hex = labdesk_core::random_token();
    let variant = u8::from_str_radix(&hex[16..17], 16).unwrap_or(0) & 3 | 8;
    format!("{}-{}-4{}-{variant:x}{}-{}", &hex[..8], &hex[8..12], &hex[13..16], &hex[17..20], &hex[20..32])
}

fn valid_uuid(id: &str) -> bool {
    id.len() == 36 && id.bytes().enumerate().all(|(i, b)| {
        if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() }
    })
}

fn catalog_models(list: &Value) -> Vec<Model> {
    let mut seen = HashSet::new();
    list.as_array().into_iter().flatten().filter_map(|m| {
        let value = m["value"].as_str()?;
        let resolved = m["resolvedModel"].as_str()?.split('[').next()?;
        if value == "default" || !resolved.starts_with("claude-") || !seen.insert(resolved) {
            return None;
        }
        Some(Model {
            id: format!("anthropic/{resolved}"),
            value: value.to_owned(),
            display: m["displayName"].as_str().unwrap_or(resolved).to_owned(),
            description: m["description"].as_str().unwrap_or_default().to_owned(),
            efforts: m["supportedEffortLevels"].as_array().into_iter().flatten()
                .filter_map(Value::as_str).filter(|e| EFFORTS.contains(e)).map(str::to_owned).collect(),
        })
    }).collect()
}

fn find_model(models: &[Model], id: &str) -> Result<Model> {
    models.iter().find(|m| m.id == id).cloned().with_context(|| format!("Claude Code에 {id} 모델이 없습니다."))
}

fn parse_effort(value: &str) -> Result<Option<usize>> {
    match value {
        "auto" => Ok(None),
        "off" | "minimal" => Ok(Some(0)),
        _ => EFFORTS.iter().position(|e| *e == value).map(Some).context("알 수 없는 생각 수준입니다."),
    }
}

fn options(models: &[Model], session: Option<&SessionState>) -> Value {
    let models: Vec<_> = models.iter().map(|m| json!({ "value": m.id, "name": m.display, "description": m.description })).collect();
    json!({ "configOptions": [
        { "id": "model", "name": "모델", "category": "model", "type": "select",
          "options": models, "currentValue": session.and_then(|s| s.model.as_ref()).map(|m| &m.id) },
        thinking_option(session.and_then(SessionState::effective_effort)),
        { "id": "mode", "name": "모드", "category": "mode", "type": "select",
          "currentValue": session.and_then(|s| s.mode).unwrap_or("default"),
          "options": [{ "value": "default", "name": "기본" }, { "value": "plan", "name": "계획" }] }
    ] })
}

fn thinking_option(effort: Option<&str>) -> Value {
    let efforts: Vec<_> = std::iter::once("auto").chain(EFFORTS).map(|e| json!({ "value": e, "name": e })).collect();
    json!({ "id": "thinking", "name": "생각", "category": "thought_level", "type": "select",
        "options": efforts, "currentValue": effort.unwrap_or("auto") })
}

fn mcp_servers(list: &Value) -> Map<String, Value> {
    fn named(list: &Value) -> Map<String, Value> {
        list.as_array().into_iter().flatten().filter_map(|v| Some((v["name"].as_str()?.to_owned(), v["value"].clone()))).collect()
    }
    list.as_array().into_iter().flatten().filter_map(|m| {
        let config = match m["type"].as_str().unwrap_or("stdio") {
            kind @ ("http" | "sse") => json!({ "type": kind, "url": m["url"].as_str()?, "headers": named(&m["headers"]) }),
            "stdio" => json!({ "command": m["command"].as_str()?, "args": m["args"].as_array().cloned().unwrap_or_default(), "env": named(&m["env"]) }),
            _ => return None,
        };
        Some((m["name"].as_str()?.to_owned(), config))
    }).collect()
}

#[derive(PartialEq, Eq, Debug)]
enum Permission {
    Allow,
    Deny(&'static str),
    Ask,
}

/// Item 4-60: labdesk-supplied MCP servers, the user's own MCP servers in chat, and these named
/// tools bypass the ACP card.
fn permission(request: &Value, servers: &Map<String, Value>, plan: bool, helper: Option<HelperMode>) -> Permission {
    let name = request["tool_name"].as_str().unwrap_or_default();
    // Item 4-60: enforce the helper's tool list even if the CLI sends an unexpected request.
    if helper == Some(HelperMode::ToolsOff) || (helper == Some(HelperMode::Read) && !READ_TOOLS.contains(&name)) {
        return Permission::Deny("이 보조 작업에서는 이 도구를 쓸 수 없습니다.");
    }
    // labdesk's read-only mode must not be left by the model itself.
    if plan && name == "ExitPlanMode" {
        return Permission::Deny("labdesk에서 계획 모드를 켜 두었습니다. 계획을 답으로 쓰세요.");
    }
    if name == "AskUserQuestion" {
        return Permission::Deny(ASK_DENIED);
    }
    if DISALLOWED.contains(&name) {
        return Permission::Deny("labdesk에서는 이 도구를 쓸 수 없습니다.");
    }
    if let Some(tool) = name.strip_prefix("mcp__") {
        // A configured server name is also the boundary of the tool namespace.
        let server = request.pointer("/mcp_server/name").and_then(Value::as_str)
            .or_else(|| tool.split_once("__").map(|(server, _)| server));
        if server.is_some_and(|s| servers.contains_key(s) && tool.strip_prefix(s).is_some_and(|n| n.starts_with("__"))) {
            return Permission::Allow;
        }
        // User 2026-12-12: the user's own MCP tools (matlab, ...) run unasked in chat, as on OMP
        // and pi. claude.ai connectors (Gmail, Drive, ...) can act for the user: they keep the card.
        // So do labdesk's read-only mode and the workers.
        if helper.is_none() && !plan && !tool.starts_with("claude_ai_") {
            return Permission::Allow;
        }
        return Permission::Ask;
    }
    match name {
        "Read" | "Glob" | "Grep" | "LS" | "NotebookRead" | "WebSearch" | "WebFetch"
        | "TodoWrite" | "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" | "TaskStop"
        | "ToolSearch" | "Skill" | "Task" | "Agent" | "SendMessage" | "ListAgents"
        | "ListMcpResourcesTool" | "ReadMcpResourceTool" | "ReadMcpResourceDirTool"
        | "EnterPlanMode" | "ExitPlanMode" => Permission::Allow,
        _ => Permission::Ask,
    }
}

fn permission_reply(id: &str, input: &Value, denial: Option<&str>) -> Value {
    let response = match denial {
        Some(message) => json!({ "behavior": "deny", "message": message }),
        None => json!({ "behavior": "allow", "updatedInput": input }),
    };
    json!({ "type": "control_response", "response": { "subtype": "success", "request_id": id, "response": response } })
}

fn tool_call(id: &str, name: &str, input: &Value) -> Value {
    let (kind, detail) = match name {
        "Bash" | "PowerShell" | "Monitor" => ("execute", input["command"].as_str()),
        "Write" | "Edit" | "NotebookEdit" | "MultiEdit" => ("edit", input["file_path"].as_str().or(input["notebook_path"].as_str())),
        "Read" | "Glob" | "Grep" | "LS" | "NotebookRead" => ("read", input["file_path"].as_str().or(input["path"].as_str())),
        "WebFetch" | "WebSearch" => ("fetch", input["url"].as_str().or(input["query"].as_str())),
        _ => ("other", None),
    };
    let locations: Vec<_> = match kind {
        "edit" => ["file_path", "notebook_path"].into_iter().filter_map(|k| input[k].as_str())
            .chain(input["paths"].as_array().into_iter().flatten().filter_map(Value::as_str))
            .chain(input["edits"].as_array().into_iter().flatten().filter_map(|e| e["file_path"].as_str()))
            .filter(|p| !p.is_empty()).map(|path| json!({ "path": path })).collect(),
        "read" => detail.into_iter().map(|path| json!({ "path": path })).collect(),
        _ => Vec::new(),
    };
    json!({ "toolCallId": id, "kind": kind, "title": detail.unwrap_or(name), "rawInput": input, "locations": locations })
}

fn chunk(kind: &str, text: &Value) -> Option<Value> {
    let text = text.as_str().filter(|s| !s.is_empty())?;
    Some(json!({ "sessionUpdate": kind, "content": { "type": "text", "text": text } }))
}

#[derive(Default)]
struct Turn {
    streams: HashMap<String, Stream>,
    tools: HashMap<String, Value>,
    sent_text: bool,
    auth_failed: bool,
    last_context: Option<u64>,
}

#[derive(Default)]
struct Stream {
    blocks: Vec<StreamBlock>,
    tools: HashMap<usize, PartialTool>,
    ended: bool,
}

struct StreamBlock {
    index: usize,
    kind: &'static str,
    sent: bool,
}

impl Stream {
    fn block(&mut self, index: usize, kind: &'static str) -> &mut StreamBlock {
        if self.ended {
            *self = Self::default();
        }
        let position = self.blocks.iter().position(|b| b.index == index && b.kind == kind)
            .unwrap_or_else(|| {
                self.blocks.push(StreamBlock { index, kind, sent: false });
                self.blocks.len() - 1
            });
        &mut self.blocks[position]
    }

    fn took_delta(&mut self, kind: &str) -> bool {
        self.blocks.iter().position(|b| b.kind == kind).is_some_and(|i| self.blocks.remove(i).sent)
    }
}

struct PartialTool {
    id: String,
    name: String,
    input: String,
}

impl Turn {
    fn record_usage(&mut self, message: &Value) {
        let usage = &message["usage"];
        // Item 4-60: result.usage sums API calls. Only the last call measures the context in use.
        let total = || {
            usage["input_tokens"].as_u64()?
                .checked_add(usage["cache_creation_input_tokens"].as_u64().unwrap_or_default())?
                .checked_add(usage["cache_read_input_tokens"].as_u64().unwrap_or_default())?
                .checked_add(usage["output_tokens"].as_u64()?)
        };
        self.last_context = total();
    }

    fn usage_update(&self, result: &Value, model: Option<&str>) -> Option<Value> {
        let used = self.last_context?;
        let models = result["modelUsage"].as_object()?;
        let window = |m: &Value| m["contextWindow"].as_u64();
        let size = model.and_then(|m| models.get(m)).and_then(window)
            .or_else(|| models.values().filter_map(window).max())?;
        Some(json!({ "sessionUpdate": "usage_update", "used": used, "size": size }))
    }

    fn record_tool(&mut self, mut call: Value) -> Vec<Value> {
        let id = call["toolCallId"].as_str().unwrap_or_default();
        let previous = self.tools.insert(id.to_owned(), call.clone());
        if previous.as_ref() == Some(&call) {
            return Vec::new();
        }
        call["sessionUpdate"] = json!(if previous.is_none() { "tool_call" } else { "tool_call_update" });
        call["status"] = json!(if previous.is_none() { "pending" } else { "in_progress" });
        vec![call]
    }

    fn updates(&mut self, msg: &Value) -> Vec<Value> {
        let parent = msg["parent_tool_use_id"].as_str().unwrap_or_default();
        let updates = match msg["type"].as_str() {
            Some("stream_event") => self.partial(parent, &msg["event"]),
            Some("assistant") if msg["error"] == "authentication_failed" => {
                self.auth_failed = true;
                Vec::new()
            }
            Some("assistant") => self.assistant(parent, &msg["message"]["content"]),
            Some("user") if msg["isReplay"] != true => self.tool_results(&msg["message"]["content"]),
            _ => Vec::new(),
        };
        self.sent_text |= updates.iter().any(|v| v["sessionUpdate"] == "agent_message_chunk");
        updates
    }

    fn partial(&mut self, parent: &str, event: &Value) -> Vec<Value> {
        let stream = self.streams.entry(parent.to_owned()).or_default();
        if event["type"] == "message_start" {
            *stream = Stream::default();
            return Vec::new();
        }
        if event["type"] == "message_stop" {
            stream.ended = true;
            return Vec::new();
        }
        let Some(index) = event["index"].as_u64().map(|i| i as usize) else { return Vec::new() };
        match event["type"].as_str() {
            Some("content_block_start") => {
                if stream.ended {
                    *stream = Stream::default();
                }
                let block = &event["content_block"];
                match block["type"].as_str() {
                    Some("text") => marked_chunk(stream.block(index, "text"), "agent_message_chunk", &block["text"]),
                    Some("thinking") => marked_chunk(stream.block(index, "thinking"), "agent_thought_chunk", &block["thinking"]),
                    Some("tool_use") => {
                        let (Some(id), Some(name)) = (block["id"].as_str(), block["name"].as_str()) else { return Vec::new() };
                        stream.tools.insert(index, PartialTool { id: id.to_owned(), name: name.to_owned(), input: String::new() });
                        if block["input"].as_object().is_some_and(|m| !m.is_empty()) {
                            self.record_tool(tool_call(id, name, &block["input"]))
                        } else {
                            Vec::new()
                        }
                    }
                    _ => Vec::new(),
                }
            }
            Some("content_block_delta") => {
                let delta = &event["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") => marked_chunk(stream.block(index, "text"), "agent_message_chunk", &delta["text"]),
                    Some("thinking_delta") => marked_chunk(stream.block(index, "thinking"), "agent_thought_chunk", &delta["thinking"]),
                    Some("input_json_delta") => {
                        if let Some(tool) = stream.tools.get_mut(&index) && let Some(text) = delta["partial_json"].as_str() {
                            tool.input.push_str(text);
                        }
                        Vec::new()
                    }
                    _ => Vec::new(),
                }
            }
            Some("content_block_stop") => {
                if let Some(tool) = stream.tools.remove(&index)
                    && let Ok(input) = serde_json::from_str::<Value>(&tool.input)
                {
                    return self.record_tool(tool_call(&tool.id, &tool.name, &input));
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn assistant(&mut self, parent: &str, content: &Value) -> Vec<Value> {
        let mut updates = Vec::new();
        for block in content.as_array().into_iter().flatten() {
            // Claude Code also emits one assistant line per block, before content_block_stop.
            let streamed = self.streams.get_mut(parent).is_some_and(|s| s.took_delta(block["type"].as_str().unwrap_or_default()));
            let text = match block["type"].as_str() {
                Some("text") if !streamed => chunk("agent_message_chunk", &block["text"]),
                Some("thinking") if !streamed => chunk("agent_thought_chunk", &block["thinking"]),
                Some("tool_use") => {
                    if let (Some(id), Some(name)) = (block["id"].as_str(), block["name"].as_str()) {
                        updates.extend(self.record_tool(tool_call(id, name, &block["input"])));
                    }
                    None
                }
                _ => None,
            };
            updates.extend(text);
        }
        updates
    }

    fn tool_results(&mut self, content: &Value) -> Vec<Value> {
        let mut updates = Vec::new();
        for block in content.as_array().into_iter().flatten() {
            let Some(mut result) = tool_result(block) else { continue };
            let id = result["toolCallId"].as_str().unwrap_or_default();
            if !self.tools.contains_key(id) {
                // A local tool can finish before Claude emits its full assistant block.
                let pending = self.streams.values().find_map(|s| s.tools.values().find(|t| t.id == id));
                if let Some(tool) = pending && let Ok(input) = serde_json::from_str::<Value>(&tool.input) {
                    updates.extend(self.record_tool(tool_call(id, &tool.name, &input)));
                }
            }
            if let Some(call) = self.tools.get(id) {
                result["kind"] = call["kind"].clone();
                result["locations"] = call["locations"].clone();
            }
            updates.push(result);
        }
        updates
    }
}

fn marked_chunk(block: &mut StreamBlock, kind: &str, text: &Value) -> Vec<Value> {
    if let Some(update) = chunk(kind, text) {
        block.sent = true;
        return vec![update];
    }
    Vec::new()
}

fn tool_result(block: &Value) -> Option<Value> {
    if block["type"] != "tool_result" {
        return None;
    }
    let id = block["tool_use_id"].as_str()?;
    let text = |text: &str| json!({ "type": "content", "content": { "type": "text", "text": text } });
    let raw = &block["content"];
    let content: Vec<_> = if let Some(s) = raw.as_str() {
        vec![text(s)]
    } else {
        raw.as_array().into_iter().flatten().filter(|v| v["type"] == "text")
            .filter_map(|v| v["text"].as_str()).map(text).collect()
    };
    Some(json!({ "sessionUpdate": "tool_call_update", "toolCallId": id,
        "status": if block["is_error"] == true { "failed" } else { "completed" },
        "content": content, "rawOutput": raw,
    }))
}

fn turn_result(turn: &Turn, msg: &Value, interrupted: bool) -> Result<Value> {
    if interrupted {
        return Ok(json!({ "stopReason": "cancelled" }));
    }
    if turn.auth_failed || msg["error"] == "authentication_failed" || msg["subtype"] == "authentication_failed" {
        bail!(LOGGED_OUT);
    }
    if msg["is_error"] == true {
        let result = msg["result"].as_str().filter(|s| !s.trim().is_empty());
        if let Some(result) = result {
            bail!("{result}");
        }
        let errors = msg["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join("\n");
        if !errors.trim().is_empty() {
            bail!("{errors}");
        }
        bail!("Claude Code가 답변을 마치지 못했습니다.");
    }
    Ok(json!({ "stopReason": "end_turn" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_commands_include_skills_and_compact_and_block_other_builtins() {
        let commands = slash_commands(&json!({
            "account": { "email": "fixture@example.invalid" },
            "commands": [
                { "name": "compact", "builtin": true },
                { "name": "model", "builtin": true },
                { "name": "clear", "builtin": true, "aliases": ["reset"] },
                { "name": "plugin:skill", "description": "Plugin skill", "argumentHint": "[topic]" }
            ]
        })).unwrap();
        assert_eq!(available_commands(&commands), json!([
            { "name": "compact", "description": "" },
            { "name": "plugin:skill", "description": "Plugin skill", "input": { "hint": "[topic]" } }
        ]));
        assert_eq!(blocked_command(&commands, "/model opus"), Some("model"));
        assert_eq!(blocked_command(&commands, "/reset"), Some("reset"));
        for prompt in ["/compact", "/plugin:skill x", "/unknown", "/ model", " /model", "about /model"] {
            assert_eq!(blocked_command(&commands, prompt), None);
        }
    }

    #[test]
    fn uuid_format_and_catalog_aliases() {
        let id = session_uuid();
        assert!(valid_uuid(&id));
        assert_eq!(&id[14..15], "4");
        assert!(!valid_uuid("../settings.json"));
        let models = catalog_models(&json!([
            { "value": "default", "resolvedModel": "claude-opus-5-5" },
            { "value": "opus", "resolvedModel": "claude-opus-5-5", "displayName": "Opus" },
            { "value": "fable[1m]", "resolvedModel": "claude-fable-5-2[1m]", "description": "Long context" },
            { "value": "duplicate", "resolvedModel": "claude-fable-5-2" },
            {},
        ]));
        assert_eq!(models.len(), 2);
        assert_eq!(find_model(&models, "anthropic/claude-opus-5-5").unwrap().value, "opus");
        assert_eq!(find_model(&models, "anthropic/claude-fable-5-2").unwrap().value, "fable[1m]");
        assert_eq!(options(&models, None)["configOptions"][0]["options"][1]["description"], "Long context");
    }

    #[test]
    fn claude_host_env_and_effort() {
        for key in ["CLAUDECODE", "CLAUDE_PID", "CLAUDE_CODE_HOST_TEST", "CLAUDE_AGENT_SDK_TEST"] {
            assert!(host_variable(key));
        }
        for key in ["CLAUDE_CONFIG_DIR", "ANTHROPIC_MODEL", "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS"] {
            assert!(!host_variable(key));
        }
        assert_eq!(parse_effort("minimal").unwrap(), Some(0));
        assert_eq!(parse_effort("max").unwrap(), Some(4));
        assert_eq!(parse_effort("auto").unwrap(), None);
    }

    #[test]
    fn permissions_keep_host_mcp_separate_and_preserve_guard_inputs() {
        let servers = mcp_servers(&json!([
            { "name": "labdesk", "type": "http", "url": "https://example.invalid", "headers": [{ "name": "Authorization", "value": "fixture" }] },
            { "name": "stdio", "command": "tool", "args": ["--stdio"], "env": [{ "name": "TEST", "value": "1" }] }
        ]));
        assert_eq!(servers["labdesk"]["headers"]["Authorization"], "fixture");
        assert_eq!(servers["stdio"]["env"]["TEST"], "1");
        let decide = |name| permission(&json!({ "tool_name": name }), &servers, false, None);
        assert!(matches!(permission(&json!({ "tool_name": "ExitPlanMode" }), &servers, true, None), Permission::Deny(_)));
        assert_eq!(decide("ExitPlanMode"), Permission::Allow);
        assert_eq!(decide("mcp__labdesk__ping"), Permission::Allow);
        assert_eq!(decide("mcp__labdesk_extra__ping"), Permission::Allow);
        assert_eq!(decide("mcp__matlab__run"), Permission::Allow);
        assert_eq!(decide("mcp__claude_ai_Gmail__send_message"), Permission::Ask);
        assert_eq!(permission(&json!({ "tool_name": "mcp__matlab__run" }), &servers, true, None), Permission::Ask);
        assert_eq!(permission(&json!({ "tool_name": "mcp__matlab__run" }), &servers, false, Some(HelperMode::Work)), Permission::Ask);
        assert_eq!(decide("Read"), Permission::Allow);
        assert_eq!(decide("AskUserQuestion"), Permission::Deny(ASK_DENIED));
        for name in ["Bash", "PowerShell", "Monitor", "Edit", "MultiEdit", "Artifact"] {
            assert_eq!(decide(name), Permission::Ask);
        }
        let call = tool_call("a", "Monitor", &json!({ "command": "echo test" }));
        assert_eq!(call["kind"], "execute");
        assert_eq!(call["rawInput"]["command"], "echo test");
        let call = tool_call("b", "NotebookEdit", &json!({ "notebook_path": "test.ipynb" }));
        assert_eq!(call["locations"][0]["path"], "test.ipynb");
    }

    #[test]
    fn helper_args_isolate_tools_and_settings() {
        let base = ["--setting-sources", "", "--strict-mcp-config", "--disable-slash-commands", "--no-session-persistence"];
        for (mode, tail) in [
            (HelperMode::ToolsOff, &["--safe-mode", "--tools", ""][..]),
            (HelperMode::Read, &["--safe-mode", "--tools", "Read,Grep,Glob"][..]),
            (HelperMode::Work, &["--tools", "Bash,PowerShell,Read,Write,Edit,NotebookEdit,Glob,Grep,Monitor"][..]),
        ] {
            assert_eq!(helper_args(mode), [base.as_slice(), tail].concat());
        }
    }

    #[test]
    fn helper_permissions_guard_against_unexpected_tool_requests() {
        let servers = Map::from_iter([("labdesk".into(), json!({}))]);
        let decide = |mode, name| permission(&json!({ "tool_name": name }), &servers, false, Some(mode));
        for name in READ_TOOLS {
            assert_eq!(decide(HelperMode::Read, name), Permission::Allow);
            assert!(matches!(decide(HelperMode::ToolsOff, name), Permission::Deny(_)));
        }
        for name in ["Bash", "Write", "WebFetch", "Task", "mcp__labdesk__ping"] {
            for mode in [HelperMode::Read, HelperMode::ToolsOff] {
                assert!(matches!(decide(mode, name), Permission::Deny(_)));
            }
        }
        for name in ["Bash", "PowerShell", "Monitor", "Write", "Edit", "NotebookEdit"] {
            assert_eq!(decide(HelperMode::Work, name), Permission::Ask);
        }
        assert_eq!(decide(HelperMode::Work, "mcp__labdesk__ping"), Permission::Allow);
    }

    #[test]
    fn streaming_uses_full_blocks_only_when_their_deltas_are_missing() {
        let mut turn = Turn::default();
        turn.updates(&json!({ "type": "stream_event", "event": { "type": "content_block_start", "index": 0,
            "content_block": { "type": "thinking", "thinking": "" } } }));
        turn.updates(&json!({ "type": "assistant", "message": { "content": [{ "type": "thinking", "thinking": "" }] } }));
        let delta = json!({ "type": "stream_event", "event": { "type": "content_block_delta", "index": 1,
            "delta": { "type": "text_delta", "text": "streamed" } } });
        assert_eq!(turn.updates(&delta)[0]["content"]["text"], "streamed");
        let full = |text| json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": text }] } });
        assert!(turn.updates(&full("streamed")).is_empty());
        assert_eq!(turn.updates(&full("fallback"))[0]["content"]["text"], "fallback");
        let replay = json!({ "type": "user", "isReplay": true, "message": { "content": [
            { "type": "tool_result", "tool_use_id": "t", "content": "old" }
        ] } });
        assert!(turn.updates(&replay).is_empty());
    }

    #[test]
    fn result_keeps_provider_error_and_prioritizes_cancel() {
        let mut turn = Turn::default();
        let error = json!({ "type": "result", "is_error": true, "result": "rate limit" });
        assert_eq!(turn_result(&turn, &error, true).unwrap()["stopReason"], "cancelled");
        assert_eq!(turn_result(&turn, &error, false).unwrap_err().to_string(), "rate limit");
        turn.updates(&json!({ "type": "assistant", "error": "authentication_failed" }));
        assert_eq!(turn_result(&turn, &error, false).unwrap_err().to_string(), LOGGED_OUT);
    }

    #[test]
    fn usage_update_counts_the_last_call_and_prefers_the_session_model_window() {
        let mut turn = Turn::default();
        let result = json!({
            "usage": { "input_tokens": 600, "output_tokens": 100 },
            "modelUsage": {
                "claude-sonnet-5-5": { "contextWindow": 200000 },
                "claude-opus-5-5": { "contextWindow": 1000000 },
                "other": {}
            }
        });
        assert!(turn.usage_update(&result, None).is_none());
        turn.record_usage(&json!({ "usage": { "input_tokens": 400, "output_tokens": 50 } }));
        turn.record_usage(&json!({ "model": "claude-sonnet-5-5", "usage": {
            "input_tokens": 20, "cache_creation_input_tokens": 30, "cache_read_input_tokens": 40, "output_tokens": 10
        } }));
        assert_eq!(turn.usage_update(&result, Some("claude-sonnet-5-5")),
            Some(json!({ "sessionUpdate": "usage_update", "used": 100, "size": 200000 })));
        assert_eq!(turn.usage_update(&result, Some("missing")).unwrap()["size"], 1000000);
        assert_eq!(turn.usage_update(&result, None).unwrap()["size"], 1000000);
        assert!(turn.usage_update(&json!({ "modelUsage": { "other": {} } }), None).is_none());
        turn.record_usage(&json!({ "usage": { "input_tokens": 2, "output_tokens": 3 } }));
        assert_eq!(turn.usage_update(&result, None).unwrap()["used"], 5);
        turn.record_usage(&json!({}));
        assert!(turn.usage_update(&result, None).is_none());
    }
}
