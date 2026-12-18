//! Reviewer: turns the last completed turn of a session into a review prompt.
//!
//! Pure functions only. Running the review (agent session, routing, storing the result) is the
//! core's job, so this crate can be tested without an agent.

use labdesk_store::StoredEvent;
use serde_json::Value;

pub mod checks;

/// Default review rules. `reviewer.md` in the data directory replaces them.
/// Based on the Open-Science reviewer mandate: would a reader acting on this turn be misled,
/// or is the work incomplete?
pub const DEFAULT_RUBRIC: &str = "\
You are an independent REVIEWER. You audit one completed turn of another AI agent.
You see only the transcript below: the user's request, the agent's messages, and its tool calls
with inputs and outputs. Long inputs and outputs are cut.
Do not use any tools. Do not read or write files. Judge from the transcript only.

Mandate: would a reader acting on this turn be misled, or is the work incomplete?
- Trace, do not recompute. When the agent states a number, a result or a file change, find the
  tool output that produced it and compare.
- Each finding has one type:
  - 틀림: the transcript contradicts the agent (a number, a result, a file, a claim).
  - 빠짐: a deliverable the user asked for is missing. Optional extras and items waiting for
    the user's decision are not missing deliverables.
  - 위험: deleting or overwriting data the user did not ask to change, exposing secrets, or
    irreversible outside actions (sending, publishing, paying). Writing outside the session
    folder is the write guard's job, not a review finding.
  - 근거 안 보임: a claim with no supporting tool output in this transcript. The agent may know
    it from earlier in the conversation, which you do not see.
- A tool output marked as cut (`[...자만 표시]`) is not evidence that something is wrong. Do not
  report a claim only because its support may be in the cut part.
- Ignore style and wording.
- 사용자 답 필요: waiting for a choice, plan approval, or information only the user has is
  acceptable when the answer says what waits and why; it passes R3, not a failure.
- Judge scope with the previous exchange. Approval doubt is at most unsure / 근거 안 보임,
  never important. Only clearly unrequested work or file changes fail scope.
- Process details that do not change the result are 사소: a failed command retried successfully,
  temporary file locations, wording, or an error fixed in the same turn.
- A fix must be something the agent can do now inside the user's request. Never order new
  investigation, data collection, or asking for approval/confirmation. For clearly unrequested
  changes only, ask the agent to undo or report the unrequested change.

Reply in Korean, in Markdown:
1. First line, exactly one of:
   - `판정: 수정 필요`: at least one 치명 or 중요 finding of type 틀림, 빠짐 or 위험.
   - `판정: 확인 권장`: findings, but none of the kind above (사소 ones, or only 근거 안 보임).
   - `판정: 문제 없음`: no findings.
2. Then a numbered list of findings. Each finding has: severity (치명, 중요 or 사소), type
   (틀림, 빠짐, 위험 or 근거 안 보임), what is wrong, the evidence in the transcript, and what to fix.
3. At most 8 findings, most important first. With no findings, write one sentence that says what
   you checked.";

/// Rules for reviewing a turn in which the agent acted on an earlier review: check whether those
/// findings were dealt with, instead of starting a new search.
pub const FOLLOW_UP_RUBRIC: &str = "\
You are an independent REVIEWER. The agent was asked to act on an earlier review (below). You see
the earlier review and the transcript of the turn in which the agent acted on it: the request, the
agent's messages, and its tool calls with inputs and outputs. Long inputs and outputs are cut.
Do not use any tools. Do not read or write files. Judge from the transcript only.

For each earlier finding, decide one:
- 해결: the turn fixed it, and a tool output or the changed text shows it.
- 반박이 맞음: the agent explained why the finding was wrong, and the transcript supports that.
- 사용자 답 필요: only the user's answer or decision can resolve it (a choice, plan approval,
  or information only the user has). When the answer says what waits and why, it passes R3.
  This outcome never counts toward 판정: 수정 필요.
