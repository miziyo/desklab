//! Item 4-52: ACP sessions backed by threads in one Codex app-server.

use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use labdesk_agent_acp::{AgentConfig, AgentConnection, AgentEvent, RpcError};
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, Stdout};
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::task::JoinSet;

const PREFIX: &str = "openai-codex/";
const LOGGED_OUT: &str = "Codex에 로그인되어 있지 않습니다. 터미널에서 codex login을 실행하세요.";
const DISCONNECTED: &str = "Codex 연결이 끊겼습니다. 메시지를 다시 보내세요.";
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum HelperMode { ToolsOff, Read, Work }

struct Bridge {
    codex: Arc<AgentConnection>,
    exited: watch::Receiver<bool>,
    out: Mutex<Stdout>,
    sessions: Mutex<HashMap<String, Arc<Mutex<Session>>>>,
    catalog: Mutex<Option<Vec<Value>>>,
    approvals: Mutex<HashMap<u64, oneshot::Sender<Value>>>,
    next_approval: AtomicU64,
    helper: Option<HelperMode>,
}

#[derive(Default)]
struct Session {
    model: Option<String>,
    effort: Option<usize>,
    plan: bool,
    full_access: bool,
    turn: Option<Turn>,
    last_turn: Option<String>,
    skills: Vec<Value>,
}

struct Turn {
    done: oneshot::Sender<Result<Value>>,
    stopped: watch::Sender<bool>,
    id: Option<String>,
    interrupt_sent: bool,
    compact: bool,
    plan: bool,
    error: Option<String>,
    files: HashMap<String, watch::Sender<Option<Vec<Value>>>>,
    streamed: HashSet<String>,
}

impl Turn {
    fn file(&mut self, id: &str) -> &watch::Sender<Option<Vec<Value>>> {
        self.files.entry(id.to_owned()).or_insert_with(|| watch::channel(None).0)
    }

    fn interrupt_id(&mut self) -> Option<String> {
        if *self.stopped.borrow() && !self.interrupt_sent && let Some(id) = &self.id {
            self.interrupt_sent = true;
            return Some(id.clone());
        }
        None
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut command = std::env::args().skip(1);
    let skill_dir = match command.next().as_deref() {
        None => None,
        Some("skills") => Some(command.next().context("labdesk-codex skills <dir>")?),
        _ => bail!("알 수 없는 labdesk-codex 명령입니다."),
    };
    let helper = match std::env::var("LABDESK_CODEX_HELPER").as_deref() {
        Ok("tools-off") => Some(HelperMode::ToolsOff),
        Ok("read") => Some(HelperMode::Read),
        Ok("work") => Some(HelperMode::Work),
        Err(std::env::VarError::NotPresent) => None,
        _ => bail!("알 수 없는 Codex 보조 모드입니다."),
    };
    if helper.is_some() || skill_dir.is_some() {
        // Item 4-52: on Windows the app-server must die even if labdesk kills the bridge.
        labdesk_agent_acp::contain_child_processes()?;
    }
    let mut args = vec!["app-server".into()];
    if cfg!(debug_assertions) && let Ok(script) = std::env::var("LABDESK_CODEX_SCRIPT") {
        args.insert(0, script);
    }
    let config = AgentConfig {
        program: PathBuf::from(std::env::var_os("LABDESK_CODEX_COMMAND").context("LABDESK_CODEX_COMMAND")?),
        cwd: std::env::current_dir()?,
        args,
        env: Vec::new(),
    };
    let (codex, events) = AgentConnection::spawn_grouped(&config).await?;
    let (exit, mut exited) = watch::channel(false);
    let b = Arc::new(Bridge {
        codex, exited: exited.clone(), out: Mutex::new(tokio::io::stdout()),
        sessions: Mutex::new(HashMap::new()), catalog: Mutex::new(None),
        approvals: Mutex::new(HashMap::new()), next_approval: AtomicU64::new(1), helper,
    });
    tokio::spawn(pump(b.clone(), events, exit));
    if let Some(dir) = skill_dir {
        let skills = async {
            b.initialize_codex().await?;
            b.list_skills(&dir).await
        }.await;
        b.codex.kill().await;
        println!("{}", json!({ "skills": skills? }));
        return Ok(());
    }
    // A blocking stdin read must not keep the bridge alive after the app-server dies.
    let (stdin, mut lines) = mpsc::channel(32);
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(std::result::Result::ok) {
            if stdin.blocking_send(line).is_err() {
                break;
            }
        }
    });
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            _ = stopped(&mut exited) => {
                // Reply to in-flight ACP requests before the host sees the bridge exit.
                while tasks.join_next().await.is_some() {}
                break;
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            line = lines.recv() => {
                let Some(line) = line else { break };
                let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
                if let Some(method) = msg["method"].as_str().map(str::to_owned) {
                    let id = msg.get("id").cloned();
                    if id.is_none() && method != "session/cancel" {
                        continue;
                    }
                    let b = b.clone();
                    tasks.spawn(async move {
                        let result = b.handle(&method, &msg["params"]).await;
                        if let Some(id) = id {
                            let reply = match result {
                                Ok(result) => json!({ "id": id, "result": result }),
                                Err(e) => json!({ "id": id, "error": {
                                    "code": if e.to_string().starts_with("unknown method ") { -32601 } else { -32603 },
                                    "message": e.to_string()
                                } }),
                            };
                            b.send(reply).await;
                        }
                    });
                } else if let Some(id) = msg["id"].as_u64()
                    && let Some(tx) = b.approvals.lock().await.remove(&id)
                {
                    let _ = tx.send(msg);
                }
            }
        }
    }
    if !*exited.borrow() {
        b.codex.kill().await;
    }
    Ok(())
}

