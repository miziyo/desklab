//! Unattended runs (item 55, a child of goal.rs): a failed turn or an unanswered cause review no
//! longer pauses the loop at once.
//!
//! - A failed round or investigation turn (an agent error, a provider error that OMP reports as
//!   the answer text, a turn that stopped early without the user) is tried again: the files go
//!   back (to the best state for a round, to the candidate for an investigation) and the same
//!   message goes again. Three retries after 5, 15 and 30 minutes; when the third retry fails too
//!   the loop pauses as before. A usage limit waits for its reset (the error's `retry-after-ms`), else 30 minutes,
//!   with no try limit: the time budget ends it.
//! - A cause review that gets no readable answer is asked again on the same waits. After the
//!   tries the gain is not kept: its files are put aside (`labdesk-candidates/r<round>-<name>`)
//!   and the next round message says so; the agent decides whether to bring them back.
//! - The user's stop, the write guard and the emergency stop still pause at once.
//!
//! - Item 4-39: when the model itself is blocked (a usage limit at once, another failure after the
//!   three retries) a round or investigation turn moves to another model and goes again at once:
//!   the newest Opus, then the newest Sonnet (never Fable or Haiku), and never back. With no model
//!   left a limit pauses the loop. The session's model changes, not the default model.
//!
//! While it waits the goal stays "running" with a reason that says when it tries again. A timer
//! queues `/goal 재시도 <token>`; a pause, a resume or an app restart re-arms or runs it.

use super::*;

/// Retries for a failure that is not a usage limit (user decision 2026-11-23: 5, 15, 30 minutes).
pub(super) const RETRIES: u64 = 3;
const WAITS_MIN: [u64; 3] = [5, 15, 30];
const LIMIT_WAIT_MIN: u64 = 30;
/// Item 4-39: the families a blocked loop moves to, in order (user decision 2026-11-27: Fable costs
/// too much, Haiku is too weak).
const SWITCH_TO: [&str; 2] = ["claude-opus", "claude-sonnet"];
/// A limit that asks for a wait up to this long is a short rate limit: it waits, as before.
const SHORT_LIMIT_MS: u64 = 15 * 60_000;
/// After an app restart a running goal goes on after this many minutes.
pub(super) const RESUME_MIN: u64 = 1;

/// A failure's kind: a usage or rate limit (with the wait the provider asked for), or anything else.
#[derive(Debug, PartialEq)]
pub(crate) enum Failure {
    Limit(Option<u64>),
    Other,
}

/// Milliseconds per minute of waiting: 60 000, or less on a test server
/// (`LABDESK_GOAL_RETRY_MS_PER_MIN`, not a setting).
pub(super) fn minute_ms() -> u64 {
    std::env::var("LABDESK_GOAL_RETRY_MS_PER_MIN").ok().and_then(|v| v.parse::<u64>().ok()).filter(|v| *v > 0).unwrap_or(60_000)
}

