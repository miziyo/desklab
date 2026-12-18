//! Test tool: a fake ACP agent on stdio. Costs no tokens.
//! Every prompt streams a few message chunks and a usage update, then ends the turn.
//! Ignores its command-line arguments, so it can replace `omp` via `labdesk --agent`.
//!
//! Sessions are independent: cancelling one does not stop another.
//! A prompt that contains `[perm]` first asks the client for permission and echoes the outcome
//! as `perm=<outcome>`.
//!
//! Env: FAKE_ACP_CHUNKS (default 10), FAKE_ACP_CHUNK_MS (default 20), FAKE_ACP_USED_STEP
//! (context tokens added per prompt, default 500; `/compact` resets it).
//! FAKE_ACP_COMPACT_USED: context tokens remaining after `/compact` (default 1000).
//! FAKE_ACP_MODELS: comma-separated model ids offered instead of fake/a and fake/b.
//! When set, session/set_config_option rejects model ids outside this list.
//! FAKE_ACP_BLOCKED: comma-separated model ids that answer a goal-loop prompt (`[goal-fake:]`)
//! with a usage-limit error, without using a step (item 4-39 tests).
//! Fix-loop tests: `[fixloop-write:<filename>]` in a session's request makes later automatic
//! review fix turns write that file in the session cwd and emit edit tool calls. Use a single
//! filename (no directory components). Without the marker, fixes only answer with text.
//! `[verdict-fix]` keeps initial and follow-up reviews at 수정 필요; their echo includes the
//! previous_exchange block and rubric block names so websocket tests can inspect the prompt.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

type Out = Arc<Mutex<tokio::io::Stdout>>;

async fn write(out: &Out, v: Value) {
    let mut line = v.to_string().into_bytes();
    line.push(b'\n');
    let mut o = out.lock().await;
    let _ = o.write_all(&line).await;
    let _ = o.flush().await;
}