async fn stopped(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|v| *v).await;
}

impl Bridge {
    async fn send(&self, mut msg: Value) {
        msg["jsonrpc"] = json!("2.0");
        let mut line = msg.to_string();
        line.push('\n');
        let mut out = self.out.lock().await;
        if out.write_all(line.as_bytes()).await.is_ok() {
            let _ = out.flush().await;
        }
    }

    async fn rpc(&self, method: &str, params: Value) -> Result<Value> {
        let mut exited = self.exited.clone();
        tokio::select! {
            biased;
            _ = stopped(&mut exited) => Err(anyhow!(DISCONNECTED)),
            result = tokio::time::timeout(Duration::from_secs(30), self.codex.request(method, params)) => {
                match result {
                    Ok(Ok(value)) => Ok(value),
                    Ok(Err(e)) => {
                        let message = e.downcast_ref::<RpcError>().map(|rpc| rpc.message.as_str())
                            .filter(|message| *message != "agent process exited").unwrap_or(DISCONNECTED);
                        Err(anyhow!("{message}"))
                    }
                    Err(_) => Err(anyhow!("Codex가 응답하지 않습니다.")),
                }
            }
        }
    }

    async fn handle(&self, method: &str, params: &Value) -> Result<Value> {
        match method {
            "initialize" => {
                self.initialize_codex().await?;
                Ok(json!({
                    "protocolVersion": 1,
                    "agentInfo": { "name": "codex", "version": env!("CARGO_PKG_VERSION") },
                    "agentCapabilities": if self.helper.is_none() {
                        json!({ "loadSession": true, "sessionCapabilities": { "resume": {} } })
                    } else { json!({ "loadSession": false }) }
                }))
            }
            "_labdesk/codex/models" => {
                let mut catalog = self.catalog.lock().await;
                self.refresh_catalog(&mut catalog).await?;
                let mut state = options(catalog.as_deref().unwrap_or_default(), &Session::default());
                state["authenticated"] = json!(catalog.is_some());
                Ok(state)
            }
            "session/new" | "session/load" | "session/resume" => self.open(params, method != "session/new").await,
            "session/set_config_option" => self.set_option(params).await,
            "session/prompt" => self.prompt(params).await,
            "session/cancel" => {
                let id = param(params, "sessionId")?;
                let session = self.session(id).await?;
                let interrupt = session.lock().await.turn.as_mut().and_then(|turn| {
                    turn.stopped.send_replace(true);
                    turn.interrupt_id()
                });
                self.interrupt(id, interrupt).await;
                Ok(json!({}))
            }
            "session/close" => {
                let id = param(params, "sessionId")?;
                let removed = self.sessions.lock().await.remove(id).is_some();
                if removed {
                    self.rpc("thread/unsubscribe", json!({ "threadId": id })).await?;
                }
                Ok(json!({}))
            }
            _ => bail!("unknown method {method}"),
        }
    }

    async fn initialize_codex(&self) -> Result<()> {
        self.rpc("initialize", json!({
            "clientInfo": { "name": "labdesk", "version": env!("CARGO_PKG_VERSION") },
            "capabilities": null
        })).await?;
        self.codex.notify("initialized", Value::Null).await.map_err(|_| anyhow!(DISCONNECTED))
    }