fn retry_after_ms(text: &str) -> Option<u64> {
    let i = text.find("retry-after-ms=")?;
    let digits: String = text[i + "retry-after-ms=".len()..].chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Limit or other, from an error text.
pub(crate) fn classify(err: &str) -> Failure {
    let l = err.to_lowercase();
    let limit = ["rate_limit", "rate limit", "ratelimit", "usage limit", "quota", "credits", "spend limit", "spending limit", "too many requests"].iter().any(|w| l.contains(w))
        || l.trim_start().starts_with("429")
        || l.contains("\"status\":429")
        || l.contains("http 429");
    if limit { Failure::Limit(retry_after_ms(err)) } else { Failure::Other }
}

/// A provider error in a turn's answer: OMP ends such a turn normally ("end_turn") and sends the
/// error text as the answer, so the answer is read. Only an answer without a journal block counts
/// (a real round always ends with one), and only its end is read. Returns the error text.
pub(crate) fn provider_error(answer: &str) -> Option<String> {
    // The agent's own journal or cause block (the rules' quoted example does not count).
    if gj::parse(answer)["block"] == true || gr::parse_cause(answer)["block"] == true {
        return None;
    }
    let tail: String = {
        let n = answer.chars().count();
        answer.chars().skip(n.saturating_sub(1500)).collect()
    };
    let l = tail.to_lowercase();
    let http_line = tail.lines().any(|line| {
        let t = line.trim_start();
        t.len() > 4 && t.as_bytes()[..3].iter().all(u8::is_ascii_digit) && t.as_bytes()[3] == b' ' && (t[4..].starts_with('{') || t[4..].to_lowercase().contains("error"))
    });
    let marks = [
        "\"type\":\"error\"",
        "\"type\": \"error\"",
        "rate_limit_error",
        "overloaded_error",
        "api_error",
        "retry-after-ms=",
        "econnreset",
        "etimedout",
        "econnrefused",
        "socket hang up",
        "fetch failed",
        "connection error",
        "connection lost",
        "request timed out",
        "stream envelope error",
        "usage limit reached",
        "usage limit has been reached",
        "usage_limit_reached",
    ];
    if !(http_line || marks.iter().any(|m| l.contains(m))) {
        return None;
    }
    // The error is the last paragraph (OMP sends it as its own chunk at the end).
    let last = tail.trim().rsplit("

").next().unwrap_or("").trim();
    Some(cut_chars(if last.is_empty() { tail.trim() } else { last }, 400))
}

/// The wait before retry `n` (1 = the first retry), or None when the retries are used up.
pub(crate) fn wait_min(f: &Failure, n: u64) -> Option<f64> {
    match f {
        Failure::Limit(Some(ms)) => Some((*ms as f64 / 60_000.0).max(1.0) + 0.5),
        Failure::Limit(None) => Some(LIMIT_WAIT_MIN as f64),
        Failure::Other => (1..=RETRIES).contains(&n).then(|| WAITS_MIN[(n as usize - 1).min(WAITS_MIN.len() - 1)] as f64),
    }
}

/// The model a blocked loop moves to: the newest model of the first family in `SWITCH_TO` it has
/// not used yet (the current model's family counts as used). None when none is left.
pub(crate) fn next_model(used_families: &[&str], newest: &BTreeMap<String, String>) -> Option<String> {
    SWITCH_TO.iter().filter(|f| !used_families.contains(f)).find_map(|f| newest.get(*f).cloned())
}

/// Item 4-39: leave out of `newest` the families the loop moved away from (they hit a limit or
/// kept failing), so a review or subagent model is not one of them.
pub(super) fn without_blocked(g: Option<&Goal>, newest: &mut BTreeMap<String, String>) {
    let Some(g) = g else { return };
    let blocked: Vec<&str> = g.switches.iter().filter_map(|x| x["from"].as_str()).filter_map(|m| super::super::model_family(m).map(|f| f.0)).collect();
    newest.retain(|fam, _| !blocked.contains(&fam.as_str()));
}

/// The pause text's part about the tries, once `schedule` gave up on a round or investigation:
/// a limit gives up only when no model is left.
pub(super) fn gave_up(why: &str) -> String {
    match classify(why) {
        Failure::Limit(_) => format!(" 사용량 한도이고 바꿀 모델이 더 없습니다 ({}).", cut_chars(why, 200)),
        Failure::Other => format!(" {RETRIES}번 다시 시도해도 실패했습니다 ({}).", cut_chars(why, 200)),
    }
}

/// The model blocks the loop: a usage limit (not a short rate limit), or another failure whose
/// retries are used up.
fn model_blocked(f: &Failure, attempt: u64) -> bool {
    match f {
        Failure::Limit(Some(ms)) => *ms > SHORT_LIMIT_MS,
        Failure::Limit(None) => true,
        Failure::Other => wait_min(f, attempt).is_none(),
    }
}

/// When the goal's time budget ends (ms).
fn deadline(g: &Goal) -> u64 {
    g.started + g.max_minutes * 60_000
}

/// Wait and try again. `kind`: round | cause | review | eval | revert; `key` names what failed (a
/// new key starts the count again). False when the tries are used up (the caller does what it
/// did before).
pub(super) async fn schedule(state: &Arc<AppState>, s: &Arc<Session>, kind: &str, key: &str, why: &str) -> bool {
    schedule_with(state, s, kind, key, why, Value::Null).await
}

/// `schedule` with the round to conclude again (item 56: eval | revert keep the measured round).
pub(super) async fn schedule_with(state: &Arc<AppState>, s: &Arc<Session>, kind: &str, key: &str, why: &str, end: Value) -> bool {
    let Some(g) = load(s) else { return false };
    if g.status != "running" {
        return false;
    }
    // An evaluation's own output is not a provider's limit.
    let f = if matches!(kind, "eval" | "revert") { Failure::Other } else { classify(why) };
    let attempt = match &g.retry {
        Some(r) if r["kind"] == kind && r["key"] == key => r["attempt"].as_u64().unwrap_or(0) + 1,
        _ => 1,
    };
    // Item 4-43: the best state's evaluation failing again with the same error is not the
    // environment coming back by itself: stop now instead of waiting 15 and 30 more minutes.
    if kind == "eval" && attempt > 1 && g.retry.as_ref().is_some_and(|r| same_error(r["why"].as_str().unwrap_or(""), why)) {
        modify(state, s, |g| g.retry = None).await;
        info(state, s, &format!("⛔ 최고값 상태의 평가가 같은 오류로 다시 실패해 더 기다리지 않고 멈춥니다: {}", cut_chars(why, 200))).await;
        return false;
    }
    // Item 4-39: a blocked model gives way to the next one; the turn goes again at once.
    if matches!(kind, "round" | "cause") && model_blocked(&f, attempt) {
        match switch_model(state, s, &g, &f, why).await {
            Ok(true) => {
                let token = random_token();
                let now = now_ms_u64();
                let r = json!({ "kind": kind, "key": key, "attempt": 0, "at": now, "why": cut_chars(why, 300), "limit": false, "token": token, "end": end });
                modify(state, s, |g| {
                    g.retry = Some(r.clone());
                    g.reason = "모델을 바꿔 다시 시도".into();
                })
                .await;
                arm(state, s, now, &token);
                return true;
            }
            Ok(false) if matches!(f, Failure::Limit(_)) && !g.switches.is_empty() => {
                modify(state, s, |g| g.retry = None).await;
                info(state, s, &format!("⛔ 바꿀 모델이 더 없습니다 (사용량 한도: {}).", cut_chars(why, 200))).await;
                return false;
            }
            Ok(false) => {}
            Err(e) => tracing::warn!("goal model switch failed for {}: {e}", s.id),
        }
    }
    let Some(wait) = wait_min(&f, attempt) else {
        modify(state, s, |g| g.retry = None).await;
        return false;
    };
    let now = now_ms_u64();
    let real_wait_ms = (wait * minute_ms() as f64) as u64;
    // Time spent waiting counts toward the time cap: past it, the goal ends when the timer fires.
    let at = (now + real_wait_ms).min(deadline(&g).max(now));
    let limit = matches!(f, Failure::Limit(_));
    let token = random_token();
    let what = match kind {
        "round" => "회차 턴",
        "cause" => "원인 조사 턴",
        "eval" => "최고값 상태의 평가",
        "revert" => "파일 되돌리기",
        _ => "원인 검토",
    };
    let tries = if limit {
        "사용량 한도".to_owned()
    } else if kind == "eval" {
        // Item 4-43: the same error again stops the goal.
        format!("다시 시도 {attempt}/{RETRIES}, 같은 오류가 다시 나면 멈춤")
    } else {
        format!("다시 시도 {attempt}/{RETRIES}")
    };
    let reason = format!("{what} 실패, {}분 뒤 다시 시도 ({tries})", fmt_num((wait * 10.0).round() / 10.0));
    let r = json!({ "kind": kind, "key": key, "attempt": attempt, "at": at, "why": cut_chars(why, 300), "limit": limit, "token": token, "end": end });
    modify(state, s, |g| {
        g.retry = Some(r.clone());
        g.reason = reason.clone();
    })
    .await;
    info(state, s, &format!("⏳ {reason}: {}", cut_chars(why, 200))).await;
    arm(state, s, at, &token);
    true
}

/// Two failure texts say the same thing (numbers and spaces aside, as stored: 300 characters).
fn same_error(a: &str, b: &str) -> bool {
    let norm = |t: &str| {
        let mut out = String::new();
        let mut digit = false;
        for c in cut_chars(t, 300).chars() {
            if c.is_ascii_digit() {
                if !digit {
                    out.push('#');
                }
                digit = true;
            } else {
                digit = false;
                if !c.is_whitespace() {
                    out.push(c);
                }
            }
        }
        out
    };
    let (x, y) = (norm(a), norm(b));
    !x.is_empty() && x == y
}

/// The session's model, else the default model.
pub(super) async fn session_model(state: &AppState, s: &Session) -> Option<String> {
    state.store.get_session(&s.id).await.ok().flatten().and_then(|r| r.model).or_else(|| state.default_model())
}

/// A model's name from the model list, else its id.
async fn model_name(state: &AppState, id: &str) -> String {
    let list = state.models.lock().await.clone().unwrap_or_default();
    list.iter().find(|o| o["value"] == id).and_then(|o| o["name"].as_str()).filter(|n| !n.is_empty()).unwrap_or(id).to_owned()
}

/// Move the loop's session to the next model (false: no model left). The default model stays.
async fn switch_model(state: &Arc<AppState>, s: &Arc<Session>, g: &Goal, f: &Failure, why: &str) -> Result<bool, String> {
    // Item 4-48: agy has only Gemini models here: no switch to Claude; the loop waits and tries
    // again, then pauses.
    if s.agent == crate::AgentKind::Agy {
        return Ok(false);
    }
    // Item 4-51: the session's harness's list (pi's own on pi).
    let models = state.models_for(s.agent).await.unwrap_or_default();
    let newest = super::super::newest_by_family(&models);
    let current = session_model(state, s).await;
    let used: Vec<&str> = current
        .iter()
        .map(String::as_str)
        .chain(g.switches.iter().filter_map(|x| x["from"].as_str()))
        .filter_map(|m| super::super::model_family(m).map(|f| f.0))
        .collect();
    let Some(to) = next_model(&used, &newest) else { return Ok(false) };
    if current.as_deref() == Some(to.as_str()) {
        return Ok(false);
    }
    let rt = state.rt_slot(s.agent).lock().await.clone();
    if let Some(rt) = &rt {
        if let Some(agent_sid) = s.agent_session_for(rt.generation) {
            rt.client.set_config_option(&agent_sid, "model", &to).await.map_err(|e| e.to_string())?;
            if let Some(effort) = state.effort_for(s) {
                if let Err(e) = super::super::apply_effort(rt, s.agent, &agent_sid, &effort).await {
                    tracing::warn!("could not set thinking level {effort}: {e:#}");
                }
            }
        }
    }
    // Not attached: the model applies when the session attaches.
    if let Err(e) = state.store.set_model(&s.id, Some(&to)).await {
        // Keep the agent and the stored model the same: the agent goes back.
        if let (Some(rt), Some(old)) = (&rt, current.as_deref()) {
            if let Some(agent_sid) = s.agent_session_for(rt.generation) {
                let _ = rt.client.set_config_option(&agent_sid, "model", old).await;
            }
        }
        return Err(e.to_string());
    }
    let from = current.unwrap_or_default();
    let limit = matches!(f, Failure::Limit(_));
    let rec = json!({ "at": now_ms_u64(), "round": g.round, "from": from, "to": to, "limit": limit, "why": cut_chars(why, 200) });
    modify(state, s, |g| g.switches.push(rec.clone())).await;
    state.broadcast_to(s, json!({ "type": "model", "session": &*s.id, "model": to }));
    state.broadcast_sessions().await;
    let cause = if limit { "사용량 한도".to_owned() } else { format!("{RETRIES}번 다시 시도해도 실패") };
    let from_name = if from.is_empty() { "지금 모델".to_owned() } else { model_name(state, &from).await };
    info(state, s, &format!("🔁 {from_name} {cause} → {}로 바꿔 이어 갑니다", model_name(state, &to).await)).await;
    Ok(true)
}

/// Queue `/goal 재시도 <token>` at `at` if the same retry still waits on a running goal.
pub(super) fn arm(state: &Arc<AppState>, s: &Arc<Session>, at: u64, token: &str) {
    let (st, ss, token) = (state.clone(), s.clone(), token.to_owned());
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(at.saturating_sub(now_ms_u64()))).await;
        let still = load(&ss).is_some_and(|g| g.status == "running" && g.retry.as_ref().is_some_and(|r| r["token"] == token.as_str()));
        if still {
            ss.queue.lock().await.push_back(Queued { client_id: format!("{JOB_PREFIX}{}", random_token()), text: format!("/goal 재시도 {token}"), control: true });
            ss.queue_notify.notify_one();
            st.broadcast_status(&ss).await;
        }
    });
}

