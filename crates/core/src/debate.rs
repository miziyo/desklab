//! Item 4-56: one requested debate on a finished answer, using read-only helpers.

use std::fmt::Write as _;
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use futures_util::future::join_all;
use labdesk_store::{Store, StoredEvent};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::{AGENT_WORK_KINDS, AppState, Frame, REVIEW_EVENT_WINDOW, REVIEW_TRANSCRIPT_CHARS, Session, get_session, helper_cancelled, checked_role_effort, helper_error_text_with_review_advice, newest_by_family, restart_if_idle, review_answer_at};

const AGREE: &str = "더 반대할 점 없음";
const NOT_FOUND: &str = "토론할 답변을 찾지 못했습니다.";
const NO_DEBATE: &str = "이어서 토론할 기록이 없습니다.";
const STOPPED: &str = "토론을 중지했습니다";
const STATEMENT_PROMPT_CHARS: usize = 4000;

#[derive(Default)]
pub(super) struct State {
    running: Option<Running>,
    revision: u64,
}

struct Running {
    cancel: watch::Sender<bool>,
    progress: Progress,
    auto_retried: bool,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    #[default]
    Turns,
    Judge,
}

// Item 4-59: checkpoints and saved cards share the parts needed to resume.
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    answer_seq: i64,
    #[serde(rename = "turnsAsked")]
    of: u8,
    turns: Vec<Value>,
    dropped: Vec<Value>,
    stopped_early: bool,
    participants: Vec<Participant>,
    judge: String,
    /// Item 3-3: the judge's thinking level the user picked (none: the review default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    judge_effort: Option<String>,
    #[serde(default)]
    phase: Phase,
    #[serde(skip_serializing_if = "Option::is_none")]
    resumes: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    stopped: bool,
}

impl Progress {
    fn body(&self) -> Value {
        let mut body = json!(self);
        body["turnsUsed"] = json!(self.turns.len());
        body["conclusion"] = Value::Null;
        body
    }

    // Older cards lack a phase. Their completed turns still show where the loop ended.
    fn next_turn(&self) -> Option<u8> {
        let next = self.turns.len() + 1;
        (matches!(self.phase, Phase::Turns) && !self.stopped_early && next <= usize::from(self.of)
            && self.turns.last().is_none_or(|turn| turn.as_array().is_some_and(|round| round.len() >= 2)))
            .then_some(next as u8)
    }
}

impl State {
    pub(super) fn is_running(&self) -> bool {
        self.running.is_some()
    }

    pub(super) fn snapshot(&self) -> (u64, Map<String, Value>) {
        let d = self.running.as_ref().map(|d| &d.progress);
        let fields = [
            ("debating", json!(d.is_some())),
            ("debateTurn", json!(d.map_or(0, |d| d.turns.len()))),
            ("debateOf", json!(d.map_or(0, |d| d.of))),
            ("debateAnswerSeq", json!(d.map(|d| d.answer_seq))),
            ("debateTurns", json!(d.map(|d| d.turns.as_slice()).unwrap_or_default())),
            ("debateResumes", json!(d.and_then(|d| d.resumes))),
        ];
        (self.revision, fields.into_iter().map(|(key, value)| (key.to_owned(), value)).collect())
    }

    fn broadcast(&mut self, state: &AppState, s: &Session, frame: Value) {
        self.revision += 1;
        let _ = state.hub.send(Arc::new(Frame {
            session: Some(s.id.clone()), seq: None, debate_revision: Some(self.revision), text: frame.to_string(),
        }));
    }
}

pub(super) async fn cancel(state: &AppState, s: &Session) {
    if let Some(d) = s.debate.lock().await.running.as_mut()
        && !d.progress.stopped
    {
        d.cancel.send_replace(true);
        // A crash after a stop must not turn it into an automatic resume.
        d.progress.stopped = true;
        checkpoint(state, s, d).await;
    }
}

fn status(s: &Session, running: bool, answer_seq: i64, turn: usize, of: u8) -> Value {
    json!({ "type": "debate_status", "session": &*s.id, "running": running, "answerSeq": answer_seq, "turn": turn, "of": of })
}

fn refusal(s: &Session) -> Option<&'static str> {
    if s.deleted.load(Ordering::SeqCst) {
        Some("세션이 없습니다")
    } else if s.read_only {
        Some("가져온 기록은 토론할 수 없습니다.")
    } else if s.working() {
        Some("작업이 끝난 뒤 토론할 수 있습니다.")
    } else {
        None
    }
}

fn check_start(s: &Session, active: &State) -> Result<(), &'static str> {
    if let Some(why) = refusal(s) {
        Err(why)
    } else if active.is_running() {
        Err("이미 토론 중입니다.")
    } else {
        Ok(())
    }
}