    async fn list_skills(&self, cwd: &str) -> Result<Vec<Value>> {
        let reply = self.rpc("skills/list", json!({ "cwds": [cwd] })).await?;
        let entry = reply["data"].as_array().and_then(|data| data.first()).context("Codex 스킬 목록이 없습니다.")?;
        // One broken SKILL.md must not hide the skills that loaded.
        for error in entry["errors"].as_array().into_iter().flatten() {
            eprintln!("labdesk-codex: skill {}: {}", error["path"].as_str().unwrap_or("?"), error["message"].as_str().unwrap_or("?"));
        }
        let skills = entry["skills"].as_array().context("Codex 스킬 목록이 없습니다.")?;
        Ok(skills.iter().filter(|s| s["enabled"] != false).filter_map(|s| {
            let name = s["name"].as_str()?;
            let path = s["path"].as_str()?;
            let description = s.pointer("/interface/shortDescription").and_then(Value::as_str)
                .or_else(|| s["shortDescription"].as_str()).or_else(|| s["description"].as_str()).unwrap_or("");
            Some(json!({ "name": name, "path": path, "description": description, "source": s["scope"], "scope": s["scope"] }))
        }).collect())
    }

    async fn session(&self, id: &str) -> Result<Arc<Mutex<Session>>> {
        self.sessions.lock().await.get(id).cloned().ok_or_else(|| anyhow!("Codex 세션을 찾지 못했습니다."))
    }

    async fn refresh_catalog(&self, catalog: &mut Option<Vec<Value>>) -> Result<()> {
        let account = self.rpc("account/read", json!({ "refreshToken": false })).await?;
        if !account["account"].is_object() && !account["authMode"].as_str().is_some_and(|s| !s.is_empty()) {
            *catalog = None;
            return Ok(());
        }
        let mut models = Vec::new();
        let mut cursor = Value::Null;
        loop {
            let reply = self.rpc("model/list", json!({ "cursor": cursor, "includeHidden": false })).await?;
            let data = reply["data"].as_array().context("Codex 모델 목록을 읽지 못했습니다.")?;
            models.extend(data.iter().filter(|m| m["hidden"] != true && m["id"].as_str().is_some_and(|s| s.starts_with("gpt-"))).cloned());
            let next = reply["nextCursor"].clone();
            if !next.is_string() || next == cursor {
                break;
            }
            cursor = next;
        }
        *catalog = Some(models);
        Ok(())
    }

    async fn open(&self, params: &Value, resume: bool) -> Result<Value> {
        if resume && self.helper.is_some() {
            bail!("Codex 보조 세션은 다시 열 수 없습니다.");
        }
        let models = {
            let mut catalog = self.catalog.lock().await;
            if catalog.is_none() {
                self.refresh_catalog(&mut catalog).await?;
            }
            catalog.clone().ok_or_else(|| anyhow!(LOGGED_OUT))?
        };
        let model = params["model"].as_str().map(|m| known_model(&models, m).map(str::to_owned)).transpose()?;
        let guide = std::env::var_os("LABDESK_CODEX_GUIDE").and_then(|p| std::fs::read_to_string(p).ok());
        let plan = matches!(self.helper, Some(HelperMode::ToolsOff | HelperMode::Read));
        // Item 4-52: only a keeper's session metadata can enable full access.
        let full_access = self.helper.is_none() && params["_meta"]["labdesk"]["fullAccess"] == true;
        let servers = mcp_servers(&params["mcpServers"]);
        let config = if let Some(helper) = self.helper {
            // Status/list includes built-in servers, which do not have user-config transports.
            let user = self.rpc("config/read", json!({ "includeLayers": false })).await.unwrap_or_else(|e| {
                eprintln!("labdesk-codex: config/read failed, the user's MCP servers stay on: {e:#}");
                Value::Null
            });
            helper_thread_config(helper, &user["config"]["mcp_servers"], servers)
        } else {
            json!({ "mcp_servers": servers, "features": { "multi_agent": false } })
        };
        let mut args = json!({
            "cwd": param(params, "cwd")?, "model": model,
            "approvalPolicy": if plan { "never" } else { "untrusted" },
            "sandbox": if plan { "read-only" } else if full_access { "danger-full-access" } else { "workspace-write" },
            "developerInstructions": guide,
            "config": config,
        });
        if self.helper == Some(HelperMode::Work) || full_access {
            args["approvalsReviewer"] = json!("user");
        }
        let method = if resume {
            args["threadId"] = json!(param(params, "sessionId")?);
            args["excludeTurns"] = json!(true);
            "thread/resume"
        } else {
            args["ephemeral"] = json!(self.helper.is_some());
            "thread/start"
        };
        let reply = self.rpc(method, args).await?;
        let id = param(&reply["thread"], "id")?;
        if resume && params["sessionId"] != id {
            bail!("Codex가 다른 스레드를 열었습니다.");
        }
        let model = model.or_else(|| reply["model"].as_str().map(str::to_owned))
            .or_else(|| models.iter().find(|m| m["isDefault"] == true).and_then(|m| m["id"].as_str()).map(str::to_owned));
        let skills = if self.helper.is_none() {
            self.list_skills(param(params, "cwd")?).await.unwrap_or_else(|e| {
                eprintln!("labdesk-codex: skills/list: {e:#}");
                Vec::new()
            })
        } else {
            Vec::new()
        };
        let session = Session { model, plan, full_access, skills, ..Session::default() };
        let mut response = options(&models, &session);
        response["sessionId"] = json!(id);
        let commands: Vec<_> = session.skills.iter().filter(|s| s["name"] != "compact")
            .map(|s| json!({ "name": s["name"], "description": s["description"] })).collect();
        self.sessions.lock().await.insert(id.to_owned(), Arc::new(Mutex::new(session)));
        if self.helper.is_none() {
            self.update(id, json!({ "sessionUpdate": "available_commands_update", "availableCommands": commands })).await;
            // labdesk can route this thread only once the open response arrives.
            response["availableCommands"] = json!(commands);
        }
        Ok(response)
    }

