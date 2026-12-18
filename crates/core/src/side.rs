//! Side chat: a temporary conversation about a session. It runs in its own agent process in the
//! session's folder, may read files but not change them or run code, and is never stored.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use anyhow::{Context, Result, anyhow};
use labdesk_agent_acp::{AcpClient, AgentConnection, AgentEvent};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};

use super::{AgentKind, AppState, Session, apply_reviewer_overlay};

/// Side chats open at once (all pages together).
const MAX_SIDE_CHATS: usize = 3;
/// A side chat nobody used for this long is closed.
pub(crate) const SIDE_IDLE_MS: i64 = 30 * 60 * 1000;
/// Longest question.
const SIDE_TEXT_MAX: usize = 40_000;

pub(crate) struct SideChat {
    session: Arc<str>,
    conn: Arc<AgentConnection>,
    client: AcpClient,
    agent_sid: String,
    /// One question at a time; the receiver is used only while a question runs.
    events: Mutex<mpsc::UnboundedReceiver<AgentEvent>>,
    /// The side chat's ground rules, sent with the first question only.
    context: std::sync::Mutex<Option<String>>,
    model: std::sync::Mutex<Option<String>>,
    pub last_used: AtomicI64,
    closed: AtomicBool,
    /// The agent it runs on (item 4-48: the page lists that agent's models).
    pub agent: AgentKind,
    /// The running cost the agent last reported for this side chat (USD).
    cost_seen: std::sync::Mutex<f64>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Start a side chat for a session. Returns (side id, messages handed over (none), summarized (no)).
pub(crate) async fn open(state: &Arc<AppState>, s: &Arc<Session>, model: Option<String>) -> Result<(String, usize, bool)> {
    if state.side_chats.lock().await.len() >= MAX_SIDE_CHATS {
        return Err(anyhow!("곁가지는 한 번에 {MAX_SIDE_CHATS}개까지 열 수 있습니다. 다른 곁가지를 닫으세요."));
    }
    let row = state.store.get_session(&s.id).await?.ok_or_else(|| anyhow!("세션이 없습니다"))?;
    // 2026-11-24 (user): a side chat is a friend for a quick question. It gets only what the user
    // quotes, not the main conversation (no hand-over, no summary to wait for).
    // Item 4-46 stage 4: on the agent chosen in the settings; if pi cannot open it, the main agent.
    // Item 4-48 stage 2: an Antigravity session's side chat runs on agy too, with a Gemini model;
    // if agy cannot open it, on the helpers' agent with the default model.
    let on_agy = s.agent == AgentKind::Agy;
    let (first, m) = if s.agent == AgentKind::Claude {
        // Item 4-60: the side chat shares the Claude Code session's catalog and folder.
        (AgentKind::Claude, model.filter(|m| state.claude_runs(m)).or_else(|| row.model.clone()))
    } else if s.agent == AgentKind::Codex {
        let model = model.filter(|m| state.codex_runs(m)).or_else(|| row.model.clone())
            .or_else(|| state.codex_only().then(|| state.helper_default()).flatten());
        (AgentKind::Codex, model)
    } else if on_agy {
        let gemini = |m: &Option<String>| m.clone().filter(|m| state.is_agy_model(m));
        (AgentKind::Agy, gemini(&model).or_else(|| gemini(&row.model)).or_else(|| state.default_model_for("agy")))
    } else {
        let helper = state.helper_agent();
        let model = model.filter(|m| match helper {
            AgentKind::Codex => state.codex_runs(m),
            AgentKind::Claude => state.claude_runs(m),
            _ => true,
        });
        (helper, model.or_else(|| state.helper_model(row.model.clone())))
    };
    let _activity = state.bridge_work(first)?;
    let (conn, client, events, agent_sid, m, agent, _fallback) = match start(state, s, first, m.as_deref()).await {
        Ok((a, b, c, d)) => (a, b, c, d, m, first, None),
        // A side chat on pi does not fall back to the main agent (user 2026-12-03: OMP is not
        // used now); one on agy goes to the helpers' agent.
        Err(e) if !state.codex_only() && !state.claude_only() && first != state.agent_kind && !matches!(first, AgentKind::Pi | AgentKind::Codex | AgentKind::Claude) => {
            let (next, nm) = if on_agy { (state.helper_agent(), state.helper_model(None)) } else { (state.agent_kind, m) };
            let activity = state.bridge_work(next)?;
            tracing::warn!("side chat: {first:?} did not open, using {next:?}: {e:#}");
            let (a, b, c, d) = start(state, s, next, nm.as_deref()).await?;
            (a, b, c, d, nm, next, activity)
        }
        Err(e) => return Err(e),
    };
    let title = row.title.unwrap_or_else(|| "제목 없음".into());
    let context = format!(
        "[labdesk 곁가지] 사용자가 본 세션 \"{title}\"에 대해 곁가지로 가볍게 묻습니다. 이 대화는 임시이며 본 세션에 들어가지 않습니다.\n\
         당신은 본 세션의 에이전트가 아닙니다. 본 세션의 대화는 받지 않았습니다. 사용자가 인용한 글과 질문만 보고 답하세요. 인용이 없어 무엇을 묻는지 모르면 짧게 되묻거나, 본 대화에서 그 부분을 골라 인용해 달라고 하세요.\n\
         파일을 바꾸거나 코드를 실행하지 마세요. 프로젝트 폴더({})의 파일은 읽을 수 있습니다.\n\
         `> `로 시작하는 줄은 사용자가 본 대화에서 인용한 원문입니다.\n\n---\n",
        s.cwd.display()
    );
    let id = format!("side-{}", super::random_token().chars().take(12).collect::<String>());
    let chat = Arc::new(SideChat {
        session: s.id.clone(),
        conn,
        client,
        agent_sid,
        events: Mutex::new(events),
        context: std::sync::Mutex::new(Some(context)),
        model: std::sync::Mutex::new(m),
        last_used: AtomicI64::new(now_ms()),
        closed: AtomicBool::new(false),
        agent,
        cost_seen: std::sync::Mutex::new(0.0),
    });
    state.side_chats.lock().await.insert(id.clone(), chat);
    Ok((id, 0, false))
}

/// Start a side chat's agent process on `agent`, read-only, with the model set.
async fn start(
    state: &Arc<AppState>,
    s: &Arc<Session>,
    agent: AgentKind,
    model: Option<&str>,
) -> Result<(Arc<AgentConnection>, AcpClient, mpsc::UnboundedReceiver<AgentEvent>, String)> {
    let mut config = state.helper_config(agent, &s.cwd, "read")?;
    if agent == AgentKind::Codex {
        config.env.push(super::guide::bridge_env(state, "LABDESK_CODEX_GUIDE"));
    } else if agent == AgentKind::Claude {
        config.env.push(super::guide::bridge_env(state, "LABDESK_CLAUDE_GUIDE"));
    }
    config.cwd = s.cwd.clone();
    if agent.has_config_overlay() {
        // Same rules as the reviewer: no tool that changes files or runs code.
        apply_reviewer_overlay(state, &mut config)?;
        // Item 52: the agent guide (steps that need file tools are skipped here).
        config.args.extend(super::guide::omp_args(state));
    }
    let (conn, events) = AgentConnection::spawn(&config).await?;
    state.helpers.lock().unwrap().push(conn.clone());
    let client = AcpClient { conn: conn.clone() };
    let started = async {
        client.initialize().await.context("ACP initialize")?;
        let created = if agent.takes_guide_meta() {
            // agy: labdesk's guide with its own system prompt, as in the main session.
            client.conn.request("session/new", json!({ "cwd": s.cwd, "mcpServers": [], "_meta": super::guide_meta(state) })).await
        } else if matches!(agent, AgentKind::Codex | AgentKind::Claude) {
            client.conn.request("session/new", json!({ "cwd": s.cwd, "model": model, "mcpServers": [] })).await
        } else {
            client.new_session(&s.cwd, json!([])).await
        }
        .context("ACP session/new")?;
        let agent_sid = created.get("sessionId").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("session/new returned no sessionId"))?.to_owned();
        if agent == AgentKind::Claude {
            return Ok(agent_sid);
        }
        // Read-only: OMP and pi in plan mode. agy's plan mode only plans before editing; its
        // default mode asks before every file change (except in the temp folder) and every
        // command, and a side chat refuses all of those.
        let mode = if agent == AgentKind::Agy { "default" } else { "plan" };
        client
            .set_config_option(&agent_sid, "mode", mode)
            .await
            .map_err(|e| anyhow!("곁가지를 읽기 전용({mode} 모드)으로 만들지 못해 멈췄습니다: {e}"))?;
        if agent != AgentKind::Codex && let Some(m) = model {
            if let Err(e) = client.set_config_option(&agent_sid, "model", m).await {
                // pi or agy would answer with its own default model: open elsewhere instead.
                if agent.refuses_unknown_models() {
                    return Err(anyhow!("{agent:?} cannot use model {m}: {e}"));
                }
                tracing::warn!("side chat: could not set model {m}: {e}");
            }
        }
        anyhow::Ok(agent_sid)
    }
    .await;
    match started {
        Ok(agent_sid) => Ok((conn, client, events, agent_sid)),
        Err(e) => {
            conn.kill().await;
            state.helpers.lock().unwrap().retain(|c| !Arc::ptr_eq(c, &conn));
            Err(e)
        }
    }
}