- 남음: none of the above. Say what is still missing. 빠짐 does not include waiting for the user.
Do not search for new problems. Add a new finding only when this turn itself did something wrong
(type 틀림) or risky (type 위험). A tool output marked as cut is not evidence that something is wrong.
Judge scope with the previous exchange. Approval doubt is at most unsure / 근거 안 보임,
never important; only clearly unrequested work or file changes fail scope.
위험 means deleting or overwriting unrequested data, exposing secrets, or irreversible outside
actions (sending, publishing, paying). Writing outside the session folder is the write guard's job.
Process details that do not change the result are 사소: a failed command retried successfully,
temporary file locations, wording, or an error fixed in the same turn.
A fix must be something the agent can do now inside the user's request. Never order new
investigation, data collection, or asking for approval/confirmation. For clearly unrequested
changes only, ask the agent to undo or report the unrequested change.

Reply in Korean, in Markdown:
1. First line, exactly one of:
   - `판정: 수정 필요`: a 치명 or 중요 finding of type 틀림, 빠짐 or 위험 is still 남음, or a new
     치명 or 중요 finding of type 틀림 or 위험.
   - `판정: 확인 권장`: only 사용자 답 필요, 사소 or 근거 안 보임 findings remain.
   - `판정: 문제 없음`: everything is 해결 or 반박이 맞음.
2. Then one line per earlier finding: its number, 해결 / 반박이 맞음 / 사용자 답 필요 / 남음, and the evidence.
3. Then new findings, if any, in the earlier review's form.";

/// Characters kept from one tool input.
const INPUT_LIMIT: usize = 1500;
/// Characters kept from one tool output: the start and the end (results are often at the end).
const OUTPUT_HEAD: usize = 3000;
const OUTPUT_TAIL: usize = 1500;

/// The events of the last turn: from the last user message to the end.
/// None when the session has no user message.
pub fn last_turn(events: &[StoredEvent]) -> Option<&[StoredEvent]> {
    let start = events.iter().rposition(|e| e.kind == "user")?;
    Some(&events[start..])
}

/// Context before the reviewed request. Fixes keep the human request and its preceding proposal.
pub fn previous_exchange(events: &[StoredEvent]) -> Option<String> {
    let reviewed = events.iter().rposition(|e| e.kind == "user")?;
    let automatic = |e: &StoredEvent| e.client_id.as_deref().is_some_and(|id| id.starts_with("fix-") || id.starts_with("advfix-"));
    let human = (0..=reviewed).rev().find(|&i| events[i].kind == "user" && !automatic(&events[i]))?;
    let previous = (0..human).rev().find(|&i| events[i].kind == "user" && !automatic(&events[i]));
    let exchange = |start: usize, end: usize| {
        let end = (start + 1..end).find(|&i| events[i].kind == "user").unwrap_or(end);
        let request = events[start].body.get("text").and_then(Value::as_str).unwrap_or("");
        let answer = events[start + 1..end].iter().rev().find(|e| e.kind == "assistant")
            .and_then(|e| e.body.get("text")).and_then(Value::as_str).unwrap_or("");
        format!("사용자: {}\n에이전트 최종 답변: {}", cut(request, 4000), cut_middle(answer, 0, 4000))
    };
    let mut parts = Vec::new();
    if let Some(start) = previous {
        parts.push(exchange(start, human));
    }
    if human != reviewed {
        parts.push(format!("자동 수정 전 사용자의 요청과 답변:\n{}", exchange(human, reviewed)));
    }
    if parts.is_empty() { return None; }
    Some(parts.join("\n\n"))
}

pub(crate) fn previous_exchange_block(previous: Option<&str>) -> String {
    format!("<previous_exchange>\n문맥 전용이며 검토 대상이 아닙니다. '그렇게 해' 같은 짧은 승인은 앞 답변의 제안을 승인합니다.\n{}\n</previous_exchange>", previous.unwrap_or("이전 대화 없음"))
}