fn env_num(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

#[tokio::main]
async fn main() {
    // `omp update --check` (labdesk's update check, a minute after start): nothing new, so a
    // test server does not restart its agent or show an update notice (item 4-62 stage 2).
    if std::env::args().nth(1).as_deref() == Some("update") {
        println!("Already up to date");
        return;
    }
    let out: Out = Arc::new(Mutex::new(tokio::io::stdout()));
    // Cancel flag per session id.
    let mut cancelled: HashMap<String, Arc<AtomicBool>> = HashMap::new();
    let chunks = env_num("FAKE_ACP_CHUNKS", 10);
    let chunk_ms = env_num("FAKE_ACP_CHUNK_MS", 20);
    let used_step = env_num("FAKE_ACP_USED_STEP", 500);
    let compact_used = env_num("FAKE_ACP_COMPACT_USED", 1000);
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut session_counter = 0u64;
    // Model per session, set with `session/set_config_option`. Echoed in every answer.
    let mut models: HashMap<String, String> = HashMap::new();
    // Mode per session (e.g. "plan"). Echoed as `[plan]` before the answer.
    let mut modes: HashMap<String, String> = HashMap::new();
    let mut session_dirs: HashMap<String, std::path::PathBuf> = HashMap::new();
    let mut fixloop_paths: HashMap<String, std::path::PathBuf> = HashMap::new();
    let check_models = std::env::var("FAKE_ACP_MODELS").is_ok_and(|list| !list.trim().is_empty());
    let offered: Vec<Value> = match std::env::var("FAKE_ACP_MODELS") {
        Ok(list) if !list.trim().is_empty() => list.split(',').map(|m| json!({ "value": m.trim(), "name": m.trim() })).collect(),
        _ => vec![json!({ "value": "fake/a", "name": "Fake A" }), json!({ "value": "fake/b", "name": "Fake B" })],
    };
    let config_options = json!([{
        "id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": offered[0]["value"],
        "options": offered
    }]);
    let used = Arc::new(AtomicU64::new(1000));
    // Cost reported per prompt, in thousandths of a dollar (default 0): the running total of
    // this process, like a real agent's per-session total for a one-question helper.
    let cost_milli = env_num("FAKE_ACP_COST_MILLI", 0);
    let prompts = Arc::new(AtomicU64::new(0));
    // Our own requests to the client (permission), waiting for a response.
    let waiting: Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<Value>>>> = Arc::new(Mutex::new(HashMap::new()));
    let perm_counter = Arc::new(AtomicU64::new(0));
    // labdesk's MCP server per session (from session/new, load, resume), for `m` steps.
    let mcp_urls: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let labdesk_url = |params: &Value| {
        params.get("mcpServers").and_then(|a| a.as_array()).and_then(|a| a.iter().find(|m| m["name"] == "labdesk")).and_then(|m| m["url"].as_str()).map(str::to_owned)
    };
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("").to_owned();
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let reply = |result: Value| json!({ "jsonrpc": "2.0", "id": id, "result": result });
        if method.is_empty() {
            // A response to one of our requests.
            if let Some(key) = id.as_ref().and_then(|v| v.as_str()) {
                if let Some(tx) = waiting.lock().await.remove(key) {
                    let _ = tx.send(msg.get("result").cloned().unwrap_or(Value::Null));
                }
            }
            continue;
        }
        match method.as_str() {
            "initialize" => {
                write(&out, reply(json!({
                    "protocolVersion": 1,
                    "agentInfo": { "name": "fake-acp-agent", "version": "0.1.0" },
                    "agentCapabilities": { "loadSession": true, "sessionCapabilities": { "resume": {} } }
                })))
                .await
            }
            "session/new" => {
                session_counter += 1;
                let sid = format!("fake-session-{session_counter}");
                if let Some(cwd) = params.get("cwd").and_then(Value::as_str) {
                    session_dirs.insert(sid.clone(), cwd.into());
                }
                if let Some(u) = labdesk_url(&params) {
                    mcp_urls.lock().await.insert(sid.clone(), u);
                }
                write(&out, reply(json!({ "sessionId": sid, "configOptions": config_options }))).await;
                // The agent's own slash commands, a moment after the reply (as OMP does).
                let out = out.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                    write(&out, json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
                        "sessionId": sid,
                        "update": { "sessionUpdate": "available_commands_update", "availableCommands": [
                            { "name": "skill:pdf", "description": "PDF 파일 읽기와 만들기" },
                            { "name": "plan", "description": "계획 모드" },
                            { "name": "compact", "description": "OMP의 압축" }
                        ] }
                    }}))
                    .await;
                });
            }
            "session/load" | "session/resume" => {
                if let (Some(cwd), Some(sid)) = (params.get("cwd").and_then(Value::as_str), params.get("sessionId").and_then(Value::as_str)) {
                    session_dirs.insert(sid.to_owned(), cwd.into());
                }
                if let (Some(u), Some(sid)) = (labdesk_url(&params), params.get("sessionId").and_then(|v| v.as_str())) {
                    mcp_urls.lock().await.insert(sid.to_owned(), u);
                }
                write(&out, reply(json!({ "configOptions": config_options }))).await
            }
            "session/close" => write(&out, reply(json!({}))).await,
            "session/set_config_option" => {
                let sid = params.get("sessionId").and_then(|v| v.as_str()).unwrap_or("").to_owned();
                let value = params.get("value").and_then(|v| v.as_str()).unwrap_or("").to_owned();
                match params.get("configId").and_then(|v| v.as_str()) {
                    Some("model") => {
                        if check_models && !offered.iter().any(|m| m["value"] == value) {
                            write(&out, json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32602, "message": format!("Unknown ACP model: {value}") } })).await;
                            continue;
                        }
                        models.insert(sid, value);
                    }
                    Some("mode") => {
                        modes.insert(sid, value);
                    }
                    _ => {}
                }
                write(&out, reply(json!({}))).await
            }
            "session/cancel" => {
                let sid = params.get("sessionId").and_then(|v| v.as_str()).unwrap_or("").to_owned();
                cancelled.entry(sid).or_default().store(true, Ordering::Relaxed);
            }
            "session/prompt" => {
                let sid = params.get("sessionId").and_then(|v| v.as_str()).unwrap_or("").to_owned();
                let prompt = params.pointer("/prompt/0/text").and_then(Value::as_str).unwrap_or("");
                if !prompt.starts_with("You are an independent REVIEWER") {
                    if let Some(name) = prompt.split("[fixloop-write:").nth(1).and_then(|r| r.split(']').next()) {
                        if !name.is_empty() && !name.contains(['/', '\\', ':']) && name != "." && name != ".." {
                            if let Some(dir) = session_dirs.get(&sid) { fixloop_paths.insert(sid.clone(), dir.join(name)); }
                        }
                    }
                }
                let fixloop_path = fixloop_paths.get(&sid).cloned();
                let flag = cancelled.entry(sid).or_default().clone();
                flag.store(false, Ordering::Relaxed);
                let model = models.get(params.get("sessionId").and_then(|v| v.as_str()).unwrap_or("")).cloned().unwrap_or_else(|| "fake/a".into());
                let mode = modes.get(params.get("sessionId").and_then(|v| v.as_str()).unwrap_or("")).map(|m| format!("[{m}]")).unwrap_or_default();
                let (out, cancelled, used, prompts) = (out.clone(), flag, used.clone(), prompts.clone());
                let (waiting, perm_counter) = (waiting.clone(), perm_counter.clone());
                let mcp_url = mcp_urls.lock().await.get(params.get("sessionId").and_then(|v| v.as_str()).unwrap_or("")).cloned();
                tokio::spawn(async move {
                    let session_id = params.get("sessionId").cloned().unwrap_or(Value::Null);
                    let prompt = params.pointer("/prompt/0/text").and_then(|t| t.as_str()).unwrap_or("").to_owned();
                    let mut stop = "end_turn";
                    // Fix-loop: mutate only main-session automatic fixes, never reviewer prompts.
                    let request = prompt.split("<review>").next().unwrap_or("");
                    if !prompt.starts_with("You are an independent REVIEWER") && request.contains("에 따라 자동으로 수정을 요청합니다") {
                        if let Some(path) = fixloop_path {
                            let tid = format!("fixloop-{}", perm_counter.fetch_add(1, Ordering::Relaxed));
                            let up = |u: Value| json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": session_id, "update": u } });
                            write(&out, up(json!({ "sessionUpdate": "tool_call", "toolCallId": tid, "title": "Write fix-loop fixture", "kind": "edit", "status": "pending", "rawInput": { "path": path } }))).await;
                            let result = std::fs::write(&path, format!("{session_id} {tid}\n"));
                            write(&out, up(json!({ "sessionUpdate": "tool_call_update", "toolCallId": tid, "status": if result.is_ok() { "completed" } else { "failed" }, "rawOutput": result.err().map(|e| e.to_string()).unwrap_or_else(|| "written".into()) }))).await;
                        }
                    }
                    for (marker, path) in [("[outside]", if cfg!(windows) { r"C:\Windows\labdesk-guard-test.txt" } else { "/etc/labdesk-guard-test.txt" }), ("[inside]", "notes/data.txt")] {
                        if prompt.contains(marker) {
                            // A file write notice only; nothing is written.
                            write(&out, json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": session_id, "update": {
                                "sessionUpdate": "tool_call", "toolCallId": format!("w-{}", perm_counter.fetch_add(1, Ordering::Relaxed)),
                                "title": format!("Writing {path}"), "kind": "edit", "status": "pending",
                                "locations": [{ "path": path }], "rawInput": { "path": path, "content": "x" }
                            }}}))
                            .await;
                        }
                    }
                    if prompt.contains("[tools]") {
                        // A turn with a thought, an in-between message and two tool calls.
                        let up = |u: Value| json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": session_id, "update": u } });
                        write(&out, up(json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "thinking about the data" } }))).await;
                        write(&out, up(json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Reading the file first." } }))).await;
                        for (n, title) in [(1, "read data.csv"), (2, "python: mean")] {
                            let tid = format!("tool-{n}-{}", perm_counter.fetch_add(1, Ordering::Relaxed));
                            write(&out, up(json!({ "sessionUpdate": "tool_call", "toolCallId": tid, "title": title, "kind": "read", "status": "pending", "rawInput": { "path": "data.csv" } }))).await;
                            write(&out, up(json!({ "sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed", "content": [{ "type": "content", "content": { "type": "text", "text": format!("output of {title}") } }] }))).await;
                        }
                    }
                    if prompt.contains("[image]") {
                        // A tool that returns a picture (a 1x1 PNG), like a Python plot.
                        let up = |u: Value| json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": session_id, "update": u } });
                        let tid = format!("img-{}", perm_counter.fetch_add(1, Ordering::Relaxed));
                        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
                        write(&out, up(json!({ "sessionUpdate": "tool_call", "toolCallId": tid, "title": "python: plot", "kind": "execute", "status": "pending", "rawInput": { "code": "plot()" } }))).await;
                        write(&out, up(json!({ "sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed", "content": [{ "type": "content", "content": { "type": "image", "mimeType": "image/png", "data": png } }] }))).await;
                    }
                    // Dreaming tests: a fixed JSON answer built from marked lines, like a model would give.
                    if let Some(answer) = fake_dream_answer(&prompt, &model) {
                        if answer == "\u{0}error" {
                            write(&out, json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32603, "message": "fake judge failure" } })).await;
                            return;
                        }
                        write(&out, json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
                            "sessionId": session_id,
                            "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": answer } }
                        }}))
                        .await;
                        write(&out, json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" } })).await;
                        return;
                    }
                    let mut perm = String::new();
                    // Item 64 tests: a wiki keeper prompt with FAKE_WIKI_DIR set follows that folder's
                    // steps.txt (like [goal-fake:]) and asks for a permission first.
                    let wiki_fake = if prompt.contains("[labdesk 위키 반영]") { std::env::var("FAKE_WIKI_DIR").ok() } else { None };
                    if prompt.contains("[perm]") || wiki_fake.is_some() {
                        let key = format!("perm-{}", perm_counter.fetch_add(1, Ordering::Relaxed));
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        waiting.lock().await.insert(key.clone(), tx);
                        write(&out, json!({ "jsonrpc": "2.0", "id": key, "method": "session/request_permission", "params": {
                            "sessionId": session_id,
                            "toolCall": { "toolCallId": key, "title": "fake shell command" },
                            "options": [{ "optionId": "allow", "kind": "allow_once", "name": "Allow" }]
                        }}))
                        .await;
                        let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), rx).await;
                        let outcome = outcome.ok().and_then(|r| r.ok()).and_then(|v| v.pointer("/outcome/outcome").and_then(|o| o.as_str()).map(str::to_owned));
                        perm = format!("perm={} ", outcome.unwrap_or_else(|| "none".into()));
                    }
                    for i in 0..chunks {
                        if cancelled.load(Ordering::Relaxed) {
                            stop = "cancelled";
                            break;
                        }
                        // Checks answers for tests: [checks-fail] / [checks-small] / [checks-pass] in a
                        // checks review prompt give a JSON answer and nothing else.
                        if prompt.contains("Reply with this JSON only") && i == 0 {
                            let (r1, important) = if prompt.contains("[checks-fail]") { ("fail", true) } else if prompt.contains("[checks-small]") { ("fail", false) } else { ("pass", false) };
                            if prompt.contains("[checks-fail]") || prompt.contains("[checks-small]") || prompt.contains("[checks-pass]") {
                                let mut checks = vec![json!({ "id": "R1", "result": r1, "important": important, "evidence": [1], "why": "가짜 이유", "fix": if r1 == "fail" { "가짜 수정" } else { "" } })];
                                for id in ["R2", "R3", "R4", "R5", "R6"] {
                                    checks.push(json!({ "id": id, "result": "pass", "important": false, "evidence": [], "why": "맞음", "fix": "" }));
                                }
                                let text = json!({ "checks": checks, "summary": "가짜 요약" }).to_string();
                                write(&out, json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
                                    "sessionId": session_id,
                                    "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } }
                                }}))
                                .await;
                                break;
                            }
                        }
                        // A reviewer verdict for tests: a prompt that mentions [verdict-fix] gets one.
                        let verdict = if prompt.contains("[verdict-fix]") { "판정: 수정 필요
" } else { "" };
                        let echo = if !verdict.is_empty() && prompt.starts_with("You are an independent REVIEWER") {
                            // Keep repeated fake reviews bounded while exposing the actual context.
                            let context = prompt.split("\n\n<transcript>").next().unwrap_or("");
                            let previous = context.rsplit_once("\n\n<previous_exchange>").and_then(|(_, rest)| rest.split_once("</previous_exchange>")).map(|(text, _)| text).unwrap_or("");
                            format!("[verdict-fix] <previous_exchange>{previous}</previous_exchange> {}",
                                if prompt.contains("<earlier_review>") { "<earlier_review>" } else { "<recorded_facts>" })
                        } else { prompt.clone() };
                        let text = if i == 0 { format!("{verdict}{perm}{mode}echo[{model}]: {echo} | ") } else { format!("chunk {i} ") };
                        write(&out, json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
                            "sessionId": session_id,
                            "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } }
                        }}))
                        .await;
                        tokio::time::sleep(std::time::Duration::from_millis(chunk_ms)).await;
                    }
                    let mut rpc_error: Option<String> = None;
                    // Goal-loop tests: `[goal-fake:<dir>]` runs the next line of `<dir>/steps.txt`
                    // (a counter in `<dir>/step`). Actions, split by ` ;; `: `w <path>|<text>` writes a
                    // file, `e <json>` ends the answer with an experiment-request block, `p <json>` with an eval-proposal block.
                    // The first marker whose folder has a steps.txt: memories in front of a session's
                    // first prompt, or journal lines, may quote an earlier goal's objective (cut short).
                    let goal_ctl = prompt.split("[goal-fake:").skip(1).filter_map(|r| r.split(']').next()).find(|d| std::path::Path::new(d).join("steps.txt").is_file()).map(str::to_owned);
                    let blocked = goal_ctl.is_some() && std::env::var("FAKE_ACP_BLOCKED").ok().is_some_and(|b| b.split(',').any(|m| m.trim() == model));
                    if blocked {
                        let text = if model.starts_with("openai-codex/") {
                            "\n\nCodex error event: The usage limit has been reached (code=usage_limit_reached)".to_owned()
                        } else {
                            "\n\n429 {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"weekly usage limit reached\"}}".to_owned()
                        };
                        write(&out, json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
                            "sessionId": session_id,
                            "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } }
                        }}))
                        .await;
                    } else if let Some(ctl) = goal_ctl.or(wiki_fake) {
                        let ctl = ctl.as_str();
                        let dir = std::path::PathBuf::from(ctl);
                        let n: usize = std::fs::read_to_string(dir.join("step")).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
                        let _ = std::fs::write(dir.join("step"), (n + 1).to_string());
                        let steps = std::fs::read_to_string(dir.join("steps.txt")).unwrap_or_default();
                        let mut tail = String::new();
                        if let Some(line) = steps.lines().nth(n) {
                            for action in line.split(" ;; ") {
                                if let Some(ms) = action.strip_prefix("s ").and_then(|m| m.trim().parse::<u64>().ok()) {
                                    // `s <ms>`: wait before the next action.
                                    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                                } else if let Some(rest) = action.strip_prefix("w ") {
                                    if let Some((path, text)) = rest.split_once('|') {
                                        let _ = std::fs::write(path.trim(), text);
                                    }
                                } else if let Some(path) = action.strip_prefix("g ") {
                                    // Item 4-61: offer a pending edit to the write guard without touching the file.
                                    write(&out, json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
                                        "sessionId": session_id, "update": {
                                            "sessionUpdate": "tool_call", "toolCallId": format!("guard-{}", perm_counter.fetch_add(1, Ordering::Relaxed)),
                                            "title": "Fake edit", "kind": "edit", "status": "pending", "rawInput": { "path": path }
                                        }
                                    }})).await;
                                } else if let Some(json) = action.strip_prefix("e ") {
                                    tail.push_str(&format!("\n```experiment-request\n{json}\n```\n"));
                                } else if let Some(json) = action.strip_prefix("p ") {
                                    tail.push_str(&format!("\n```eval-proposal\n{json}\n```\n"));
                                } else if let Some((from, to)) = action.strip_prefix("v ").and_then(|r| r.split_once('|')) {
                                    // `v <from>|<to>`: move a file (a wiki event to processed/).
                                    let _ = std::fs::rename(from.trim(), to.trim());
                                } else if let Some(text) = action.strip_prefix("t ") {
                                    // `t <text>`: plain text at the end (OMP sends a provider error so).
                                    tail.push_str(&format!("\n\n{text}"));
                                } else if let Some((name, args)) = action.strip_prefix("m ").and_then(|r| r.split_once(' ')) {
                                    // `m <tool> <json>`: call a labdesk MCP tool, as OMP does; the
                                    // answer ends with `mcp <tool> ok|error: <text>`.
                                    let args: Value = serde_json::from_str(args).unwrap_or(Value::Null);
                                    let r = match &mcp_url {
                                        Some(u) => mcp_call(u, name, args).await,
                                        None => "error: no labdesk MCP server".into(),
                                    };
                                    tail.push_str(&format!("\nmcp {name} {r}\n"));
                                } else if let Some(msg) = action.strip_prefix("x ") {
                                    // `x <message>`: the prompt ends with a JSON-RPC error.
                                    rpc_error = Some(msg.to_owned());
                                } else if let Some((lang, json)) = action.strip_prefix("b ").and_then(|r| r.split_once(' ')) {
                                    // Any fenced block: `b <info string> <body>`.
                                    tail.push_str(&format!("\n```{lang}\n{json}\n```\n"));
                                }
                            }
                        }
                        let text = format!("\nstep {n} done{tail}");
                        write(&out, json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
                            "sessionId": session_id,
                            "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } }
                        }}))
                        .await;
                    }
                    // `/compact` shrinks the context; other prompts grow it.
                    let used = if prompt.trim() == "/compact" { used.store(compact_used, Ordering::Relaxed); compact_used } else { used.fetch_add(used_step, Ordering::Relaxed) + used_step };
                    write(&out, json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
                        "sessionId": session_id,
                        "update": { "sessionUpdate": "usage_update", "size": 200000, "used": used, "cost": { "amount": (prompts.fetch_add(1, Ordering::Relaxed) + 1) as f64 * cost_milli as f64 / 1000.0, "currency": "USD" } }
                    }}))
                    .await;
                    match rpc_error {
                        Some(msg) => write(&out, json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32603, "message": msg } })).await,
                        None => write(&out, json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": stop } })).await,
                    }
                });
            }
            _ => {
                if id.is_some() {
                    write(&out, json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "not implemented" } })).await;
                }
            }
        }
    }
}