/// The timer fired.
pub(super) async fn fire(state: &Arc<AppState>, s: &Arc<Session>, token: &str) -> Result<(), String> {
    let Some(g) = load(s) else { return Ok(()) };
    let Some(r) = g.retry.clone().filter(|r| r["token"] == token) else { return Ok(()) };
    if g.status != "running" {
        return Ok(());
    }
    run(state, s, &r).await;
    Ok(())
}

/// A resume (the user's, or after a restart) with a retry waiting: run it now, or wait the rest.
pub(super) async fn resume(state: &Arc<AppState>, s: &Arc<Session>, r: &Value) {
    let at = r["at"].as_u64().unwrap_or(0);
    if at > now_ms_u64() {
        let token = random_token();
        modify(state, s, |g| {
            if let Some(x) = g.retry.as_mut() {
                x["token"] = json!(token);
            }
        })
        .await;
        arm(state, s, at, &token);
        return;
    }
    run(state, s, r).await;
}

async fn run(state: &Arc<AppState>, s: &Arc<Session>, r: &Value) {
    let Some(g) = load(s) else { return };
    if g.over_time() {
        modify(state, s, |g| g.retry = None).await;
        finish(state, s, "done", "정한 시간을 다 썼습니다").await;
        return;
    }
    modify(state, s, |g| g.reason.clear()).await;
    let why = r["why"].as_str().unwrap_or("").to_owned();
    match r["kind"].as_str().unwrap_or("") {
        "round" => resend_round(state, s, &why).await,
        "cause" => resend_cause(state, s, &why).await,
        "eval" | "revert" => {
            // Item 56: the measured round is concluded again (its revert is tried again); a
            // candidate round with nothing measured goes through its candidates again.
            let go_on = match serde_json::from_value::<RoundEnd>(r["end"].clone()) {
                Ok(end) if r["end"].is_object() => conclude_round(state, s, end).await,
                _ if g.cands.is_some() => cand::resume(state, s).await,
                _ => true,
            };
            if go_on {
                finish_or_next(state, s).await;
            }
        }
        _ => {
            // The review again: the measured state is judged and reviewed again.
            if g.cands.is_some() {
                if cand::resume(state, s).await {
                    finish_or_next(state, s).await;
                }
            } else {
                modify(state, s, |g| g.pending_eval = false).await;
                if evaluate_round(state, s, None).await {
                    finish_or_next(state, s).await;
                }
            }
        }
    }
}