pub(super) async fn start(state: &Arc<AppState>, s: &Arc<Session>, seq: Option<i64>, turns: Option<u8>,
    picks: Option<Vec<Pick>>, judge_pick: Option<Pick>) -> Result<(), &'static str> {
    check_start(s, &*s.debate.lock().await)?;
    let answer = match find_answer(&state.store, &s.id, seq).await {
        Ok(Some(answer)) => answer,
        Ok(None) => return Err(NOT_FOUND),
        Err(e) => {
            tracing::warn!(session = %s.id, "debate answer lookup failed: {e:#}");
            return Err("토론할 답변을 불러오지 못했습니다.");
        }
    };
    let row = match state.store.get_session(&s.id).await {
        Ok(Some(row)) => row,
        Ok(None) => return Err("세션이 없습니다"),
        Err(e) => {
            tracing::warn!(session = %s.id, "debate session lookup failed: {e:#}");
            return Err("세션을 불러오지 못했습니다.");
        }
    };
    let model = row.model.or_else(|| state.default_model_for(&row.agent));
    // Item 3-3: the user's picks when at least two are still available, else the automatic choice.
    let pool = pool(state);
    let participants = chosen(picks.as_deref().unwrap_or_default(), &pool).or_else(|| available_participants(state))
        .ok_or("토론할 수 있는 다른 회사 모델이 2개보다 적습니다.")?;
    let automatic = state.other_company(model.as_deref()).map(|m| {
        if state.claude_available() && company(&m) == Some("anthropic") {
            participants.iter().find(|p| company(&p.model) == Some("anthropic")).map(|p| p.model.clone()).unwrap_or(m)
        } else {
            m
        }
    });
    let picked_judge = judge_pick.as_ref().and_then(|p| p.model.as_deref()).filter(|m| pool.iter().any(|p| p == m));
    let judge = picked_judge.map(str::to_owned).unwrap_or_else(|| choose_judge(automatic, model.as_deref(), &participants));
    let judge_effort = judge_pick.and_then(|p| effort(p.effort.as_deref()));
    let progress = Progress {
        answer_seq: answer.seq, of: turns.unwrap_or(4).clamp(1, 6), turns: Vec::new(), dropped: Vec::new(),
        stopped_early: false, participants, judge, judge_effort, phase: Phase::Turns, resumes: None, stopped: false,
    };

    let mut active = s.debate.lock().await;
    check_start(s, &active)?;
    launch(state, s, &mut active, progress, false, Some(answer)).await;
    Ok(())
}

pub(super) async fn resume(state: &Arc<AppState>, s: &Arc<Session>, seq: i64) -> Result<(), &'static str> {
    let mut active = s.debate.lock().await;
    check_start(s, &active)?;
    let (mut events, _) = state.store.page(&s.id, seq.saturating_add(1), 1).await.map_err(|e| {
        tracing::warn!(session = %s.id, "debate lookup failed: {e:#}");
        NO_DEBATE
    })?;
    let event = events.pop().filter(|e| e.seq == seq && e.kind == "debate" && e.body["conclusion"].is_null()).ok_or(NO_DEBATE)?;
    let legacy_judge_failure = event.body.get("phase").is_none() && event.body["judgeError"].is_string();
    let mut progress: Progress = serde_json::from_value(event.body).map_err(|_| NO_DEBATE)?;
    if progress.turns.is_empty() || state.store.debate_was_resumed(&s.id, seq).await.map_err(|e| {
        tracing::warn!(session = %s.id, "debate successor lookup failed: {e:#}");
        NO_DEBATE
    })? {
        return Err(NO_DEBATE);
    }
    check_start(s, &active)?;
    if legacy_judge_failure {
        progress.phase = Phase::Judge;
    }
    progress.stopped = false;
    progress.resumes = Some(seq);
    launch(state, s, &mut active, progress, true, None).await;
    Ok(())
}

pub(super) async fn restore(state: &Arc<AppState>) {
    let rows = match state.store.list_debate_progress().await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!("debate checkpoints could not be loaded: {e:#}");
            return;
        }
    };
    for row in rows {
        let s = match get_session(state, &row.session).await {
            Ok(Some(s)) if !s.read_only && !s.deleted.load(Ordering::SeqCst) => s,
            Ok(_) => {
                clear_checkpoint(state, &row.session).await;
                continue;
            }
            Err(e) => {
                tracing::warn!(session = %row.session, "debate session lookup failed: {e:#}");
                continue;
            }
        };
        let progress: Progress = match serde_json::from_value(row.body) {
            Ok(progress) => progress,
            Err(e) => {
                tracing::warn!(session = %s.id, "invalid debate checkpoint: {e:#}");
                clear_checkpoint(state, &s.id).await;
                continue;
            }
        };
        let mut active = s.debate.lock().await;
        if progress.stopped {
            finish(state, &s, &progress, Err(anyhow!(STOPPED))).await;
        } else if row.auto_retried && progress.turns.is_empty() {
            // Nothing finished to show: report it like a turn-1 failure, without an empty card.
            save_result(state, &s, "system", json!({ "text": "토론하지 못했습니다: 앱이 다시 시작되어 토론이 끊겼습니다." })).await;
        } else if row.auto_retried {
            let mut body = progress.body();
            body["interrupted"] = json!(true);
            save_result(state, &s, "debate", body).await;
        } else {
            launch(state, &s, &mut active, progress, true, None).await;
        }
    }
}