/// Ask one question. `on_chunk` gets the answer text as it arrives.
pub(crate) async fn ask(state: &Arc<AppState>, side: &str, text: &str, model: Option<String>, on_chunk: impl Fn(&str)) -> Result<String> {
    if text.trim().is_empty() || text.chars().count() > SIDE_TEXT_MAX {
        return Err(anyhow!("질문은 1~{SIDE_TEXT_MAX}자여야 합니다"));
    }
    let chat = state.side_chats.lock().await.get(side).cloned().ok_or_else(|| anyhow!("곁가지가 이미 닫혔습니다"))?;
    let _activity = state.bridge_work(chat.agent)?;
    if chat.closed.load(Ordering::SeqCst) {
        return Err(anyhow!("곁가지가 이미 닫혔습니다"));
    }
    let mut events = chat.events.try_lock().map_err(|_| anyhow!("앞 질문에 아직 답하는 중입니다"))?;
    chat.last_used.store(now_ms(), Ordering::SeqCst);
    if let Some(m) = model.filter(|m| !m.is_empty() && m.len() <= 200) {
        let changed = chat.model.lock().unwrap().as_deref() != Some(m.as_str());
        if changed {
            if chat.agent == AgentKind::Claude && !state.claude_runs(&m) {
                return Err(anyhow!("Claude Code에서 이 모델을 쓸 수 없습니다: {m}"));
            }
            chat.client.set_config_option(&chat.agent_sid, "model", &m).await.map_err(|e| anyhow!("모델을 바꾸지 못했습니다: {e}"))?;
            *chat.model.lock().unwrap() = Some(m);
        }
    }
    let prompt = match chat.context.lock().unwrap().take() {
        Some(ctx) => format!("{ctx}{text}"),
        None => text.to_owned(),
    };
    let mut answer = String::new();
    let mut cost = None;
    let fut = chat.client.prompt_text(&chat.agent_sid, &prompt);
    tokio::pin!(fut);
    let outcome = loop {
        tokio::select! {
            r = &mut fut => break r.context("곁가지 답").map(|_| ()),
            ev = events.recv() => match ev {
                Some(ev) => handle_event(&chat.client, &chat.agent_sid, ev, &mut answer, &mut cost, &on_chunk).await,
                None => break Err(anyhow!("곁가지 에이전트가 종료되었습니다")),
            },
        }
    };
    while let Ok(ev) = events.try_recv() {
        handle_event(&chat.client, &chat.agent_sid, ev, &mut answer, &mut cost, &on_chunk).await;
    }
    chat.last_used.store(now_ms(), Ordering::SeqCst);
    if let Some(total) = cost {
        let added = {
            let mut seen = chat.cost_seen.lock().unwrap();
            let added = total - *seen;
            *seen = total.max(*seen);
            added
        };
        if added > 0.0 {
            let model = chat.model.lock().unwrap().clone();
            if let Err(e) = state.store.add_helper_usage("side", Some(&chat.session), model.as_deref(), added).await {
                tracing::warn!("side chat usage not saved: {e:#}");
            }
        }
    }
    outcome.map(|_| answer)
}