/// The same round again, from the best state.
async fn resend_round(state: &Arc<AppState>, s: &Arc<Session>, why: &str) {
    let Some(g) = load(s) else { return };
    if let Err(e) = back_to(state, &g, &g.best_commit).await {
        fail(state, s, &format!("다시 시도하기 전에 파일을 되돌리지 못했습니다: {e}"), false).await;
        return;
    }
    modify(state, s, |g| {
        g.pending_eval = false;
        g.next_note.push_str(&format!("\n지난 시도는 실패했다 ({}). 파일은 최고값 상태로 되돌렸다. 이번 회차를 처음부터 다시 한다.", cut_chars(why, 200)));
    })
    .await;
    send_round(state, s).await;
}

/// The same investigation again, from the candidate's state.
async fn resend_cause(state: &Arc<AppState>, s: &Arc<Session>, why: &str) {
    let Some(g) = load(s) else { return };
    let Some(saved) = g.cause.clone() else {
        finish_or_next(state, s).await;
        return;
    };
    let end: RoundEnd = serde_json::from_value(saved["end"].clone()).unwrap_or_default();
    if let Err(e) = back_to(state, &g, &end.after).await {
        fail(state, s, &format!("다시 시도하기 전에 파일을 되돌리지 못했습니다: {e}"), false).await;
        return;
    }
    let text = format!(
        "{}\n\n(지난 시도는 실패했다: {}. 파일은 후보 상태로 되돌렸다. 처음부터 다시 조사한다.)",
        gr::cause_message(&g.objective, end.round, &end.row, &end.files, end.best, end.cand, &g.metric, saved["review"]["why"].as_str().unwrap_or(""), &journal_file(&g)),
        cut_chars(why, 200)
    );
    let id = format!("{GOAL_PREFIX}{}-{}-c{}", g.id, end.round, now_ms_u64());
    modify(state, s, |g| {
        g.sent_id = id.clone();
        g.reason = "원인 조사 중".into();
    })
    .await;
    match enqueue_message(state, s, &id, &text).await {
        Ok(r) if !r.duplicate => {}
        Ok(_) => fail(state, s, "원인 조사 메시지가 이미 보낸 것으로 처리되어 보내지 못했습니다", false).await,
        Err(e) => fail(state, s, &format!("원인 조사 메시지를 보내지 못했습니다: {e:#}"), false).await,
    }
}