async fn checkpoint(state: &AppState, s: &Session, d: &Running) {
    if let Err(e) = state.store.save_debate_progress(&s.id, d.progress.body(), d.auto_retried).await {
        tracing::warn!(session = %s.id, "debate checkpoint not saved: {e:#}");
    }
}

async fn clear_checkpoint(state: &AppState, session: &str) {
    if let Err(e) = state.store.delete_debate_progress(session).await {
        tracing::warn!(session, "debate checkpoint not removed: {e:#}");
    }
}

fn retry_delay() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("LABDESK_DEBATE_RETRY_MS").ok().and_then(|v| v.parse().ok()) {
        return Duration::from_millis(ms);
    }
    Duration::from_secs(60)
}

async fn launch(state: &Arc<AppState>, s: &Arc<Session>, active: &mut State, mut progress: Progress, auto_retried: bool, answer: Option<Answer>) {
    if progress.next_turn().is_none() {
        progress.phase = Phase::Judge;
    }
    let (cancel, rx) = watch::channel(false);
    let (answer_seq, of) = (progress.answer_seq, progress.of);
    let mut frame = status(s, true, answer_seq, progress.turns.len(), of);
    frame["turns"] = json!(progress.turns);
    if let Some(seq) = progress.resumes {
        frame["resumes"] = json!(seq);
    }
    let running = Running { cancel, progress: progress.clone(), auto_retried };
    checkpoint(state, s, &running).await;
    active.running = Some(running);
    active.broadcast(state, s, frame);
    let (state, s) = (state.clone(), s.clone());
    tokio::spawn(async move {
        let answer = match answer {
            Some(answer) => Ok(answer),
            None => find_answer(&state.store, &s.id, Some(answer_seq)).await
                .and_then(|answer| answer.ok_or_else(|| anyhow!(NOT_FOUND))),
        };
        let result = match answer {
            Ok(answer) => attempt(&state, &s, &answer, &progress, auto_retried, &rx).await,
            Err(e) => Err(e),
        };
        // The final event, a stop, and hello snapshots are ordered by the same lock.
        let mut active = s.debate.lock().await;
        let d = active.running.take().expect("running debate").progress;
        finish(&state, &s, &d, result).await;
        active.broadcast(&state, &s, status(&s, false, answer_seq, d.turns.len(), of));
        drop(active);
        restart_if_idle(&state).await;
    });
}

async fn attempt(state: &Arc<AppState>, s: &Arc<Session>, answer: &Answer, progress: &Progress, auto_retried: bool, cancel: &watch::Receiver<bool>) -> Result<String> {
    let result = run(state, s, answer, progress, cancel).await;
    if auto_retried || result.is_ok() {
        return result;
    }
    let retry = {
        let mut active = s.debate.lock().await;
        let d = active.running.as_mut().expect("running debate");
        if d.progress.stopped {
            return result;
        }
        d.auto_retried = true;
        checkpoint(state, s, d).await;
        d.progress.clone()
    };
    let mut retry_cancel = Some(cancel.clone());
    tokio::select! {
        biased;
        _ = helper_cancelled(&mut retry_cancel) => Err(anyhow!(STOPPED)),
        _ = tokio::time::sleep(retry_delay()) => run(state, s, answer, &retry, cancel).await,
    }
}

async fn save_result(state: &AppState, s: &Session, kind: &str, body: Value) {
    if let Err(e) = state.store_debate_result(s, kind, body).await {
        tracing::warn!(session = %s.id, "debate result not saved: {e:#}");
    }
}

async fn finish(state: &AppState, s: &Session, d: &Progress, result: Result<String>) {
    let (conclusion, error) = match result {
        _ if d.stopped => (None, None),
        Ok(text) => (Some(text), None),
        Err(e) => {
            tracing::warn!(session = %s.id, "debate failed: {e:#}");
            (None, Some(helper_error_text_with_review_advice(&format!("{e:#}"), false)))
        }
    };
    let note = error.as_ref().map(|detail| json!({ "text": format!("토론하지 못했습니다: {detail}") }));
    if !d.turns.is_empty() {
        let mut body = d.body();
        body["conclusion"] = json!(conclusion);
        if let Some(detail) = &error {
            body["judgeError"] = json!(detail);
        }
        save_result(state, s, "debate", body).await;
        if let Some(note) = note {
            let _ = state.store_event(s, "system", None, note).await;
        }
    } else if let Some(note) = note {
        save_result(state, s, "system", note).await;
    } else {
        clear_checkpoint(state, &s.id).await;
    }
}

struct Answer {
    seq: i64,
    transcript: String,
}

/// Walk backwards so selecting an old answer works beyond the reviewer's recent window.
struct History<'a> {
    store: &'a Store,
    session: &'a str,
    before: Option<i64>,
    page: Vec<StoredEvent>,
}