    async fn set_option(&self, params: &Value) -> Result<Value> {
        let session = self.session(param(params, "sessionId")?).await?;
        let catalog = self.catalog.lock().await;
        let models = catalog.as_deref().ok_or_else(|| anyhow!(LOGGED_OUT))?;
        let mut s = session.lock().await;
        let value = param(params, "value")?;
        match param(params, "configId")? {
            "model" => s.model = Some(known_model(models, value)?.to_owned()),
            "thinking" | "effort" | "thought_level" => s.effort = match value {
                "auto" => None,
                "off" | "minimal" => Some(0),
                _ => Some(EFFORTS.iter().position(|v| *v == value).context("알 수 없는 생각 수준")?),
            },
            "mode" => s.plan = match value {
                "plan" => true,
                "default" if !matches!(self.helper, Some(HelperMode::ToolsOff | HelperMode::Read)) => false,
                _ => bail!("알 수 없는 모드"),
            },
            _ => bail!("알 수 없는 설정"),
        }
        Ok(options(models, &s))
    }

    async fn prompt(&self, params: &Value) -> Result<Value> {
        let id = param(params, "sessionId")?;
        let session = self.session(id).await?;
        let text = params["prompt"].as_array().into_iter().flatten()
            .filter(|p| p["type"] == "text").filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n");
        let compact = text == "/compact";
        let mut args = json!({ "threadId": id });
        let (done, wait) = oneshot::channel();
        {
            let catalog = self.catalog.lock().await;
            let models = catalog.as_deref().ok_or_else(|| anyhow!(LOGGED_OUT))?;
            let mut s = session.lock().await;
            if s.turn.is_some() {
                bail!("Codex가 이미 답변 중입니다.");
            }
            if !compact {
                let user_text = params.pointer("/_meta/labdesk/skillPrompt").and_then(Value::as_str).unwrap_or(&text);
                args["input"] = turn_input(&text, user_text, &s.skills);
                let model = s.model.as_deref();
                args["model"] = json!(model);
                args["effort"] = json!(turn_effort(models, &s));
                args["approvalPolicy"] = json!(if s.plan { "never" } else { "untrusted" });
                args["sandboxPolicy"] = json!({ "type": if s.plan { "readOnly" } else if s.full_access { "dangerFullAccess" } else { "workspaceWrite" } });
            }
            s.turn = Some(Turn {
                done, stopped: watch::channel(false).0, id: None, interrupt_sent: false,
                compact, plan: s.plan, error: None, files: HashMap::new(), streamed: HashSet::new(),
            });
        }
        let reply = self.rpc(if compact { "thread/compact/start" } else { "turn/start" }, args).await;
        let reply = match reply {
            Ok(reply) => reply,
            Err(e) => {
                session.lock().await.turn.take();
                return Err(e);
            }
        };
        if let Some(turn_id) = reply.pointer("/turn/id").and_then(Value::as_str) {
            let interrupt = session.lock().await.turn.as_mut().and_then(|turn| {
                turn.id.get_or_insert_with(|| turn_id.to_owned());
                turn.interrupt_id()
            });
            self.interrupt(id, interrupt).await;
        }
        let mut exited = self.exited.clone();
        tokio::select! {
            _ = stopped(&mut exited) => Err(anyhow!(DISCONNECTED)),
            result = wait => result.map_err(|_| anyhow!(DISCONNECTED))?,
        }
    }

    async fn interrupt(&self, thread: &str, turn: Option<String>) {
        if let Some(turn) = turn {
            let _ = self.rpc("turn/interrupt", json!({ "threadId": thread, "turnId": turn })).await;
        }
    }

    async fn update(&self, id: &str, update: Value) {
        self.send(json!({ "method": "session/update", "params": { "sessionId": id, "update": update } })).await;
    }
}

fn param<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key].as_str().filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("Codex 요청에 {key} 값이 없습니다."))
}