/// A change the agent makes without asking: a file change in the temp folder.
fn unasked_change(update: &Value) -> bool {
    let temp = super::normalize_path(&std::env::temp_dir(), "");
    super::write_targets(update).iter().any(|p| super::inside(&super::normalize_path(&std::env::temp_dir(), p), &temp))
}

async fn handle_event(client: &AcpClient, agent_sid: &str, ev: AgentEvent, text: &mut String, cost: &mut Option<f64>, on_chunk: &impl Fn(&str)) {
    match ev {
        AgentEvent::Notification { method, params } if method == "session/update" => {
            match params.pointer("/update/sessionUpdate").and_then(|v| v.as_str()) {
                Some("agent_message_chunk") => {
                    if let Some(t) = params.pointer("/update/content/text").and_then(|v| v.as_str()) {
                        text.push_str(t);
                        on_chunk(t);
                    }
                }
                Some("usage_update") => {
                    if let Some(c) = params.pointer("/update/cost/amount").and_then(|v| v.as_f64()) {
                        *cost = Some(c);
                    }
                }
                // Item 4-48: agy changes files in the temp folder without asking (elsewhere it asks,
                // and the side chat refuses). A side chat stops at the first such change it starts
                // (the change itself may already be done).
                Some("tool_call") if unasked_change(&params["update"]) => {
                    let _ = client.cancel(agent_sid).await;
                    let note = "

(곁가지는 파일을 바꿀 수 없어 여기서 멈췄습니다.)";
                    text.push_str(note);
                    on_chunk(note);
                }
                _ => {}
            }
        }
        // Anything that needs approval (writes, commands) is refused.
        AgentEvent::Request { id, method, .. } if method == "session/request_permission" => {
            let _ = client.conn.respond(id, json!({ "outcome": { "outcome": "cancelled" } })).await;
        }
        AgentEvent::Request { id, method, .. } => {
            let _ = client.conn.respond_error(id, -32601, &format!("client does not implement {method}")).await;
        }
        _ => {}
    }
}