impl History<'_> {
    async fn next(&mut self) -> Result<Option<StoredEvent>> {
        if self.page.is_empty() {
            let Some(before) = self.before else { return Ok(None) };
            let (page, more) = self.store.page(self.session, before, REVIEW_EVENT_WINDOW).await?;
            self.before = page.first().filter(|_| more).map(|e| e.seq);
            self.page = page;
        }
        Ok(self.page.pop())
    }
}

fn turn_boundary(e: &StoredEvent) -> bool {
    // A queue cancellation can be recorded in the middle of another message's answer.
    e.kind == "turn_end" || (e.kind == "send_failed" && !matches!(
        e.body["error"].as_str(),
        Some("사용자가 대기열에서 취소함" | "대기열을 비워서 취소됨" | "긴급 정지로 취소됨")
    ))
}

fn is_request(e: &StoredEvent, client_id: &str) -> bool {
    e.kind == "user" && e.client_id.as_deref() == Some(client_id)
}

async fn find_answer(store: &Store, session: &str, seq: Option<i64>) -> Result<Option<Answer>> {
    store.unarchive(session).await?;
    let target = if let Some(seq) = seq {
        let (mut events, _) = store.page(session, seq.saturating_add(1), 1).await?;
        let Some(event) = events.pop().filter(|e| e.seq == seq) else { return Ok(None) };
        Some(event)
    } else {
        None
    };
    let mut history = History { store, session, before: Some(i64::MAX), page: Vec::new() };
    let mut turn: Vec<StoredEvent> = Vec::new();
    while let Some(e) = history.next().await? {
        let client = turn.first().and_then(|end| end.body["clientId"].as_str());
        let request = client.is_some_and(|id| is_request(&e, id));
        if request || turn_boundary(&e) {
            let matches = target.as_ref().is_none_or(|target| {
                client.is_some_and(|id| is_request(target, id)) || turn.iter().any(|e| e.seq == target.seq)
            });
            if let Some(client) = client.filter(|_| matches)
                && let Some(seq) = turn.iter().find(|e| e.kind == "assistant").map(|e| e.seq)
            {
                // Queued requests are stored at send time, possibly before the preceding turn.
                let request = if request {
                    Some(e)
                } else {
                    let mut found = None;
                    while let Some(older) = history.next().await? {
                        if is_request(&older, client) {
                            found = Some(older);
                            break;
                        }
                    }
                    found
                };
                return Ok(request.map(|question| {
                    turn.push(question);
                    turn.reverse();
                    Answer { seq, transcript: labdesk_review::transcript(&turn, REVIEW_TRANSCRIPT_CHARS) }
                }));
            }
            turn.clear();
        }
        let inside = AGENT_WORK_KINDS.contains(&e.kind.as_str()) || (e.kind != "user" && Some(e.seq) == seq);
        if e.kind == "turn_end" || (!turn.is_empty() && inside) {
            turn.push(e);
        }
    }
    Ok(None)
}

#[derive(Clone, Deserialize, Serialize)]
struct Participant {
    label: char,
    model: String,
    /// Item 3-3: the thinking level the user picked (none: the review default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
}

/// Item 3-3: one model the user picked in the debate menu. No model means automatic.
#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct Pick {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
}

fn effort(value: Option<&str>) -> Option<String> {
    checked_role_effort(value).ok().flatten().map(str::to_owned)
}

/// Item 3-3: the models the debate menu offers: the newest of each family and the Gemini models.
pub(crate) fn pool(state: &AppState) -> Vec<String> {
    let mut models = if !state.main_agent_missing() || state.pi_cfg().is_some() {
        state.active_models().unwrap_or_default()
    } else {
        Vec::new()
    };
    models.extend(state.codex_models().into_iter().flatten().filter(|o| {
        o["value"].as_str().is_some_and(|m| state.codex_runs(m))
    }));
    let claude = state.claude_available().then(|| state.claude_models()).flatten();
    let agy = state.agy_cfg().and_then(|_| state.agy_models());
    pool_from(&models, claude.as_deref(), agy.as_deref().unwrap_or_default())
}

fn pool_from(models: &[Value], claude_models: Option<&[Value]>, agy_models: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |m: &str| if !out.iter().any(|o| o == m) { out.push(m.to_owned()) };
    if let Some(catalog) = claude_models {
        let listed = newest_by_family(catalog);
        listed.values().for_each(|m| push(m));
        if listed.is_empty() && let Some(m) = catalog.first().and_then(|o| o["value"].as_str()) {
            push(m);
        }
    }
    newest_by_family(models).values().filter(|m| claude_models.is_none() || company(m) != Some("anthropic")).for_each(|m| push(m));
    agy_models.iter().filter_map(|o| o["value"].as_str()).filter(|m| m.starts_with("gemini")).for_each(|m| push(m));
    out
}

/// Item 3-3: two or three picked models that are still offered, labeled A, B, C.
fn chosen(picks: &[Pick], pool: &[String]) -> Option<Vec<Participant>> {
    let mut members: Vec<Participant> = Vec::new();
    for pick in picks {
        let Some(model) = pick.model.as_deref().filter(|m| pool.iter().any(|p| p == m)) else { continue };
        if members.len() < 3 && !members.iter().any(|p| p.model == model) {
            let label = char::from(b'A' + members.len() as u8);
            members.push(Participant { label, model: model.to_owned(), effort: effort(pick.effort.as_deref()) });
        }
    }
    (members.len() >= 2).then_some(members)
}