fn turn_input(text: &str, user_text: &str, skills: &[Value]) -> Value {
    let mut input = vec![json!({ "type": "text", "text": text })];
    let command = user_text.strip_prefix('/').and_then(|tail| tail.split_whitespace().next());
    if let Some(name) = command.filter(|name| *name != "compact")
        && let Some(skill) = skills.iter().find(|s| s["name"] == name)
    {
        input.push(json!({ "type": "skill", "name": name, "path": skill["path"] }));
    }
    json!(input)
}

fn known_model<'a>(models: &[Value], value: &'a str) -> Result<&'a str> {
    value.strip_prefix(PREFIX).filter(|id| models.iter().any(|m| m["id"] == *id))
        .ok_or_else(|| anyhow!("Codex에 {value} 모델이 없습니다."))
}

fn turn_effort<'a>(models: &'a [Value], s: &Session) -> Option<&'a str> {
    let model = models.iter().find(|m| m["id"].as_str() == s.model.as_deref());
    let default = model.and_then(|m| m["defaultReasoningEffort"].as_str());
    // Turn overrides persist in Codex. "auto" restores the model's advertised default.
    let Some(wanted) = s.effort else { return default };
    let supported = model.and_then(|m| m["supportedReasoningEfforts"].as_array()).filter(|a| !a.is_empty());
    (0..EFFORTS.len()).filter(|&i| supported.is_none_or(|a| a.iter().any(|e| e["reasoningEffort"] == EFFORTS[i])))
        .min_by_key(|&i| i.abs_diff(wanted)).map(|i| EFFORTS[i]).or(default)
}

fn options(models: &[Value], s: &Session) -> Value {
    let models_list: Vec<_> = models.iter().filter_map(|m| {
        let id = m["id"].as_str()?;
        Some(json!({ "value": format!("{PREFIX}{id}"), "name": m["displayName"].as_str().unwrap_or(id) }))
    }).collect();
    let mode = if s.plan { "plan" } else { "default" };
    let efforts: Vec<_> = std::iter::once("auto").chain(EFFORTS).map(|e| json!({ "value": e, "name": e })).collect();
    json!({ "configOptions": [
        { "id": "model", "name": "모델", "category": "model", "type": "select",
          "options": models_list, "currentValue": s.model.as_ref().map(|m| format!("{PREFIX}{m}")) },
        { "id": "thinking", "name": "생각", "category": "thought_level", "type": "select",
          "options": efforts, "currentValue": s.effort.and_then(|_| turn_effort(models, s)).unwrap_or("auto") },
        { "id": "mode", "name": "모드", "category": "mode", "type": "select", "currentValue": mode,
          "options": [{ "value": "default", "name": "기본" }, { "value": "plan", "name": "계획" }] }
    ] })
}

fn mcp_servers(list: &Value) -> Value {
    fn named_values(list: &Value) -> serde_json::Map<String, Value> {
        list.as_array().into_iter().flatten().filter_map(|v| Some((v["name"].as_str()?.to_owned(), v["value"].clone()))).collect()
    }
    let servers: serde_json::Map<String, Value> = list.as_array().into_iter().flatten().filter_map(|m| {
        let config = match m["type"].as_str().unwrap_or("stdio") {
            "http" | "sse" => json!({ "url": m["url"].as_str()?, "http_headers": named_values(&m["headers"]) }),
            "stdio" => json!({ "command": m["command"].as_str()?, "args": m["args"].as_array().cloned().unwrap_or_default(),
                               "env": named_values(&m["env"]) }),
            _ => return None,
        };
        // labdesk gives these servers to every agent; pi and OMP call their tools without asking,
        // and the bridge cannot show Codex's tool question (it used to answer "decline").
        let mut config = config;
        config["default_tools_approval_mode"] = json!("approve");
        Some((m["name"].as_str()?.to_owned(), config))
    }).collect();
    Value::Object(servers)
}