/// The message to pass to the main session, written by the side chat.
pub(crate) async fn relay(state: &Arc<AppState>, side: &str) -> Result<String> {
    let q = "사용자가 이 곁가지 대화에서 나온 내용을 본 세션의 에이전트에게 전하려고 합니다. \
             본 세션 에이전트에게 보낼 메시지를 대화의 주 언어로 짧게 쓰세요. 핵심 결론, 근거, 해 달라는 일을 담으세요. \
             인사말 없이 메시지 본문만 쓰세요.";
    let t = ask(state, side, q, None, |_| {}).await?;
    let t = t.trim().to_owned();
    if t.is_empty() {
        return Err(anyhow!("전달문이 비었습니다"));
    }
    Ok(t)
}

/// Close a side chat and end its process.
pub(crate) async fn close(state: &AppState, side: &str) -> bool {
    let Some(chat) = state.side_chats.lock().await.remove(side) else { return false };
    shutdown(state, &chat).await;
    true
}

async fn shutdown(state: &AppState, chat: &Arc<SideChat>) {
    if chat.closed.swap(true, Ordering::SeqCst) {
        return;
    }
    chat.conn.kill().await;
    state.helpers.lock().unwrap().retain(|c| !Arc::ptr_eq(c, &chat.conn));
}

/// Close the side chats of one session (deleted or moved).
pub(crate) async fn close_for_session(state: &AppState, session: &str) {
    let gone: Vec<Arc<SideChat>> = {
        let mut map = state.side_chats.lock().await;
        let ids: Vec<String> = map.iter().filter(|(_, c)| &*c.session == session).map(|(k, _)| k.clone()).collect();
        ids.into_iter().filter_map(|k| map.remove(&k)).collect()
    };
    for c in gone {
        shutdown(state, &c).await;
    }
}

/// Items 4-52 and 4-60: close the agent's idle side chats before replacing its CLI.
pub(crate) async fn close_for_agent(state: &AppState, agent: AgentKind) {
    let gone = {
        let mut map = state.side_chats.lock().await;
        let ids: Vec<_> = map.iter().filter(|(_, c)| c.agent == agent).map(|(id, _)| id.clone()).collect();
        ids.into_iter().filter_map(|id| map.remove(&id)).collect::<Vec<_>>()
    };
    for chat in gone {
        shutdown(state, &chat).await;
    }
}

/// Close side chats nobody used for SIDE_IDLE_MS, and those of a session (when it goes away).
pub(crate) async fn close_idle(state: &AppState) {
    let now = now_ms();
    let stale: Vec<Arc<SideChat>> = {
        let mut map = state.side_chats.lock().await;
        let ids: Vec<String> = map
            .iter()
            .filter(|(_, c)| now - c.last_used.load(Ordering::SeqCst) > SIDE_IDLE_MS && c.events.try_lock().is_ok())
            .map(|(k, _)| k.clone())
            .collect();
        ids.into_iter().filter_map(|k| map.remove(&k)).collect()
    };
    for c in stale {
        shutdown(state, &c).await;
    }
}

pub(crate) fn info(chat_id: &str, messages: usize, summarized: bool) -> Value {
    json!({ "side": chat_id, "messages": messages, "summarized": summarized })
}