/// A labdesk MCP `tools/call` over plain HTTP: "ok: <text>" or "error: <text>".
async fn mcp_call(url: &str, name: &str, args: Value) -> String {
    use tokio::io::AsyncReadExt;
    let Some(rest) = url.strip_prefix("http://") else { return format!("error: not an http url: {url}") };
    let (host, path) = match rest.split_once('/') {
        Some((h, p)) => (h.to_owned(), format!("/{p}")),
        None => (rest.to_owned(), "/".to_owned()),
    };
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } }).to_string();
    let Ok(mut st) = tokio::net::TcpStream::connect(&host).await else { return format!("error: cannot connect to {host}") };
    let req = format!("POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    if st.write_all(req.as_bytes()).await.is_err() {
        return "error: write failed".into();
    }
    let mut buf = Vec::new();
    let _ = st.read_to_end(&mut buf).await;
    let text = String::from_utf8_lossy(&buf);
    let Some((_, json_body)) = text.split_once("\r\n\r\n") else { return "error: no reply".into() };
    let v: Value = serde_json::from_str(json_body.trim()).unwrap_or(Value::Null);
    let out = v.pointer("/result/content/0/text").and_then(|t| t.as_str()).unwrap_or("").to_owned();
    if v.pointer("/result/isError") == Some(&Value::Bool(true)) || v.get("error").is_some() { format!("error: {out}{}", v.get("error").map(|e| e.to_string()).unwrap_or_default()) } else { format!("ok: {out}") }
}