fn helper_thread_config(mode: HelperMode, user_servers: &Value, servers: Value) -> Value {
    let mut merged = serde_json::Map::new();
    for name in user_servers.as_object().into_iter().flat_map(|table| table.keys()) {
        merged.insert(name.clone(), json!({ "enabled": false }));
    }
    if let Value::Object(servers) = servers {
        for (name, mut server) in servers {
            server["enabled"] = json!(true);
            merged.insert(name, server);
        }
    }
    let mut config = json!({
        "mcp_servers": merged,
        "features": {
            "apps": false, "plugins": false, "remote_plugin": false,
            "multi_agent": false, "multi_agent_v2": false, "computer_use": false,
            "browser_use": false, "in_app_browser": false, "image_generation": false,
            "goals": false, "sleep_tool": false,
        },
        "web_search": "disabled",
    });
    if mode == HelperMode::ToolsOff {
        config["features"]["shell_tool"] = json!(false);
        config["features"]["unified_exec"] = json!(false);
    }
    config
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_skill_uses_the_raw_command_and_keeps_the_prompt_text() {
        let skills = [json!({ "name": "sample", "path": "/project/.agents/skills/sample/SKILL.md" })];
        let text = "[labdesk 기억]\n\n/sample check";
        assert_eq!(turn_input(text, "/sample check", &skills), json!([
            { "type": "text", "text": text },
            { "type": "skill", "name": "sample", "path": skills[0]["path"] },
        ]));
        for word in ["/sample-extra", "/unknown", "/compact", "text /sample"] {
            assert_eq!(turn_input(word, word, &skills), json!([{ "type": "text", "text": word }]));
        }
    }

    #[test]
    fn helper_config_disables_user_tools_and_keeps_acp_servers() {
        let user = json!({ "matlab": { "command": "matlab" }, "labdesk": { "enabled": false } });
        let acp = json!({ "labdesk": { "url": "http://127.0.0.1/mcp" } });
        for mode in [HelperMode::ToolsOff, HelperMode::Read, HelperMode::Work] {
            let config = helper_thread_config(mode, &user, acp.clone());
            assert_eq!(config["web_search"], "disabled");
            assert_eq!(config["mcp_servers"], json!({
                "matlab": { "enabled": false }, "labdesk": { "url": "http://127.0.0.1/mcp", "enabled": true },
            }));
            let features = &config["features"];
            for key in ["apps", "plugins", "remote_plugin", "multi_agent", "multi_agent_v2", "computer_use",
                "browser_use", "in_app_browser", "image_generation", "goals", "sleep_tool"] {
                assert_eq!(features[key], false, "{key}");
            }
            let shell = if mode == HelperMode::ToolsOff { json!(false) } else { Value::Null };
            assert_eq!(features["shell_tool"], shell);
            assert_eq!(features["unified_exec"], shell);
        }
    }

    #[test]
    fn labdesk_given_servers_run_tools_without_a_question() {
        let servers = mcp_servers(&json!([
            { "type": "http", "name": "labdesk", "url": "http://127.0.0.1/mcp/k", "headers": [] },
            { "name": "matlab", "command": "matlab-mcp", "args": ["--x"], "env": [{ "name": "A", "value": "1" }] },
        ]));
        assert_eq!(servers["labdesk"], json!({ "url": "http://127.0.0.1/mcp/k", "http_headers": {}, "default_tools_approval_mode": "approve" }));
        assert_eq!(servers["matlab"], json!({ "command": "matlab-mcp", "args": ["--x"], "env": { "A": "1" }, "default_tools_approval_mode": "approve" }));
    }

    #[test]
    fn failed_config_read_leaves_the_mcp_override_empty() {
        let config = helper_thread_config(HelperMode::Read, &Value::Null, json!({}));
        assert_eq!(config["mcp_servers"], json!({}));
        assert_eq!(config["features"]["apps"], false);
    }

    #[test]
    fn command_approval_marks_escalations() {
        let call = |extra: Value| {
            let mut params = json!({ "command": "Get-Date", "cwd": "work" });
            params.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            command_approval_call(&params, "item").unwrap()["rawInput"].clone()
        };
        assert_eq!(call(json!({ "reason": "", "networkApprovalContext": null })), json!({ "command": "Get-Date", "cwd": "work" }));
        let reason = "May I run Get-Date outside the sandbox?";
        assert_eq!(call(json!({ "reason": reason })), json!({ "command": "Get-Date", "cwd": "work", "outsideSandbox": true, "reason": reason }));
        assert_eq!(call(json!({ "networkApprovalContext": {} })), json!({ "command": "Get-Date", "cwd": "work", "outsideSandbox": true, "reason": null }));
    }
}

async fn pump(b: Arc<Bridge>, mut events: mpsc::UnboundedReceiver<AgentEvent>, exit: watch::Sender<bool>) {
    while let Some(ev) = events.recv().await {
        match ev {
            AgentEvent::Notification { method, params } => b.on_event(&method, &params).await,
            AgentEvent::Request { id, method, params } => {
                let b = b.clone();
                tokio::spawn(async move { b.answer(id, &method, &params).await });
            }
            AgentEvent::Stderr(line) => eprintln!("{line}"),
            AgentEvent::Exited { .. } => break,
        }
    }
    exit.send_replace(true);
}