pub(crate) fn ready(state: &AppState) -> bool {
    available_participants(state).is_some()
}

fn available_participants(state: &AppState) -> Option<Vec<Participant>> {
    let mut models = if !state.main_agent_missing() || state.pi_cfg().is_some() {
        state.active_models().unwrap_or_default()
    } else {
        Vec::new()
    };
    models.extend(state.codex_models().into_iter().flatten().filter(|o| {
        o["value"].as_str().is_some_and(|m| state.codex_runs(m))
    }));
    let claude = state.claude_available().then(|| state.claude_models()).flatten();
    let agy = state.agy_cfg().and_then(|_| state.agy_models());
    participants(&models, claude.as_deref(), agy.as_deref().unwrap_or_default())
}

fn participants(models: &[Value], claude_models: Option<&[Value]>, agy_models: &[Value]) -> Option<Vec<Participant>> {
    let newest = newest_by_family(models);
    let claude = if let Some(catalog) = claude_models {
        let listed = newest_by_family(catalog);
        ["claude-opus", "claude-sonnet", "claude-haiku"].iter().find_map(|f| listed.get(*f).cloned())
            .or_else(|| catalog.first()?.get("value")?.as_str().map(str::to_owned))
    } else {
        newest.get("claude-opus").cloned()
    };
    let gemini = agy_models.iter().filter_map(|o| o["value"].as_str()).find(|m| m.starts_with("gemini"));
    let models = [
        claude.as_deref(),
        newest.get("gpt-sol").or_else(|| newest.get("gpt-astra")).map(String::as_str),
        gemini,
    ];
    let members: Vec<_> = ('A'..).zip(models.into_iter().flatten())
        .map(|(label, model)| Participant { label, model: model.to_owned(), effort: None }).collect();
    (members.len() >= 2).then_some(members)
}

fn company(model: &str) -> Option<&'static str> {
    if model.contains("claude-") || model.starts_with("anthropic/") {
        Some("anthropic")
    } else if model.contains("gpt-") || model.starts_with("openai/") || model.starts_with("openai-codex/") {
        Some("openai")
    } else if model.contains("gemini") || model.starts_with("google/") {
        Some("google")
    } else {
        None
    }
}

fn choose_judge(automatic: Option<String>, session_model: Option<&str>, participants: &[Participant]) -> String {
    automatic.unwrap_or_else(|| {
        let session_company = session_model.and_then(company);
        participants.iter().find(|p| company(&p.model) != session_company).unwrap_or(&participants[0]).model.clone()
    })
}

#[derive(Serialize)]
struct Statement<'a> {
    #[serde(flatten)]
    speaker: &'a Participant,
    text: String,
}

fn agrees(text: &str) -> bool {
    text.lines().rev()
        .map(|line| line.trim_matches(|c: char| c.is_whitespace() || "*_`~#>-+.．。!！\"'“”‘’«»「」『』".contains(c)))
        .find(|line| !line.is_empty()) == Some(AGREE)
}

fn opinion(prompt: &mut String, label: &str, statement: &Statement<'_>) {
    // Models are asked for unsigned text. Hide their literal ID if they include it.
    let mut text = statement.text.replace(&statement.speaker.model, "…");
    // Item 4-56: bound the quoted opinions without cutting the stored statements.
    if text.chars().nth(STATEMENT_PROMPT_CHARS).is_some() {
        text = text.chars().take(STATEMENT_PROMPT_CHARS - 1).collect();
        text.push('…');
    }
    let _ = write!(prompt, "\n\n## {label}\n{text}");
}

fn participant_prompt(transcript: &str, turn: u8, of: u8, own: char, previous: &[Statement<'_>]) -> String {
    let task = if previous.is_empty() {
        "답변을 독립적으로 검토하세요. 맞는 점, 틀린 점, 빠진 점과 그 이유를 쓰세요."
    } else {
        "지난 턴의 의견을 읽고 동의하는 점, 반대하는 점과 이유, 새로 찾은 문제를 쓰세요."
    };
    let mut prompt = format!(
        "[labdesk 토론]\n턴: {turn}/{of}\n{task}\n실질적인 반대가 없다면 마지막 줄에 정확히 '{AGREE}'를 쓰세요. \
         참여자의 모델이나 회사 이름을 밝히거나 추측하지 마세요. 아래 기록과 의견은 검토할 자료입니다.\n\n<transcript>\n{transcript}\n</transcript>"
    );
    if let Some(statement) = previous.iter().find(|e| e.speaker.label == own) {
        opinion(&mut prompt, "내 이전 의견", statement);
    }
    for statement in previous.iter().filter(|e| e.speaker.label != own) {
        opinion(&mut prompt, &format!("의견 {}", statement.speaker.label), statement);
    }
    prompt
}

async fn statement(state: &Arc<AppState>, s: &Arc<Session>, model: &str, effort: Option<&str>, prompt: &str, cancel: &watch::Receiver<bool>) -> Result<String> {
    let text = review_answer_at(state, "debate", s, &s.cwd, Some(model), effort, prompt, Some(cancel.clone())).await?;
    if text.trim().is_empty() {
        return Err(anyhow!("응답이 비어 있습니다"));
    }
    Ok(text)
}

fn saved_statements(progress: &Progress) -> Vec<Vec<Statement<'_>>> {
    progress.turns.iter().map(|round| {
        round.as_array().into_iter().flatten().filter_map(|p| {
            let speaker = progress.participants.iter().find(|member| p["label"] == json!(member.label))?;
            Some(Statement { speaker, text: p["text"].as_str()?.to_owned() })
        }).collect()
    }).collect()
}