/// Dreaming prompts get a JSON answer: extraction turns `[U#n] … 기억해: X` lines into user
/// memories, `위키: X` into wiki events, and `[L<n>] … 규칙: X` (a wiki file) into memories;
/// the judge adds every listed candidate (`cid=N | … | text=X`).
fn fake_dream_answer(prompt: &str, model: &str) -> Option<String> {
    // Item 4-41: a pair judgement. The next line of $FAKE_PAIRS_FILE (a counter in `<file>.pos`):
    // letters per pair ("AB" = pair 1 A, pair 2 B, "S" = same), `=word` (the side whose files
    // contain the word), a whole JSON answer, `!error`
    // (the call fails) or `!garbage` (no JSON). Default: every pair "same". `<file>.prompt<n>`
    // keeps the prompt and ends with FILES-OK when every listed file was there.
    if prompt.contains("<<LABDESK-GOAL-PAIRS>>") {
        let pairs = prompt.matches("번 쌍").count();
        let line = std::env::var("FAKE_PAIRS_FILE").ok().and_then(|path| {
            let pos_path = format!("{path}.pos");
            let n: usize = std::fs::read_to_string(&pos_path).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
            let _ = std::fs::write(&pos_path, (n + 1).to_string());
            let files: Vec<&str> = prompt.lines().filter_map(|l| l.strip_prefix("- A: ").or_else(|| l.strip_prefix("- B: "))).flat_map(|l| l.split(", ")).filter(|f| !f.is_empty()).collect();
            let ok = !files.is_empty() && files.iter().all(|f| std::path::Path::new(f).is_file());
            let _ = std::fs::write(format!("{path}.prompt{n}"), format!("{prompt}\n{}", if ok { "FILES-OK" } else { "FILES-MISSING" }));
            std::fs::read_to_string(&path).ok()?.lines().nth(n).map(str::to_owned)
        });
        let line = line.unwrap_or_default();
        let mut line = line.trim();
        // `!sleep <ms> <rest>`: wait (a judgement an app restart cuts off), then answer as <rest>.
        if let Some(rest) = line.strip_prefix("!sleep ") {
            let (ms, rest) = rest.split_once(' ').unwrap_or((rest, ""));
            std::thread::sleep(std::time::Duration::from_millis(ms.parse().unwrap_or(0)));
            line = rest.trim();
        }
        if line == "!error" {
            return Some("\u{0}error".into());
        }
        if line == "!garbage" {
            return Some("잘 모르겠습니다.".into());
        }
        if line.starts_with('{') {
            return Some(line.to_owned());
        }
        if let Some(word) = line.strip_prefix('=') {
            // `=word`: pick the side whose files contain the word (tests make it agree or not).
            let mut sides: Vec<Vec<String>> = Vec::new();
            for l in prompt.lines() {
                if let Some(f) = l.strip_prefix("- A: ").or_else(|| l.strip_prefix("- B: ")) {
                    sides.push(f.split(", ").filter(|x| !x.is_empty()).map(str::to_owned).collect());
                }
            }
            let has = |fs: &Vec<String>| fs.iter().any(|f| std::fs::read_to_string(f).unwrap_or_default().contains(word));
            let picks: Vec<Value> = sides
                .chunks(2)
                .enumerate()
                .map(|(i, ab)| {
                    let (a, b) = (has(&ab[0]), ab.get(1).is_some_and(has));
                    let better = if a && !b { "A" } else if b && !a { "B" } else { "same" };
                    json!({ "pair": i + 1, "better": better, "why": "fake" })
                })
                .collect();
            return Some(format!("결과물을 봤습니다.\n{}", json!({ "picks": picks })));
        }
        let letters: Vec<char> = line.chars().collect();
        let picks: Vec<Value> = (0..pairs)
            .map(|i| {
                let better = match letters.get(i) {
                    Some('A') => "A",
                    Some('B') => "B",
                    _ => "same",
                };
                json!({ "pair": i + 1, "better": better, "why": "fake" })
            })
            .collect();
        return Some(format!("결과물을 봤습니다.\n{}", json!({ "picks": picks })));
    }
    // Item 4-49 stage 4: weekly tidy. Pages whose summary says "중복" are one merge group (kept:
    // the first); a page whose summary says "낡은" gets an index line. Question in $FAKE_TIDYW_LOG.
    if prompt.contains("<<LABDESK-WIKI-TIDY>>") {
        if let Ok(path) = std::env::var("FAKE_TIDYW_LOG") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{prompt}\n----");
            }
        }
        let (mut dup, mut stale) = (Vec::new(), Vec::new());
        let mut cur = String::new();
        for l in prompt.lines() {
            if let Some(rest) = l.strip_prefix("- ") {
                if let Some(name) = rest.split(" · ").next().filter(|n| n.ends_with(".md")) {
                    cur = name.to_owned();
                }
            }
            if !cur.is_empty() && l.contains("중복") && !dup.contains(&cur) {
                dup.push(cur.clone());
            }
            if !cur.is_empty() && l.contains("낡은") && !stale.contains(&cur) {
                stale.push(cur.clone());
            }
        }
        let merge = if dup.len() >= 2 { json!([{ "pages": dup, "into": dup[0], "why": "fake: 같은 주제" }]) } else { json!([]) };
        let index: Vec<Value> = stale.iter().map(|p| json!({ "page": p, "why": "fake: 목차 줄이 낡음" })).collect();
        return Some(format!("정리 후보입니다.\n{}", json!({ "merge": merge, "index": index })));
    }
    // Item 4-49 stage 3: claims against their sources. A claim line ("[n] page Lx: ...") with
    // "틀린주장" in it is flagged. The question is kept in $FAKE_CHECK_LOG when set.
    if prompt.contains("<<LABDESK-WIKI-CHECK>>") {
        if let Ok(path) = std::env::var("FAKE_CHECK_LOG") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{prompt}\n----");
            }
        }
        let issues: Vec<Value> = prompt
            .lines()
            .filter_map(|l| {
                let rest = l.strip_prefix('[')?;
                let (id, text) = rest.split_once(']')?;
                let id: u64 = id.parse().ok()?;
                text.contains("틀린주장").then(|| json!({ "id": id, "kind": "condition", "detail": "fake: 조건이 빠짐", "quote": "fake quote" }))
            })
            .collect();
        return Some(format!("대조했습니다.\n{}", json!({ "issues": issues })));
    }
    // Item 4-49 stage 2: a research document. "중요결과" in the text: high, with its first line
    // as the fact (and one fact on a line that is not there); "개인정보": private; else low.
    // The question is kept in $FAKE_INGEST_LOG when set.
    if prompt.contains("<<LABDESK-WIKI-INGEST>>") {
        if let Ok(path) = std::env::var("FAKE_INGEST_LOG") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{prompt}\n----");
            }
        }
        let doc = prompt.split("<document>").nth(1).unwrap_or("");
        let value = if doc.contains("중요결과") { "high" } else if doc.contains("개인정보") { "private" } else { "low" };
        let facts = if value == "high" { json!([{ "lines": "L1", "fact": "fake fact 3.5 V", "conditions": "25 °C", "differs": "" }, { "lines": "L9999", "fact": "not there" }]) } else { json!([]) };
        return Some(format!("읽었습니다.\n{}", json!({ "value": value, "page": "pages/fake.md", "facts": facts, "why": "fake" })));
    }
    // Item 4-49: Drive tidy. Each "[n] ..." line: 애매 → unsure, 배터리/battery/cell → research
    // (into the first listed subfolder; "새폴더" asks for a new numbered one, "나쁜경로" for a bad
    // one), else not. The question is kept in $FAKE_TIDY_LOG when set.
    if prompt.contains("<<LABDESK-DRIVE-TIDY>>") {
        if let Ok(path) = std::env::var("FAKE_TIDY_LOG") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{prompt}\n----");
            }
        }
        let first_sub = prompt.split("하위 폴더:\n").nth(1).and_then(|r| r.lines().next()).and_then(|l| l.strip_prefix("- ")).unwrap_or("").to_owned();
        let items: Vec<Value> = prompt
            .lines()
            .filter_map(|l| {
                let rest = l.strip_prefix('[')?;
                let (id, text) = rest.split_once(']')?;
                let id: u64 = id.parse().ok()?;
                let low = text.to_lowercase();
                let (verdict, target) = if low.contains("애매") {
                    ("unsure", first_sub.clone())
                } else if low.contains("배터리") || low.contains("battery") || low.contains("cell") {
                    let t = if low.contains("새폴더") { "40_새_묶음".to_owned() } else if low.contains("나쁜경로") { "../밖".to_owned() } else { first_sub.clone() };
                    ("research", t)
                } else {
                    ("not", String::new())
                };
                Some(json!({ "id": id, "verdict": verdict, "target": target, "why": "fake" }))
            })
            .collect();
        return Some(format!("나눴습니다.\n{}", json!({ "items": items })));
    }
    // Item 4-43: the draft gate. The next line of $FAKE_GATE_FILE (a counter in `<file>.pos`) is
    // the whole answer; `!error` fails the call, `!garbage` has no JSON, "-" or no line: ok.
    // `<file>.prompt<n>` keeps the question.
    if prompt.contains("<<LABDESK-GOAL-GATE>>") {
        let ok = r#"{"kind":"outcome","shortcuts":[],"movable":true,"verdict":"ok","why":"fake gate ok","fix":""}"#;
        let Ok(path) = std::env::var("FAKE_GATE_FILE") else { return Some(ok.into()) };
        let pos_path = format!("{path}.pos");
        let n: usize = std::fs::read_to_string(&pos_path).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
        let _ = std::fs::write(&pos_path, (n + 1).to_string());
        let _ = std::fs::write(format!("{path}.prompt{n}"), prompt);
        let line = std::fs::read_to_string(&path).unwrap_or_default().lines().nth(n).map(|l| l.trim().to_owned()).unwrap_or_default();
        return Some(match line.as_str() {
            "!error" => "\u{0}error".into(),
            "!garbage" => "잘 모르겠습니다.".into(),
            "" | "-" => ok.into(),
            l => l.to_owned(),
        });
    }
    // Thread 2026-12-17: the physics checks' review. "sound", or $FAKE_CHECKS_VERDICT for every
    // reviewer; a model named in $FAKE_CHECKS_UNSOUND says "unsound".
    if prompt.contains("<<LABDESK-GOAL-CHECKS>>") {
        let unsound = std::env::var("FAKE_CHECKS_UNSOUND").ok().is_some_and(|m| m.split(',').any(|x| !x.trim().is_empty() && model.contains(x.trim())));
        let v = if unsound { "unsound".to_owned() } else { std::env::var("FAKE_CHECKS_VERDICT").unwrap_or_else(|_| "sound".into()) };
        return Some(format!("{{\"verdict\":\"{v}\",\"why\":\"fake checks {v} ({model})\"}}"));
    }
    // Item 4-61: data-flow review replies depend on the script sent to the reviewer.
    if prompt.starts_with("<<LABDESK-PAPER-REVIEW>>") {
        return Some(if prompt.contains("PAPER-TEST-LEAK") {
            r#"{"verdict":"leak","why":"fixture fits on the holdout"}"#
        } else if prompt.contains("PAPER-TEST-GARBAGE") {
            "unreadable review"
        } else {
            r#"{"verdict":"clean","why":"fixture uses the locked holdout"}"#
        }.into());
    }
    // Goal cause review (item 49): the next line of $FAKE_REVIEW_FILE (a counter in `<file>.pos`),
    // or a pass. The line is the whole answer; `model` is added to check the review model.
    // Item 54: proposals and the problem review come from the same queue, with their own defaults.
    let default = if prompt.contains("<<LABDESK-GOAL-PROPOSE>>") {
        Some(r#"{"proposals":[{"hypothesis":"fake proposal one","mechanism":"m1","param":"p1","why_new":"n1"},{"hypothesis":"fake proposal two","mechanism":"m2","param":"p2","why_new":"n2"},{"hypothesis":"fake proposal three","mechanism":"m3","param":"p3","why_new":"n3"}]}"#)
    } else if prompt.contains("<<LABDESK-GOAL-REDEFINE>>") {
        Some(r#"{"issues":["fake issue: the target is below the noise"],"objective":"fake new objective","eval_note":"fake eval note"}"#)
    } else if prompt.contains("<<LABDESK-GOAL-REVIEW>>") {
        Some(r#"{"verdict":"pass","why":"fake pass"}"#)
    } else {
        None
    };
    if let Some(default) = default {
        let Ok(path) = std::env::var("FAKE_REVIEW_FILE") else { return Some(default.into()) };
        let pos_path = format!("{path}.pos");
        let n: usize = std::fs::read_to_string(&pos_path).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
        let _ = std::fs::write(&pos_path, (n + 1).to_string());
        let lines = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::write(format!("{path}.prompt{n}"), prompt);
        // A line "-" (or a missing line) gives the default answer.
        return Some(lines.lines().nth(n).filter(|l| l.trim() != "-").map(str::to_owned).unwrap_or_else(|| default.into()));
    }
    if prompt.contains("<<LABDESK-DREAM-EXTRACT>>") {
        // Item 4-55: the test marker yields an event only when the result rule was sent.
        let wiki_result_rule = prompt.lines().any(|line| line.starts_with("- Put research results (") && line.ends_with("only in 2. wiki as T1 or T6 with sources."));
        let mut memories = Vec::new();
        let mut wiki = Vec::new();
        for line in prompt.lines() {
            let Some(rest) = line.strip_prefix("[U#").or_else(|| line.strip_prefix("[L")) else { continue };
            let Some((num, text)) = rest.split_once(']') else { continue };
            let Ok(n) = num.trim().parse::<i64>() else { continue };
            for (mark, kind) in [("기억해:", "memory"), ("규칙:", "memory"), ("위키:", "wiki"), ("위키 규칙 확인:", "wiki-rule")] {
                if kind == "wiki-rule" && !wiki_result_rule {
                    continue;
                }
                if let Some((_, what)) = text.split_once(mark) {
                    let what = what.trim().to_owned();
                    if kind == "memory" {
                        memories.push(json!({ "scope": "user", "kind": "preference", "text": what, "quote": what, "seq": n, "line": n }));
                    } else {
                        wiki.push(json!({ "type": "T6", "summary": what, "quote": what, "seqs": [n] }));
                    }
                }
            }
        }
        return Some(json!({ "memories": memories, "wiki": wiki }).to_string());
    }
    if prompt.contains("<<LABDESK-DREAM-JUDGE>>") {
        let mut ops = Vec::new();
        for line in prompt.lines() {
            let Some(rest) = line.trim_start().strip_prefix("- cid=") else { continue };
            let Some((num, _)) = rest.split_once(' ') else { continue };
            let Ok(cid) = num.parse::<i64>() else { continue };
            let text = rest.split_once("text=").map(|(_, t)| t.trim()).unwrap_or("");
            ops.push(json!({ "op": "add", "cid": cid, "text": text, "reason": "fake judge adds every candidate" }));
        }
        return Some(json!({ "ops": ops }).to_string());
    }
    None
}