impl Bridge {
    async fn on_event(self: &Arc<Self>, method: &str, params: &Value) {
        let Some(thread) = params["threadId"].as_str() else { return };
        let Ok(session) = self.session(thread).await else { return };
        if method == "thread/tokenUsage/updated" {
            let usage = &params["tokenUsage"];
            if let (Some(used), Some(size)) = (usage["last"]["totalTokens"].as_u64(), usage["modelContextWindow"].as_u64()) {
                self.update(thread, json!({ "sessionUpdate": "usage_update", "used": used, "size": size })).await;
            }
            return;
        }
        let mut s = session.lock().await;
        let item = &params["item"];
        let turn_id = params["turnId"].as_str().or_else(|| params["turn"]["id"].as_str());
        if turn_id.is_some() && turn_id == s.last_turn.as_deref() {
            return;
        }
        let Some(turn) = s.turn.as_mut() else { return };
        if let Some(id) = turn_id {
            if turn.id.as_deref().is_some_and(|active| active != id) {
                return;
            }
            turn.id.get_or_insert_with(|| id.to_owned());
        }
        let update = match method {
            "turn/started" => {
                if let Some(id) = turn.interrupt_id() {
                    let (b, thread) = (self.clone(), thread.to_owned());
                    tokio::spawn(async move { b.interrupt(&thread, Some(id)).await });
                }
                None
            }
            "item/agentMessage/delta" | "item/reasoning/summaryTextDelta" => {
                if let Some(id) = params["itemId"].as_str() {
                    turn.streamed.insert(id.to_owned());
                }
                let kind = if method == "item/agentMessage/delta" { "agent_message_chunk" } else { "agent_thought_chunk" };
                params["delta"].as_str().map(|delta| chunk(kind, delta))
            }
            "item/started" | "item/completed" => {
                let completed = method == "item/completed";
                if let Some(id) = item["id"].as_str() && item["type"] == "fileChange" {
                    turn.file(id).send_replace(Some(locations(item)));
                }
                if completed && item["type"] == "agentMessage" && item["id"].as_str().is_none_or(|id| !turn.streamed.contains(id)) {
                    item["text"].as_str().map(|text| chunk("agent_message_chunk", text))
                } else if completed && item["type"] == "reasoning" && item["id"].as_str().is_none_or(|id| !turn.streamed.contains(id)) {
                    let text = item["summary"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join("\n");
                    (!text.is_empty()).then(|| chunk("agent_thought_chunk", &text))
                } else {
                    tool_update(item, completed)
                }
            }
            "error" if params["willRetry"] != true => {
                turn.error = error_message(&params["error"]).map(str::to_owned);
                None
            }
            "thread/compacted" if turn.compact => {
                finish_turn(&mut s, "completed", None);
                None
            }
            "turn/completed" => {
                finish_turn(&mut s, params["turn"]["status"].as_str().unwrap_or("failed"), error_message(&params["turn"]["error"]));
                None
            }
            _ => None,
        };
        drop(s);
        if let Some(update) = update {
            self.update(thread, update).await;
        }
    }

    async fn answer(&self, id: Value, method: &str, params: &Value) {
        let result = match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                json!({ "decision": self.approval(params, method == "item/fileChange/requestApproval").await })
            }
            "item/permissions/requestApproval" => json!({ "permissions": {}, "scope": "turn" }),
            "item/tool/requestUserInput" => json!({ "answers": {} }),
            "mcpServer/elicitation/request" => {
                eprintln!("labdesk-codex: declined an MCP question from {}: {}", params["serverName"], params["message"]);
                json!({ "action": "decline" })
            }
            _ => {
                let _ = self.codex.respond_error(id, -32601, "labdesk does not implement this request").await;
                return;
            }
        };
        let _ = self.codex.respond(id, result).await;
    }

    async fn approval(&self, params: &Value, edit: bool) -> &'static str {
        let (Ok(thread), Ok(item)) = (param(params, "threadId"), param(params, "itemId")) else { return "decline" };
        let Ok(session) = self.session(thread).await else { return "decline" };
        let (mut cancelled, paths) = {
            let mut s = session.lock().await;
            let Some(turn) = s.turn.as_mut() else { return "cancel" };
            if turn.plan {
                return "decline";
            }
            if let Some(id) = params["turnId"].as_str()
                && turn.id.as_deref().is_some_and(|active| active != id)
            {
                return "cancel";
            }
            (turn.stopped.subscribe(), edit.then(|| turn.file(item).subscribe()))
        };
        if *cancelled.borrow() {
            return "cancel";
        }
        let call = if let Some(mut paths) = paths {
            // app-server may ask before sending the file-change item. Never grant an unknown path.
            let locations = tokio::select! {
                _ = stopped(&mut cancelled) => return "cancel",
                paths = tokio::time::timeout(Duration::from_secs(5), file_locations(&mut paths)) => {
                    paths.ok().flatten().filter(|paths| !paths.is_empty())
                }
            };
            let Some(locations) = locations else { return "decline" };
            json!({ "toolCallId": item, "kind": "edit", "title": "파일 수정", "locations": locations })
        } else {
            let Ok(call) = command_approval_call(params, item) else { return "decline" };
            call
        };
        let n = self.next_approval.fetch_add(1, Ordering::Relaxed);
        let (tx, reply) = oneshot::channel();
        self.approvals.lock().await.insert(n, tx);
        self.send(json!({ "id": n, "method": "session/request_permission", "params": {
            "sessionId": thread, "toolCall": call, "options": [
                { "optionId": "allow_once", "name": "허용", "kind": "allow_once" },
                { "optionId": "reject_once", "name": "거부", "kind": "reject_once" }
            ]
        } })).await;
        let mut exited = self.exited.clone();
        let response = tokio::select! {
            biased;
            _ = stopped(&mut cancelled) => None,
            _ = stopped(&mut exited) => None,
            reply = reply => reply.ok(),
        };
        self.approvals.lock().await.remove(&n);
        match response.as_ref().and_then(|reply| reply.pointer("/result/outcome/optionId")).and_then(Value::as_str) {
            Some("allow_once") => "accept",
            Some("reject_once") => "decline",
            _ => "cancel",
        }
    }
}