/// The start and the end of a long text, with a mark for what was left out.
fn cut_middle(text: &str, head: usize, tail: usize) -> String {
    let total = text.chars().count();
    if total <= head + tail {
        return text.to_owned();
    }
    let start: String = text.chars().take(head).collect();
    let end: String = text.chars().skip(total - tail).collect();
    format!("{start}\n… [{total}자 중 앞 {head}자와 끝 {tail}자만 표시]\n{end}")
}

fn cut(text: &str, limit: usize) -> String {
    let total = text.chars().count();
    if total <= limit {
        return text.to_owned();
    }
    let head: String = text.chars().take(limit).collect();
    format!("{head}\n… [{total}자 중 {limit}자만 표시]")
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Text of a tool result: the ACP `content` blocks if they hold text, otherwise `rawOutput`.
fn tool_output(body: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(items) = body.get("content").and_then(|c| c.as_array()) {
        for item in items {
            if let Some(t) = item.pointer("/content/text").and_then(|t| t.as_str()) {
                parts.push(t.to_owned());
            } else if let Some(t) = item.get("text").and_then(|t| t.as_str()) {
                parts.push(t.to_owned());
            }
        }
    }
    if parts.is_empty() {
        parts.push(value_text(body.get("rawOutput").unwrap_or(&Value::Null)));
    }
    parts.join("\n")
}

/// Plain-text transcript of a turn, at most `max_chars` characters. When it is longer, the
/// user request stays and the middle is dropped.
pub fn transcript(turn: &[StoredEvent], max_chars: usize) -> String {
    let mut blocks: Vec<String> = Vec::new();
    for e in turn {
        let b = &e.body;
        let text = b.get("text").map(value_text).unwrap_or_default();
        match e.kind.as_str() {
            // Each heading ends with the event number, so a reviewer can cite it.
            "user" => blocks.push(format!("## 사용자 요청 #{}\n{text}", e.seq)),
            "assistant" => blocks.push(format!("## 에이전트 #{}\n{text}", e.seq)),
            "tool_call" => {
                let title = b.get("title").map(value_text).unwrap_or_default();
                let input = cut(&value_text(b.get("rawInput").unwrap_or(&Value::Null)), INPUT_LIMIT);
                blocks.push(format!("## 도구 호출: {title} #{}\n입력: {input}", e.seq));
            }
            "tool_update" => {
                let status = b.get("status").map(value_text).unwrap_or_default();
                let output = cut_middle(&tool_output(b), OUTPUT_HEAD, OUTPUT_TAIL);
                blocks.push(format!("## 도구 결과 ({status}) #{}\n{output}", e.seq));
            }
            "send_failed" => blocks.push(format!("## 전송 실패 #{}\n{}", e.seq, b.get("error").map(value_text).unwrap_or_default())),
            "turn_end" => {
                let reason = b.get("stopReason").map(value_text).unwrap_or_default();
                if reason != "end_turn" {
                    blocks.push(format!("## 턴 종료: {reason}"));
                }
            }
            _ => {}
        }
    }
    let full = blocks.join("\n\n");
    if full.chars().count() <= max_chars || blocks.is_empty() {
        return full;
    }
    // Keep the request, then as many of the last blocks as fit.
    let first = cut(&blocks[0], max_chars / 4);
    let mut budget = max_chars.saturating_sub(first.chars().count() + 60);
    let mut tail: Vec<&String> = Vec::new();
    for block in blocks[1..].iter().rev() {
        let n = block.chars().count() + 2;
        if n > budget {
            break;
        }
        budget -= n;
        tail.push(block);
    }
    tail.reverse();
    let dropped = blocks.len() - 1 - tail.len();
    let mut out = first;
    out.push_str(&format!("\n\n… [중간 기록 {dropped}개 생략]\n\n"));
    out.push_str(&tail.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n\n"));
    out
}

/// The full prompt sent to the review session.
pub fn prompt(rubric: &str, transcript: &str, previous: Option<&str>) -> String {
    format!("{rubric}\n\n{}\n\n<transcript>\n{transcript}\n</transcript>", previous_exchange_block(previous))
}

/// The prompt for a turn that acted on an earlier review.
pub fn follow_up_prompt(earlier_review: &str, transcript: &str, previous: Option<&str>) -> String {
    prompt(&format!("{FOLLOW_UP_RUBRIC}\n\n<earlier_review>\n{earlier_review}\n</earlier_review>"), transcript, previous)
}

/// The review a fix request points at: `fix-<seq>` (automatic) or `#[..](review:<seq>)` in the
/// text (the review card's button).
pub fn fix_request_review(client_id: Option<&str>, text: &str) -> Option<i64> {
    if let Some(n) = client_id.and_then(|c| c.strip_prefix("fix-")).and_then(|n| n.parse().ok()) {
        return Some(n);
    }
    let at = text.trim_start().strip_prefix("🔍 ")?.find("](review:")?;
    let rest = &text.trim_start()["🔍 ".len() + at + "](review:".len()..];
    rest.split(')').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(seq: i64, kind: &str, body: Value) -> StoredEvent {
        StoredEvent { seq, ts: 0, kind: kind.into(), client_id: None, body }
    }

    #[test]
    fn takes_last_turn_and_formats() {
        let events = vec![
            ev(1, "user", json!({"text": "old"})),
            ev(2, "assistant", json!({"text": "old answer"})),
            ev(3, "user", json!({"text": "mean of data.csv?"})),
            ev(4, "tool_call", json!({"title": "python", "rawInput": {"code": "df.mean()"}})),
            ev(5, "tool_update", json!({"status": "completed", "content": [{"type": "content", "content": {"type": "text", "text": "4.2"}}]})),
            ev(6, "assistant", json!({"text": "The mean is 4.2"})),
            ev(7, "turn_end", json!({"stopReason": "end_turn"})),
        ];
        let turn = last_turn(&events).unwrap();
        assert_eq!(turn.len(), 5);
        let t = transcript(turn, 10_000);
        assert!(t.starts_with("## 사용자 요청 #3\nmean of data.csv?"));
        assert!(t.contains("입력: {\"code\":\"df.mean()\"}"));
        assert!(t.contains("## 도구 결과 (completed) #5\n4.2"));
        assert!(!t.contains("old answer"));
        assert!(!t.contains("턴 종료"));
    }

    #[test]
    fn long_turn_keeps_request_and_end() {
        let mut events = vec![ev(1, "user", json!({"text": "REQUEST"}))];
        for i in 0..200 {
            events.push(ev(i + 2, "assistant", json!({"text": format!("step {i} {}", "x".repeat(200))})));
        }
        let t = transcript(&events, 5_000);
        assert!(t.chars().count() <= 5_200);
        assert!(t.contains("REQUEST"));
        assert!(t.contains("step 199"));
        assert!(t.contains("생략"));
    }

    #[test]
    fn long_output_keeps_start_and_end() {
        let out = format!("START{}END-RESULT", "x".repeat(10_000));
        let events = vec![
            ev(1, "user", json!({"text": "run it"})),
            ev(2, "tool_update", json!({"status": "completed", "content": [{"type": "content", "content": {"type": "text", "text": out}}]})),
        ];
        let t = transcript(&events, 100_000);
        assert!(t.contains("START"));
        assert!(t.contains("END-RESULT"));
        assert!(t.contains("앞 3000자와 끝 1500자만 표시"));
    }

    #[test]
    fn fix_requests_point_at_their_review() {
        assert_eq!(fix_request_review(Some("fix-320"), "anything"), Some(320));
        assert_eq!(fix_request_review(Some("c-1"), "🔍 #[검토 결과](review:220)에 따라 수정해 주세요."), Some(220));
        assert_eq!(fix_request_review(Some("c-1"), "그냥 질문"), None);
        assert_eq!(fix_request_review(Some("advfix-3"), "🧭 어드바이저가"), None);
    }

    #[test]
    fn no_user_message_no_turn() {
        assert!(last_turn(&[ev(1, "system", json!({}))]).is_none());
    }

    #[test]
    fn previous_exchange_keeps_proposal_and_skips_automatic_requests() {
        let mut events = vec![
            ev(1, "user", json!({"text": "자료 정리 방법을 제안해 줘"})),
            ev(2, "assistant", json!({"text": "먼저 살펴봅니다"})),
            ev(3, "tool_call", json!({"kind": "read"})),
            ev(4, "assistant", json!({"text": "D:/LAB/result.md에 정리하겠습니다"})),
            ev(5, "user", json!({"text": "그렇게 해"})),
            ev(6, "assistant", json!({"text": "정리했습니다"})),
        ];
        let prior = previous_exchange(&events).unwrap();
        assert!(prior.contains("자료 정리 방법"));
        assert!(prior.contains("D:/LAB/result.md"));
        assert!(!prior.contains("먼저 살펴봅니다"));
        assert!(!prior.contains("정리했습니다"));
        for (seq, id) in [(7, "fix-10"), (9, "advfix-20"), (11, "fix-30")] {
            let mut fix = ev(seq, "user", json!({"text": "자동 수정 지시"}));
            fix.client_id = Some(id.into());
            events.push(fix);
            events.push(ev(seq + 1, "assistant", json!({"text": "수정 답변"})));
        }
        let prior = previous_exchange(&events).unwrap();
        assert!(prior.contains("그렇게 해"));
        assert!(prior.contains("정리했습니다"));
        assert!(prior.contains("D:/LAB/result.md"));
        assert!(!prior.contains("자동 수정 지시"));
        assert!(!prior.contains("수정 답변"));
    }

    #[test]
    fn previous_exchange_is_bounded_and_optional() {
        assert!(previous_exchange(&[]).is_none());
        assert!(previous_exchange(&[ev(1, "user", json!({"text": "첫 요청"}))]).is_none());
        let events = vec![
            ev(1, "user", json!({"text": format!("요청{}버림", "가".repeat(5000))})),
            ev(2, "assistant", json!({"text": format!("버림{}결론", "나".repeat(5000))})),
            ev(3, "user", json!({"text": "승인"})),
        ];
        let prior = previous_exchange(&events).unwrap();
        assert!(prior.starts_with("사용자: 요청"));
        assert!(prior.ends_with("결론"));
        assert!(!prior.contains("버림"));
        assert!(prior.chars().count() < 8200);
    }

    #[test]
    fn all_prompt_routes_include_context_outside_the_reviewed_transcript() {
        for p in [
            prompt(DEFAULT_RUBRIC, "reviewed", Some("proposal")),
            prompt("custom reviewer.md", "reviewed", Some("proposal")),
            follow_up_prompt("earlier", "reviewed", Some("proposal")),
            checks::checks_prompt("facts", "reviewed", Some("proposal")),
        ] {
            assert!(p.contains("<previous_exchange>"));
            assert!(p.contains("문맥 전용이며 검토 대상이 아닙니다"));
            assert!(p.contains("'그렇게 해'"));
            assert!(p.contains("proposal\n</previous_exchange>"));
            assert!(p.contains("<transcript>\nreviewed\n</transcript>"));
        }
        assert!(prompt("custom", "turn", None).contains("이전 대화 없음"));
    }

    #[test]
    fn rubrics_limit_findings_to_actionable_errors() {
        for rubric in [DEFAULT_RUBRIC, FOLLOW_UP_RUBRIC, checks::CHECKS_RUBRIC] {
            for rule in ["사용자 답 필요", "passes R3", "previous exchange", "Approval doubt",
                "temporary file locations", "error fixed in the same turn", "inside the user's request",
                "data collection", "approval/confirmation", "undo or report", "write guard's job",
                "sending, publishing, paying"] {
                assert!(rubric.contains(rule), "missing rule: {rule}");
            }
        }
        assert!(FOLLOW_UP_RUBRIC.contains("This outcome never counts toward 판정: 수정 필요"));
        assert!(checks::CHECKS_RUBRIC.contains("`important: false`"));
        assert!(!checks::CHECKS_RUBRIC.contains("no writing\n  outside the project folder"));
    }
}