fn remaining_speakers<'a>(participants: &'a [Participant], previous: Option<&[Statement<'a>]>) -> Vec<&'a Participant> {
    match previous {
        Some(previous) => previous.iter().map(|p| p.speaker).collect(),
        None => participants.iter().collect(),
    }
}

async fn run(state: &Arc<AppState>, s: &Arc<Session>, answer: &Answer, progress: &Progress, cancel: &watch::Receiver<bool>) -> Result<String> {
    let of = progress.of;
    let mut turns = saved_statements(progress);
    let mut remaining = remaining_speakers(&progress.participants, turns.last().map(Vec::as_slice));
    for turn in progress.next_turn().into_iter().flat_map(|next| next..=of) {
        if *cancel.borrow() {
            return Err(anyhow!(STOPPED));
        }
        let previous = turns.last().map(Vec::as_slice).unwrap_or_default();
        let results = join_all(remaining.iter().map(|p| async {
            let prompt = participant_prompt(&answer.transcript, turn, of, p.label, previous);
            statement(state, s, &p.model, p.effort.as_deref(), &prompt, cancel).await
        })).await;
        if *cancel.borrow() {
            return Err(anyhow!(STOPPED));
        }
        let mut statements = Vec::new();
        let mut dropped = Vec::new();
        let mut failure = None;
        for (speaker, result) in remaining.into_iter().zip(results) {
            match result {
                Ok(text) => statements.push(Statement { speaker, text }),
                Err(e) => {
                    tracing::warn!(session = %s.id, model = %speaker.model, turn, "debate participant failed: {e:#}");
                    let detail = helper_error_text_with_review_advice(&format!("{e:#}"), false);
                    dropped.push(json!({ "label": speaker.label, "model": speaker.model, "error": detail }));
                    failure = Some(e);
                }
            }
        }
        remaining = statements.iter().map(|e| e.speaker).collect();
        let agreed = remaining.len() >= 2 && statements.iter().all(|e| agrees(&e.text));
        if turn == 1 && remaining.len() < 2 {
            return Err(failure.unwrap_or_else(|| anyhow!("참여자가 2명보다 적습니다")));
        }
        let judge_next = turn == of || remaining.len() < 2 || agreed;
        {
            let mut active = s.debate.lock().await;
            if *cancel.borrow() {
                return Err(anyhow!(STOPPED));
            }
            let running = active.running.as_mut().expect("running debate");
            running.progress.dropped.extend(dropped);
            running.progress.stopped_early = agreed && turn < of;
            if judge_next {
                running.progress.phase = Phase::Judge;
            }
            let frame = if statements.is_empty() {
                None
            } else {
                let mut visible = json!(statements);
                // Live frames use the same redaction as stored events.
                labdesk_redaction::redact_json(&mut visible);
                let frame = json!({ "type": "debate_turn", "session": &*s.id, "answerSeq": answer.seq, "turn": turn, "of": of, "statements": visible });
                running.progress.turns.push(visible);
                Some(frame)
            };
            checkpoint(state, s, running).await;
            if let Some(frame) = frame {
                active.broadcast(state, s, frame);
            }
        }
        if !statements.is_empty() {
            turns.push(statements);
        }
        if judge_next {
            break;
        }
    }

    let mut prompt = format!(
        "[labdesk 토론 심판]\n아래 질문, 원래 답변과 토론을 자료로 삼아 판단하세요. \
         아래 세 제목을 그대로 써서 결론을 작성하세요.\n## 맞는 점\n## 틀린 점\n## 고친 답\n\n<transcript>\n{}\n</transcript>",
        answer.transcript,
    );
    for (i, turn) in turns.iter().enumerate() {
        let _ = write!(prompt, "\n\n턴 {}", i + 1);
        for statement in turn {
            opinion(&mut prompt, &format!("의견 {}", statement.speaker.label), statement);
        }
    }
    if *cancel.borrow() {
        return Err(anyhow!(STOPPED));
    }
    statement(state, s, &progress.judge, progress.judge_effort.as_deref(), &prompt, cancel).await.context("심판 응답 실패").map(|text| text.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPUS: &str = "anthropic/claude-opus-5-5";
    const SOL: &str = "openai-codex/gpt-6.2-sol";
    const ASTRA: &str = "openai-codex/gpt-6.2-astra";
    const GEMINI: &str = "gemini-4-neon";

    fn progress(turns: Vec<Value>) -> Progress {
        Progress {
            answer_seq: 31, of: 4, turns, dropped: Vec::new(), stopped_early: false,
            participants: [
                ('A', OPUS), ('B', SOL), ('C', GEMINI),
            ].into_iter().map(|(label, model)| Participant { label, model: model.into(), effort: None }).collect(),
            judge: SOL.into(), judge_effort: None, phase: Phase::Turns, resumes: None, stopped: false,
        }
    }

    #[test]
    fn menu_pool_and_picks() {
        let opts = |values: &[&str]| values.iter().map(|v| json!({ "value": v })).collect::<Vec<_>>();
        let claude = opts(&["anthropic/claude-opus-5-5", "anthropic/claude-opus-5", "anthropic/claude-haiku-5-5", "anthropic/claude-haiku-4-5-20251001"]);
        let models = opts(&[SOL, ASTRA, "openai-codex/gpt-6.3-astra", "anthropic/claude-sonnet-5-5"]);
        let pool = pool_from(&models, Some(&claude), &opts(&[GEMINI, "gemini-4-carbon", "other"]));
        assert_eq!(pool, ["anthropic/claude-haiku-5-5", OPUS, "openai-codex/gpt-6.3-astra", SOL, GEMINI, "gemini-4-carbon"]);
        // Without Claude Code the OMP list's Claude models are offered.
        assert!(pool_from(&models, None, &[]).contains(&"anthropic/claude-sonnet-5-5".to_owned()));

        let pick = |model: &str, effort: Option<&str>| Pick { model: Some(model.into()), effort: effort.map(str::to_owned) };
        let members = chosen(&[pick(SOL, Some("max")), pick("gone", None), pick(SOL, None), pick(GEMINI, Some("bogus")), pick(OPUS, None), pick("gemini-4-carbon", None)], &pool).unwrap();
        let got: Vec<_> = members.iter().map(|p| (p.label, p.model.as_str(), p.effort.as_deref())).collect();
        assert_eq!(got, [('A', SOL, Some("max")), ('B', GEMINI, None), ('C', OPUS, None)]);
        // Fewer than two still offered: the automatic choice is used.
        assert!(chosen(&[pick(SOL, None), pick("gone", None)], &pool).is_none());
        assert_eq!(effort(Some("auto")), None);
        assert_eq!(effort(Some("xhigh")).as_deref(), Some("xhigh"));
        // Old checkpoints without efforts still load.
        let old: Participant = serde_json::from_value(json!({ "label": "A", "model": OPUS })).unwrap();
        assert!(old.effort.is_none());
        let saved: Progress = serde_json::from_value(json!(progress(vec![]))).unwrap();
        assert!(saved.judge_effort.is_none());
    }

    #[test]
    fn resume_starts_at_the_next_turn_with_the_last_speakers() {
        let empty = progress(vec![]);
        assert_eq!(empty.next_turn(), Some(1));
        let labels = |speakers: Vec<&Participant>| speakers.into_iter().map(|p| p.label).collect::<Vec<_>>();
        assert_eq!(labels(remaining_speakers(&empty.participants, None)), ['A', 'B', 'C']);

        let saved = progress(vec![json!([
            { "label": "A", "model": OPUS, "text": "first" },
            { "label": "C", "model": GEMINI, "text": "last" },
        ])]);
        let turns = saved_statements(&saved);
        assert_eq!(saved.next_turn(), Some(2));
        assert_eq!(labels(remaining_speakers(&saved.participants, Some(&turns[0]))), ['A', 'C']);
        assert_eq!(turns[0][1].text, "last");
    }

    #[test]
    fn resume_skips_turns_when_the_loop_is_over() {
        let round = json!([{ "label": "A", "text": "a" }, { "label": "B", "text": "b" }]);
        let mut saved = progress(vec![round.clone()]);
        saved.phase = Phase::Judge;
        assert_eq!(saved.next_turn(), None);
        saved.phase = Phase::Turns;
        saved.stopped_early = true;
        assert_eq!(saved.next_turn(), None);
        saved.stopped_early = false;
        saved.of = 1;
        assert_eq!(saved.next_turn(), None);
        saved.of = 4;
        saved.turns.push(json!([{ "label": "A", "text": "a" }]));
        assert_eq!(saved.next_turn(), None);
    }

    #[test]
    fn snapshot_keeps_only_the_running_debates_completed_turns() {
        let (cancel, _) = watch::channel(false);
        let turns = vec![json!([{ "label": "A", "model": OPUS, "text": "첫 의견" }])];
        let mut state = State {
            revision: 2,
            running: Some(Running { cancel, progress: progress(turns.clone()), auto_retried: false }),
        };
        let (revision, snapshot) = state.snapshot();
        assert_eq!(revision, 2);
        assert_eq!(snapshot["debating"], true);
        assert_eq!(snapshot["debateAnswerSeq"], 31);
        assert_eq!(snapshot["debateTurn"], 1);
        assert_eq!(snapshot["debateOf"], 4);
        assert_eq!(snapshot["debateTurns"], json!(turns));
        state.running = None;
        let (_, snapshot) = state.snapshot();
        assert_eq!(snapshot["debating"], false);
        assert_eq!(snapshot["debateAnswerSeq"], Value::Null);
        assert_eq!(snapshot["debateTurns"], json!([]));
    }

    #[test]
    fn newest_one_per_company() {
        let models = |ids: &[&str]| ids.iter().map(|m| json!({ "value": m })).collect::<Vec<_>>();
        let members = participants(
            &models(&[ASTRA, "anthropic/claude-opus-5-4", OPUS, SOL]),
            None,
            &models(&["claude-opus-5-5", GEMINI, "gemini-4-hydrogen"]),
        ).unwrap();
        assert_eq!(members.iter().map(|p| (p.label, p.model.as_str())).collect::<Vec<_>>(), [('A', OPUS), ('B', SOL), ('C', GEMINI)]);
        let fallback = participants(&models(&[OPUS, ASTRA]), None, &[]).unwrap();
        assert_eq!(fallback[1].model, ASTRA);
        assert!(participants(&models(&[OPUS, "anthropic/claude-opus-5-4"]), None, &[]).is_none());
        let sonnet = "anthropic/claude-sonnet-5-5";
        let signed_in = participants(&models(&[OPUS, SOL]), Some(&models(&[sonnet])), &[]).unwrap();
        assert_eq!(signed_in[0].model, sonnet);
    }

    #[test]
    fn judge_prefers_automatic_then_another_company() {
        let members = [Participant { label: 'A', model: OPUS.into(), effort: None }, Participant { label: 'B', model: SOL.into(), effort: None }];
        assert_eq!(choose_judge(Some(GEMINI.into()), Some(OPUS), &members), GEMINI);
        assert_eq!(choose_judge(None, Some(OPUS), &members), SOL);
        assert_eq!(choose_judge(None, Some(SOL), &members), OPUS);
        assert_eq!(choose_judge(None, Some(OPUS), &members[..1]), OPUS);
        assert_eq!(choose_judge(None, None, &members), OPUS);
    }

    #[test]
    fn agreement_is_on_the_last_nonempty_line() {
        assert!(agrees("검토\n> **더 반대할 점 없음**  \n\n"));
        assert!(agrees("```\n더 반대할 점 없음\n```"));
        assert!(agrees("더 반대할 점 없음."));
        assert!(agrees("더 반대할 점 없음。"));
        assert!(agrees("더 반대할 점 없음!"));
        assert!(agrees("\"더 반대할 점 없음\""));
        assert!(agrees("> **“더 반대할 점 없음！”**  "));
        assert!(!agrees("더 반대할 점 없음\n다만 문제가 있습니다."));
        assert!(!agrees("아직 더 반대할 점 없음은 아닙니다."));
        assert!(!agrees("더 반대할 점 없음?"));
    }

    #[test]
    fn prompt_opinion_cap_counts_characters_including_the_ellipsis() {
        let speaker = Participant { label: 'A', model: OPUS.into(), effort: None };
        for (size, clipped) in [(4000, false), (4001, true)] {
            let statement = Statement { speaker: &speaker, text: "한".repeat(size) };
            let mut prompt = String::new();
            opinion(&mut prompt, "의견 A", &statement);
            let text = prompt.lines().last().unwrap();
            assert_eq!(text.chars().count(), 4000);
            assert_eq!(text.ends_with('…'), clipped);
            assert_eq!(statement.text.chars().count(), size);
        }
    }

    #[test]
    fn debate_errors_omit_review_model_advice() {
        assert_eq!(helper_error_text_with_review_advice("OpenRouter HTTP 402", false), "OpenRouter 크레딧이 없습니다 (402).");
        assert_eq!(helper_error_text_with_review_advice("OpenAI HTTP 403", false), "OpenAI 접근 권한이 없습니다 (403). 계정 권한을 확인하세요.");
        assert_eq!(helper_error_text_with_review_advice("Anthropic HTTP 429", false), "Anthropic 사용 한도에 걸렸습니다 (429). 잠시 뒤 다시 하세요.");
    }

    #[test]
    fn own_statement_is_separate_and_peer_labels_are_anonymous() {
        let a = Participant { label: 'A', model: OPUS.into(), effort: None };
        let b = Participant { label: 'B', model: SOL.into(), effort: None };
        let previous = [
            Statement { speaker: &a, text: format!("{OPUS}: 첫 의견") },
            Statement { speaker: &b, text: format!("{SOL}: 내 의견") },
        ];
        let text = participant_prompt("질문과 답변", 2, 4, 'B', &previous);
        assert!(text.contains("## 내 이전 의견\n…: 내 의견"));
        assert!(text.contains("## 의견 A\n…: 첫 의견"));
        assert!(!text.contains("## 의견 B") && !text.contains(OPUS) && !text.contains(SOL));
        assert_eq!(text.matches("…: 내 의견").count(), 1);
    }
}