fn command_approval_call(params: &Value, item: &str) -> Result<Value> {
    let command = param(params, "command")?;
    let mut raw = json!({ "command": command, "cwd": params["cwd"] });
    // Item 4-52: app-server uses the same request method for escalation and ordinary approvals.
    if params["reason"].as_str().is_some_and(|r| !r.is_empty()) || !params["networkApprovalContext"].is_null() {
        raw["outsideSandbox"] = json!(true);
        raw["reason"] = params["reason"].clone();
    }
    Ok(json!({ "toolCallId": item, "kind": "execute", "title": short_command(params).unwrap_or(command),
        "rawInput": raw, "locations": [] }))
}

async fn file_locations(rx: &mut watch::Receiver<Option<Vec<Value>>>) -> Option<Vec<Value>> {
    rx.wait_for(Option::is_some).await.ok()?.clone()
}

/// Codex wraps each command in a shell call (e.g. `powershell.exe -Command '...'`). The card shows
/// the command itself; the danger check still reads the full text in rawInput.
fn short_command(v: &Value) -> Option<&str> {
    let parts: Vec<&str> = v["commandActions"].as_array()?.iter().filter_map(|a| a["command"].as_str()).collect();
    (parts.len() == 1).then(|| parts[0]).filter(|c| !c.trim().is_empty())
}

fn error_message(error: &Value) -> Option<&str> {
    error["message"].as_str().or_else(|| error.as_str())
}

fn finish_turn(s: &mut Session, status: &str, error: Option<&str>) {
    if let Some(turn) = s.turn.take() {
        s.last_turn = turn.id;
        let result = match status {
            "interrupted" => Ok(json!({ "stopReason": "cancelled" })),
            "completed" if turn.error.is_none() => Ok(json!({ "stopReason": "end_turn" })),
            _ => Err(anyhow!("{}", error.or(turn.error.as_deref()).unwrap_or("Codex 답변이 중단되었습니다."))),
        };
        let _ = turn.done.send(result);
    }
}

fn chunk(kind: &str, text: &str) -> Value {
    json!({ "sessionUpdate": kind, "content": { "type": "text", "text": text } })
}

fn locations(item: &Value) -> Vec<Value> {
    item["changes"].as_array().into_iter().flatten()
        .flat_map(|c| [c["path"].as_str(), c["kind"]["move_path"].as_str().or_else(|| c["kind"]["movePath"].as_str())])
        .flatten().filter(|p| !p.is_empty()).map(|p| json!({ "path": p })).collect()
}

fn tool_update(item: &Value, completed: bool) -> Option<Value> {
    let (kind, title, input, output, locations) = match item["type"].as_str()? {
        "commandExecution" => (
            "execute", short_command(item).or(item["command"].as_str()).unwrap_or("명령 실행").to_owned(),
            json!({ "command": item["command"], "cwd": item["cwd"] }),
            json!({ "output": item["aggregatedOutput"], "exitCode": item["exitCode"] }), Vec::new(),
        ),
        "fileChange" => ("edit", "파일 수정".into(), Value::Null, item["changes"].clone(), locations(item)),
        "mcpToolCall" => (
            "other", format!("{} · {}", item["server"].as_str().unwrap_or("MCP"), item["tool"].as_str().unwrap_or("도구")),
            item["arguments"].clone(), item["error"].as_object().map_or_else(|| item["result"].clone(), |_| item["error"].clone()), Vec::new(),
        ),
        _ => return None,
    };
    let status = if !completed { "in_progress" } else if item["status"] == "completed" { "completed" } else { "failed" };
    let mut update = json!({ "sessionUpdate": if completed { "tool_call_update" } else { "tool_call" },
        "toolCallId": item["id"].as_str()?, "title": title, "kind": kind, "status": status, "locations": locations, "rawInput": input });
    if completed {
        update["rawOutput"] = output;
    }
    Some(update)
}