/// A turn ended clean: a retry of its kind is over.
pub(super) async fn done(state: &AppState, s: &Session, kind: &str) {
    if load(s).is_some_and(|g| g.retry.as_ref().is_some_and(|r| r["kind"] == kind)) {
        modify(state, s, |g| g.retry = None).await;
    }
}

/// A review that never came: the gain's files go aside so the agent can bring them back.
/// Returns the folder (relative to the goal folder) or None.
pub(super) async fn put_aside(g: &Goal, round: u64, name: &str) -> Option<String> {
    let dir = PathBuf::from(&g.dir);
    let locks = cand::lock_rels(g);
    let rel = format!("{}/r{round}-{name}", cand::DIR);
    let to = dir.join(&rel);
    let ok = tokio::task::spawn_blocking(move || {
        let _ = std::fs::remove_dir_all(&to);
        cand::copy_tree(&dir, &to, &locks).is_ok()
    })
    .await
    .unwrap_or(false);
    ok.then_some(rel)
}

/// The next round message's line about a gain that got no review.
pub(super) fn aside_note(round: u64, label: &str, row: &Value, folder: Option<&str>, why: &str) -> String {
    let param = row["param"].as_str().unwrap_or("");
    format!(
        "\n지난 {round}회차의 {}{}{}은(는) 점수가 올랐지만 원인 검토를 받지 못해 채택하지 않았다 (검토 모델 오류: {}).{} \
         다시 넣어 볼지는 네가 판단한다. 다시 넣으면 그 회차에 평가와 원인 검토를 받는다.",
        label,
        if param.is_empty() { String::new() } else { format!("[{param}] ") },
        cut_chars(row["hypothesis"].as_str().unwrap_or("변경"), 60),
        cut_chars(why, 120),
        folder.map(|f| format!(" 파일은 {f}에 있다.")).unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_errors_are_told_apart() {
        assert!(same_error("Error: environment broken at line 3 (12:01)", "Error: environment broken at line 3  (12:05)"));
        assert!(!same_error("Error: environment broken", "Error: file missing"));
        assert!(!same_error("", ""));
    }

    #[test]
    fn provider_errors_are_read() {
        let real = "429 {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"This request would exceed your account's rate limit. Please try again later.\"}} retry-after-ms=120000";
        assert_eq!(provider_error(real).as_deref().map(|t| t.starts_with("429")), Some(true));
        assert_eq!(provider_error(&format!("긴 답

{real}")).map(|t| classify(&t)), Some(Failure::Limit(Some(120_000))));
        assert_eq!(classify(real), Failure::Limit(Some(120_000)));
        assert_eq!(classify("This request would exceed your account's rate limit."), Failure::Limit(None));
        assert_eq!(classify("529 {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}"), Failure::Other);
        assert!(provider_error("고쳤다.\n\n529 {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}").is_some());
        assert!(provider_error("socket hang up").is_some());
        // a normal answer, or one that only talks about limits with its journal block
        assert!(provider_error("rate limit 논의\n```journal\n{}\n```").is_none());
        assert!(provider_error("고쳤다. 저항이 200 ohm 올랐다.").is_none());
        assert!(provider_error("").is_none());
    }

    #[test]
    fn codex_limit_is_read() {
        let real = "Codex error event: The usage limit has been reached (code=usage_limit_reached)";
        let found = provider_error(&format!("작업 중\n\n{real}")).expect("read as an error");
        assert_eq!(classify(&found), Failure::Limit(None));
        assert!(provider_error(real).is_some());
    }

    #[test]
    fn next_models() {
        let newest: BTreeMap<String, String> = [
            ("claude-opus", "anthropic/claude-opus-5-5"),
            ("claude-sonnet", "anthropic/claude-sonnet-5-5"),
            ("claude-fable", "anthropic/claude-fable-5-2"),
            ("claude-haiku", "anthropic/claude-haiku-5-5"),
            ("gpt-astra", "openai-codex/gpt-6.2-astra"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .collect();
        // Codex -> Opus -> Sonnet -> none; never Fable or Haiku
        assert_eq!(next_model(&["gpt-astra"], &newest).as_deref(), Some("anthropic/claude-opus-5-5"));
        assert_eq!(next_model(&["claude-opus", "gpt-astra"], &newest).as_deref(), Some("anthropic/claude-sonnet-5-5"));
        assert_eq!(next_model(&["claude-sonnet", "claude-opus", "gpt-astra"], &newest), None);
        assert_eq!(next_model(&["claude-fable"], &newest).as_deref(), Some("anthropic/claude-opus-5-5"));
        // a Sonnet session goes to Opus, then stops
        assert_eq!(next_model(&["claude-sonnet"], &newest).as_deref(), Some("anthropic/claude-opus-5-5"));
        assert_eq!(next_model(&["claude-opus", "claude-sonnet"], &newest), None);
        // no Claude models: no switch
        assert_eq!(next_model(&["gpt-astra"], &BTreeMap::new()), None);
        // what blocks
        assert!(model_blocked(&Failure::Limit(None), 1));
        assert!(model_blocked(&Failure::Limit(Some(3 * 3_600_000)), 1));
        assert!(!model_blocked(&Failure::Limit(Some(120_000)), 1));
        assert!(!model_blocked(&Failure::Other, 3));
        assert!(model_blocked(&Failure::Other, 4));
    }

    #[test]
    fn blocked_families_are_left_out() {
        let mut newest: BTreeMap<String, String> = [("claude-opus", "o"), ("claude-sonnet", "s"), ("claude-fable", "f")].into_iter().map(|(a, b)| (a.to_owned(), b.to_owned())).collect();
        let g = Goal { switches: vec![json!({ "from": "openai-codex/gpt-6.2-astra" }), json!({ "from": "anthropic/claude-opus-5-5" })], ..Default::default() };
        without_blocked(Some(&g), &mut newest);
        assert_eq!(newest.keys().cloned().collect::<Vec<_>>(), vec!["claude-fable", "claude-sonnet"]);
        assert!(gave_up("Codex error event: The usage limit has been reached").contains("바꿀 모델이 더 없습니다"));
        assert!(gave_up("boom").contains("3번 다시 시도해도 실패"));
    }

    #[test]
    fn waits() {
        assert_eq!(wait_min(&Failure::Other, 1), Some(5.0));
        assert_eq!(wait_min(&Failure::Other, 2), Some(15.0));
        assert_eq!(wait_min(&Failure::Other, 3), Some(30.0));
        assert_eq!(wait_min(&Failure::Other, 4), None);
        assert_eq!(wait_min(&Failure::Limit(None), 9), Some(30.0));
        assert_eq!(wait_min(&Failure::Limit(Some(600_000)), 9), Some(10.5));
        assert_eq!(wait_min(&Failure::Limit(Some(1_000)), 1), Some(1.5));
    }
}
