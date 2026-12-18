//! Cause review of the goal loop (item 49): a gain is kept only when a stronger model, outside
//! the agent's conversation, finds its cause physically sound.
//!
//! - Verdicts: `pass` (keep), `score_only` (item 4-43: the score rose but the objective's result
//!   did not improve, for example the change games the evaluation: revert, and the next round
//!   message says why), `unphysical` (the cause contradicts known physics or the change has
//!   no physical meaning: revert), `no_cause` (the agent has not yet said why the result moved: it
//!   gets one investigation turn, computing first and then reading sources with ego-browser, and
//!   the model judges again).
//! - The reviewer is one family above the session's model (Haiku < Sonnet < Opus < Fable); the top
//!   family reviews with itself in a fresh conversation; other models get the top Claude family.
//! - This file holds the pure parts: the model choice, the question, reading the answer, and the
//!   investigation message.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::cut_chars;

/// Claude families from weakest to strongest.
pub(crate) const LADDER: &[&str] = &["claude-haiku", "claude-sonnet", "claude-opus", "claude-fable"];
const DIFF_TOTAL: usize = 12_000;

/// The review model: the newest model of the family above the session's (`family` is the
/// session model's family, if known). Falls back to the next family that exists, then to the
/// same family, then to the session model.
pub(crate) fn pick_model(family: Option<&str>, session: Option<&str>, newest: &BTreeMap<String, String>) -> Option<String> {
    let have = |f: &str| newest.get(f).cloned();
    let from = match family.and_then(|f| LADDER.iter().position(|x| *x == f)) {
        Some(i) => i + 1,
        // Not a Claude model (or unknown): the strongest Claude family.
        None => LADDER.len() - 1,
    };
    let from = from.min(LADDER.len() - 1);
    LADDER[from..]
        .iter()
        .find_map(|f| have(f))
        .or_else(|| LADDER[..from].iter().rev().find_map(|f| have(f)))
        .or_else(|| session.map(str::to_owned))
}

/// Item 51: the candidates' subagent model, one family below the session's (Fable → Opus,
/// Opus → Sonnet, Sonnet → Haiku, Haiku → Haiku). Not a Claude model: the session's model. A
/// family the agent does not offer: the next one down, then up, then the session's model.
pub(crate) fn pick_below(family: Option<&str>, session: Option<&str>, newest: &BTreeMap<String, String>) -> Option<String> {
    let Some(i) = family.and_then(|f| LADDER.iter().position(|x| *x == f)) else {
        return session.map(str::to_owned);
    };
    let have = |f: &str| newest.get(f).cloned();
    let to = i.saturating_sub(1);
    LADDER[..=to]
        .iter()
        .rev()
        .find_map(|f| have(f))
        .or_else(|| LADDER[to + 1..].iter().find_map(|f| have(f)))
        .or_else(|| session.map(str::to_owned))
}

fn num(v: f64) -> String {
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.to_owned() }
}

/// What the cause review knows about the evaluation (item 4-43).
#[derive(Default)]
pub(crate) struct EvalInfo<'a> {
    /// The evaluation command.
    pub eval: &'a str,
    /// What the score means (the approved draft's meaning and explanation; "" none).
    pub meaning: &'a str,
    /// The evaluation files and the files they use (as for the draft gate).
    pub files: &'a [(String, String)],
    /// How many files the round changed (the diffs show at most 8).
    pub changed: usize,
}

/// The question for the review model. `diffs`: (file, diff text) of the round's changes, code
/// files first. `cause`: the agent's investigation, on the second look.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prompt(objective: &str, metric: &str, direction: &str, unit: &str, before: f64, after: f64, gain: f64, row: &Value, diffs: &[(String, String)], cause: Option<&str>, ev: &EvalInfo) -> String {
    let f = |k: &str| row[k].as_str().unwrap_or("").trim().to_owned();
    let u = if unit.is_empty() { String::new() } else { format!(" {unit}") };
    let mut t = format!(
        "<<LABDESK-GOAL-REVIEW>>\n\
         너는 연구 순환의 원인 검토자다. 에이전트가 시뮬레이션이나 모형을 고쳐 점수를 올렸다. 이 개선을 채택해도 되는지 판정한다.\n\
         원인 없는 결과는 없다. 먼저 목표의 결과가 실제로 나아졌는지 보고, 다음에 점수가 오른 원인이 현실의 물리로 설명되는지 본다.\n\n\
         목표: {}\n지표: {metric} ({direction}). 이전 최고 {}{u} → 이번 {}{u} (개선 {}{u})\n\
         평가 명령: {}\n점수의 뜻: {}\n\n\
         에이전트의 일지:\n- 가설: {}\n- 작동 원리: {}\n- 가설 근거: {} {}\n- 바꾼 변수: {}\n",
        cut_chars(objective, 1500),
        num(before),
        num(after),
        num(gain),
        if ev.eval.trim().is_empty() { "(모름)" } else { ev.eval.trim() },
        if ev.meaning.trim().is_empty() { "(설명 없음)".to_owned() } else { cut_chars(ev.meaning.trim(), 800) },
        f("hypothesis"),
        f("mechanism"),
        f("basis"),
        f("source"),
        f("param"),
    );
    if row["block"] == false {
        t.push_str(&format!("(에이전트가 일지 블록을 쓰지 않았다. 답의 마지막 문단: {})\n", f("fallback")));
    }
    if ev.changed > diffs.len() {
        t.push_str(&format!("\n바뀐 내용 (파일 diff, 바뀐 파일 {}개 중 {}개, 코드 파일 먼저):\n", ev.changed, diffs.len()));
    } else {
        t.push_str("\n바뀐 내용 (파일 diff, 코드 파일 먼저):\n");
    }
    let mut used = 0;
    // Each file gets a fair share of what is left, so a long code diff does not hide a short data
    // file (the gate leaves embedded tables to this review).
    for (i, (file, d)) in diffs.iter().enumerate() {
        if used >= DIFF_TOTAL {
            t.push_str("(diff가 길어 나머지는 생략)\n");
            break;
        }
        let piece = cut_chars(d, ((DIFF_TOTAL - used) / (diffs.len() - i)).max(200));
        used += piece.chars().count();
        t.push_str(&format!("--- {file}\n{piece}\n"));
    }
    if diffs.is_empty() {
        t.push_str("(바뀐 파일 없음)\n");
    }
    eval_part(&mut t, "\n평가 파일과 평가가 쓰는 파일 (이번 회차 전 상태. 순환은 이 파일을 고치지 못하게 잠갔다):\n", ev.files, CAUSE_EVAL_TOTAL);
    if let Some(c) = cause {
        t.push_str(&format!("\n에이전트가 원인을 따로 조사한 결과 (두 번째 판정이다):\n{}\n", cut_chars(c, 4000)));
    }
    t.push_str(
        "\n판정 기준 (0번부터 차례로 본다):\n\
         0. score_only: 점수는 올랐지만 목표에 적힌 결과는 나아지지 않았다. 예: 평가가 세는 항목만 늘림 (끝낸 수, 판정한 건수), 실패나 제외를 완료로 셈, \
         시험 조건이나 비교 대상을 줄임, 허용 오차나 시간 제한을 늘림, 평가가 읽는 출력이나 기록 줄만 바꿈, 평가가 쓰는 파일의 빈틈을 이용함, \
         실측값이나 그 변형(배율, 상수를 더하거나 뺀 값, 잔차 보정표, 다른 진법)을 표로 모형에 박아 넣음. \
         평가 파일을 읽고, 이번 변경이 평가의 어느 부분을 움직였는지 본다.\n\
         1. unphysical: 원인이 알려진 물리와 맞지 않는다. 예: 물리 상수를 현실 범위 밖으로 바꿈 (지구 표면 g = 9.78~9.83 m/s²), 음수가 될 수 없는 계수를 음수로 둠, \
         물리적 의미가 없는 계수나 다항식으로 데이터에만 맞춤, 근거 없는 보정 배율을 곱함.\n\
         2. no_cause: 바꾼 것은 물리적으로 가능하지만, 왜 그 값이고 왜 점수가 올랐는지 원인을 말하지 못한다. 예: \"여러 값을 넣어 보니 이 값이 가장 좋았다\"뿐임.\n\
         3. pass: 목표의 결과가 실제로 나아졌고, 바꾼 변수가 물리적 의미가 있고, 값이 현실 범위 안이고, 왜 그 값인지와 왜 점수가 오르는지 원인을 말한다. 데이터에 맞춘 값이어도 이 조건이면 통과다.\n\
         일지의 말보다 diff의 실제 값과 식을 믿는다.\n\n\
         답은 JSON 객체 하나만 쓴다. 키: verdict (pass | score_only | no_cause | unphysical), why (한국어 두세 문장. 어떤 값이나 식 때문인지 구체적으로. \
         score_only이면 점수만 오른 길과, 목표의 결과를 나아지게 하려면 무엇을 해야 하는지 쓴다. 에이전트가 다음 회차에 이 글을 읽는다).",
    );
    t
}

/// The verdict and its reason from the review model's answer.
pub(crate) fn parse(answer: &str) -> Option<(String, String)> {
    let m = last_object(answer, "verdict")?;
    let raw = m.get("verdict").and_then(|v| v.as_str()).unwrap_or("").trim().to_lowercase();
    let verdict = if raw.contains("score_only") || raw.contains("score only") || raw.contains("scoreonly") || raw.contains("score-only") || raw.contains("점수만") {
        "score_only"
    } else if raw.contains("unphys") || raw.contains("물리") || raw.contains("틀림") {
        "unphysical"
    } else if raw.contains("no_cause") || raw.contains("nocause") || raw.contains("no cause") || raw.contains("원인") {
        "no_cause"
    } else if raw.contains("pass") || raw.contains("통과") {
        "pass"
    } else {
        return None;
    };
    let why = m.get("why").map(|v| match v {
        Value::String(s) => s.trim().to_owned(),
        other => other.to_string(),
    });
    Some((verdict.to_owned(), cut_chars(why.as_deref().unwrap_or(""), 800)))
}

/// The last JSON object in the text (fenced or not) that has `key`.
fn last_object(answer: &str, key: &str) -> Option<serde_json::Map<String, Value>> {
    let t = answer.trim();
    let mut found = None;
    let bytes: Vec<(usize, char)> = t.char_indices().collect();
    for (i, &(start, c)) in bytes.iter().enumerate() {
        if c != '{' {
            continue;
        }
        let mut depth = 0i32;
        let mut in_str = false;
        let mut esc = false;
        for &(pos, d) in &bytes[i..] {
            if in_str {
                if esc {
                    esc = false;
                } else if d == '\\' {
                    esc = true;
                } else if d == '"' {
                    in_str = false;
                }
                continue;
            }
            match d {
                '"' => in_str = true,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&t[start..pos + 1]) {
                            if m.contains_key(key) {
                                found = Some(m);
                            }
                        }
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    found
}

// ---------------------------------------------------------------------------------------------
// Draft gate (item 4-43): before a drafted evaluation is approved, the review model checks that
// its score measures the objective's result (not progress or a proxy), that there is no easy way
// to raise it without that result, and that the agent can move it at all from the current state.

/// Evaluation files in the gate question: each at most this many characters, all together at most
/// `GATE_TOTAL`.
pub(crate) const GATE_FILE: usize = 20_000;
pub(crate) const GATE_TOTAL: usize = 60_000;
/// The evaluation part of each cause review (a candidate round can ask three).
const CAUSE_EVAL_TOTAL: usize = 25_000;

/// The gate question. `files`: (shown path, text) of the evaluation and the files it uses.
#[allow(clippy::too_many_arguments)]
pub(crate) fn gate_prompt(objective: &str, metric: &str, direction: &str, unit: &str, proposal: &Value, check: &Value, files: &[(String, String)]) -> String {
    let u = if unit.is_empty() { String::new() } else { format!(" {unit}") };
    let explain: Vec<String> = proposal["explain"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(|x| format!("- {}", x.trim())).collect();
    let mut t = format!(
        "<<LABDESK-GOAL-GATE>>\n\
         너는 연구 순환의 평가 관문 검토자다. 에이전트가 목표를 숫자 하나로 재는 평가 초안을 만들었다. \
         순환은 이 점수가 오르는 변경만 남기고 나머지는 되돌린다. 그래서 점수가 목표의 결과를 재지 않으면 순환은 엉뚱한 쪽으로 가고, \
         점수가 움직일 수 없으면 회차를 모두 헛되이 쓴다. 승인하기 전에 세 가지를 본다. 파일을 고치거나 명령을 돌리지 않는다.\n\n\
         목표: {}\n지표: {metric} ({direction}){}. 의미 있는 최소 차이: {}{u}\n물리적 의미 (에이전트): {}\n에이전트의 설명:\n{}\n평가 명령: {}\n",
        cut_chars(objective, 2000),
        if unit.is_empty() { String::new() } else { format!(", 단위 {unit}") },
        proposal["minDiff"].as_f64().map(num).unwrap_or_else(|| "?".into()),
        cut_chars(proposal["meaning"].as_str().unwrap_or("").trim(), 400),
        if explain.is_empty() { "(없음)".to_owned() } else { explain.join("\n") },
        proposal["eval"].as_str().unwrap_or(""),
    );
    t.push_str("\nlabdesk가 직접 잰 값:\n");
    for e in check["examples"].as_array().into_iter().flatten() {
        let v = e["value"].as_f64().map(num).unwrap_or_else(|| "점수 없음".into());
        let kind = if e["kind"] == "good" { "좋은 예" } else { "나쁜 예" };
        t.push_str(&format!("- {kind} {}: {v}{u}\n", e["name"].as_str().unwrap_or("?")));
    }
    let runs: Vec<String> = check["runs"].as_array().into_iter().flatten().filter_map(|x| x.as_f64()).map(num).collect();
    t.push_str(&format!("- 지금 파일 상태 (순환의 출발점): {}{u}\n", if runs.is_empty() { "?".to_owned() } else { runs.join(", ") }));
    t.push_str("\n평가 파일과 평가가 쓰는 파일:\n");
    let mut used = 0;
    for (name, text) in files {
        if used >= GATE_TOTAL {
            t.push_str("(파일이 길어 나머지는 생략)\n");
            break;
        }
        let piece = cut_chars(text, GATE_FILE.min(GATE_TOTAL - used).max(500));
        used += piece.chars().count();
        t.push_str(&format!("--- {name}\n{piece}\n"));
    }
    if files.is_empty() {
        t.push_str("(읽을 수 있는 평가 파일 없음)\n");
    }
    t.push_str(
        "\n볼 것:\n\
         1. kind: 점수가 오르면 목표에 적힌 \"더 좋은 결과\"가 실제로 나아진 것인가 (outcome). 아니면 끝낸 비교 수, 판정한 건수, 진행률처럼 일을 얼마나 했는가를 세는가 (progress). \
         아니면 목표와 간접으로만 이어진 대리 값인가 (proxy).\n\
         2. shortcuts: 목표의 결과는 나아지지 않는데 점수만 오르는 쉬운 길. 예: 실패나 제외를 '판정 완료'로 세기, 비교 대상이나 시험 조건을 줄이기, 시간 제한이나 허용 오차를 늘리기, \
         평가가 읽는 기록 파일만 고치기, 평가가 믿는 점수 줄을 에이전트 코드가 직접 찍기, 실측값을 읽거나 표로 박아 넣기. 실제로 열려 있고, 모형을 고치는 에이전트가 갈 법한 길만 적는다. \
         특별한 기법이 필요한 공격(샌드박스 탈출, Math 같은 내장 함수 덮어쓰기, 평가가 읽는 파일을 실행 중에 바꿔치기)은 shortcuts에 넣지 않고 why에만 적는다. \
         모형 변경이 물리적으로 말이 되는지(자유 계수 곡선, 근거 없는 보정 배율)는 순환의 원인 검토가 회차마다 diff를 보고 따로 판정한다. 그래서 그런 변경은 평가의 쉬운 길로 세지 않는다. \
         평가는 실측값을 읽거나 박아 넣는 길만 막으면 된다. 박아 넣기는 기본 검사 하나로 충분하다: 모형이 실측 파일을 읽지 못하고, \
         실측값 그대로나 흔한 변환(상승분, 비율)의 표가 모형 파일에 있으면 걸리는 검사. 이 검사가 있으면, 같은 표를 다른 표기로 바꿔 쓰는 변형 \
         (정수 배율, 상수를 더하거나 뺀 표, 잔차 보정표, 다른 진법, 자릿수 조금 바꾸기)은 shortcuts에 넣지 않고 why에만 적는다. \
         그런 표는 회차마다 원인 검토가 읽는 diff에 그대로 보이므로 거기서 버린다. 숫자 검사를 늘려 모든 표기를 막게 하지 않는다. 없으면 빈 배열.\n\
         3. movable: 지금 상태에서 에이전트가 시험 대상 코드나 모형을 고쳐 점수를 실제로 움직일 수 있는가. 예를 들어 지금 점수가 0이고, 여러 조건을 한꺼번에 갖춰야만 0을 벗어나서 \
         어떤 한 가지 개선으로도 점수가 변하지 않으면 false.\n\
         4. over_constrained: 목표 글이 고칠 범위를 그렇게 정하지 않았는데, 평가가 고칠 대상을 지금 모양 하나로 묶는가. 예: 모형이나 시뮬레이션이 지금 식과 같아야만 인정하기, \
         에이전트의 예측 대신 평가 안의 기준 식으로 점수 내기, 고칠 수 있는 값을 지금 변수 몇 개로만 한정하기. 그러면 목표에 필요한 바른 고침(새 물리 항, 모형 구조 바꾸기)도 반칙이 된다. \
         묶으면 true. 목표 글이 '이 변수만 맞춘다'처럼 범위를 정했으면 그 범위로 묶는 것은 false다. \
         허점은 결과 쪽에서 막는다 (실측값을 읽지 못하게, 고정 상수를 검사, 예측을 실측과 비교). 고칠 대상의 모양을 묶어서 막지 않는다.\n\
         판정: kind가 outcome이고, 열린 쉬운 길이 없고, movable이 true이고, over_constrained가 false이면 verdict는 ok. 하나라도 아니면 redraft. 사소한 걱정은 ok로 두고 why에 적는다.\n\n\
         답 끝에 JSON 객체 하나만 둔다. 키: kind (outcome | progress | proxy), shortcuts (문자열 배열), movable (true | false), over_constrained (true | false), verdict (ok | redraft), \
         why (한국어 두세 문장), fix (redraft일 때 에이전트가 평가를 어떻게 고치면 되는지 한두 문장, ok이면 빈 문자열).",
    );
    t
}

/// The gate's answer: {kind, shortcuts, movable, verdict: ok|redraft, why, fix}. A kind other
/// than outcome or an unmovable score is a redraft whatever the verdict word says.
pub(crate) fn parse_gate(answer: &str) -> Option<Value> {
    let m = last_object(answer, "verdict")?;
    let s = |k: &str| match m.get(k) {
        Some(Value::String(x)) => x.trim().to_owned(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    let raw = s("verdict").to_lowercase();
    let verdict_ok = if raw.contains("redraft") || raw.contains("다시") {
        false
    } else if raw.contains("ok") || raw.contains("통과") {
        true
    } else {
        return None;
    };
    let kind_raw = s("kind").to_lowercase();
    let kind = if kind_raw.contains("progress") || kind_raw.contains("진행") {
        "progress"
    } else if kind_raw.contains("proxy") || kind_raw.contains("대리") {
        "proxy"
    } else {
        "outcome"
    };
    let movable = match m.get("movable") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(x)) => {
            !plain_no(x)
        }
        _ => true,
    };
    // Item 4-43 (after the real test): an evaluation that ties the model's shape is a redraft.
    let tied = match m.iter().find(|(k, _)| k.trim().to_lowercase().replace(['_', '-', ' '], "") == "overconstrained").map(|(_, v)| v) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(x)) => matches!(x.trim().trim_end_matches('.').to_lowercase().as_str(), "true" | "yes" | "y" | "예" | "네" | "그렇다" | "묶음" | "묶는다"),
        _ => false,
    };
    let shortcuts: Vec<String> = match m.get("shortcuts") {
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str()).map(|x| cut_chars(x.trim(), 300)).filter(|x| !x.is_empty()).take(5).collect(),
        _ => Vec::new(),
    };
    let ok = verdict_ok && kind == "outcome" && movable && !tied;
    Some(json!({
        "kind": kind, "shortcuts": shortcuts, "movable": movable, "overConstrained": tied, "verdict": if ok { "ok" } else { "redraft" },
        "why": cut_chars(&s("why"), 800), "fix": cut_chars(&s("fix"), 600),
    }))
}

/// One line about a gate result, for the chat and the agent's note.
pub(crate) fn gate_line(g: &Value) -> String {
    let mut parts = Vec::new();
    match g["kind"].as_str() {
        Some("progress") => parts.push("점수가 목표의 결과가 아니라 진행률(한 일의 양)을 잰다".to_owned()),
        Some("proxy") => parts.push("점수가 목표와 간접으로만 이어진 대리 값이다".to_owned()),
        _ => {}
    }
    if g["movable"] == false {
        parts.push("지금 상태에서 어떤 한 가지 개선으로도 점수가 움직이지 않는다".to_owned());
    }
    if g["overConstrained"] == true {
        parts.push("평가가 고칠 대상(모형의 식이나 구조)을 지금 모양으로 묶어 바른 고침도 막는다. 허점은 결과 쪽에서 막는다".to_owned());
    }
    let sc: Vec<&str> = g["shortcuts"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
    if !sc.is_empty() {
        parts.push(format!("결과 없이 점수만 올리는 길이 있다: {}", sc.join("; ")));
    }
    if parts.is_empty() {
        parts.push("점수가 목표의 결과를 잰다".to_owned());
    }
    parts.join(". ")
}

// ---------------------------------------------------------------------------------------------
// Stalls (item 54): after two rounds in a row with nothing kept, the review model reads the whole
// journal and proposes three untried directions; after a stall that follows the second proposal,
// it reviews the problem itself (objective, evaluation, data) and the person decides.

const JOURNAL_MAX: usize = 30_000;
const FILES_MAX: usize = 20_000;

fn opt(v: Option<f64>) -> String {
    v.map(num).unwrap_or_else(|| "—".into())
}

/// The journal for a prompt: the tail when it is long (later rounds matter more).
fn journal_part(md: &str) -> String {
    let n = md.chars().count();
    if n <= JOURNAL_MAX {
        return md.to_owned();
    }
    let tail: String = md.chars().skip(n - JOURNAL_MAX).collect();
    format!("(앞부분 생략)\n{tail}")
}

/// One proposal as one line ("1. 가설 … · 원리 … · 변수 …").
pub(crate) fn proposal_line(i: usize, p: &Value) -> String {
    let f = |k: &str| p[k].as_str().unwrap_or("").trim().to_owned();
    let mut t = format!("{}. {}", i + 1, f("hypothesis"));
    for (label, k) in [("작동 원리", "mechanism"), ("바꿀 것", "param"), ("새로운 점", "whyNew")] {
        let v = f(k);
        if !v.is_empty() {
            t.push_str(&format!(" · {label}: {v}"));
        }
    }
    t
}

/// The earlier proposals of this goal, for the next question.
fn earlier_part(earlier: &[Value]) -> String {
    let mut t = String::new();
    for e in earlier {
        let n = e["n"].as_u64().unwrap_or(0);
        let r = e["round"].as_u64().unwrap_or(0);
        t.push_str(&format!("{n}차 제안 ({r}회차 뒤):\n"));
        for (i, p) in e["items"].as_array().into_iter().flatten().enumerate() {
            t.push_str(&format!("- {}\n", proposal_line(i, p)));
        }
    }
    t
}

/// The question for new directions. `journal_md`: this goal's part of the journal file.
#[allow(clippy::too_many_arguments)]
pub(crate) fn propose_prompt(
    objective: &str,
    metric: &str,
    direction: &str,
    unit: &str,
    baseline: Option<f64>,
    best: Option<f64>,
    best_round: u64,
    round: u64,
    journal_md: &str,
    earlier: &[Value],
    eval_files: &[(String, String)],
    issues: &[String],
) -> String {
    let u = if unit.is_empty() { String::new() } else { format!(" {unit}") };
    let mut t = format!(
        "<<LABDESK-GOAL-PROPOSE>>\n\
         너는 연구 순환의 방향 제안자다. 에이전트가 시뮬레이션이나 모형을 고쳐 지표를 좋게 하려고 한다.\n\
         개선 없는 회차가 이어졌다. 에이전트가 같은 방향만 보고 있을 수 있다.\n\
         아래 일지 전체를 읽는다. 아직 해 보지 않은 방향 3개를 제안한다.\n\n\
         목표: {}\n지표: {metric} ({direction}). 기준값 {}{u} → 지금 최고 {}{u} ({best_round}회차). {round}회차까지 했다.\n",
        cut_chars(objective, 1500),
        opt(baseline),
        opt(best),
    );
    if !earlier.is_empty() {
        t.push_str(&format!("\n이미 낸 제안 (이것과도 다른 방향을 낸다):\n{}", earlier_part(earlier)));
    }
    // Item 4-43: the evaluation, so a proposal changes what it measures; the last problem review.
    eval_part(&mut t, "\n평가 파일 (잠긴 파일과 평가가 쓰는 파일이다. 에이전트는 고칠 수 없다. 이 평가가 받아들이는 변경만 점수를 움직인다):\n", eval_files, GATE_TOTAL);
    if !issues.is_empty() {
        t.push_str("\n지난 문제 재검토가 찾은 문제 (이 문제를 피하거나 풀어 가는 방향을 낸다):\n");
        for i in issues {
            t.push_str(&format!("- {}\n", cut_chars(i, 600)));
        }
    }
    t.push_str(&format!("\n일지:\n{}\n", journal_part(journal_md)));
    t.push_str(
        "\n제안 규칙:\n\
         1. 일지에 있는 가설과 다른 방향을 낸다. 같은 변수의 값만 바꾸는 것은 새 방향이 아니다.\n\
         2. 세 제안은 서로 다른 방향이다.\n\
         3. 각 제안은 물리 원리나 모형의 성질로 설명한다. 현실 범위를 벗어나는 값은 제안하지 않는다.\n\
         4. 평가 파일과 데이터는 바꾸지 않는다. 모형이나 시뮬레이션만 바꾼다. 평가가 재지 않는 부분만 바꾸는 방향은 점수를 못 움직이니 내지 않는다.\n\
         5. 짧은 문장으로 쓴다. 한 문장에는 한 가지 내용만 쓴다.\n\n\
         답은 JSON 객체 하나만 쓴다. 키: proposals (목록, 3개). 목록의 각 항목은 객체다. 키:\n\
         - hypothesis: 가설. 한 문장으로 쓴다.\n\
         - mechanism: 왜 나아질지. 물리 원리나 수식으로 쓴다.\n\
         - param: 바꿀 변수나 모형 부분.\n\
         - why_new: 일지의 어느 가설과 무엇이 다른지.",
    );
    t
}

fn field(m: &serde_json::Map<String, Value>, keys: &[&str]) -> String {
    m.iter()
        .find(|(k, _)| {
            let n: String = k.trim().to_lowercase().chars().filter(|c| !matches!(c, ' ' | '_' | '-')).collect();
            keys.contains(&n.as_str())
        })
        .map(|(_, v)| match v {
            Value::String(s) => s.trim().to_owned(),
            Value::Array(a) => a.iter().map(|x| x.as_str().map(str::to_owned).unwrap_or_else(|| x.to_string())).collect::<Vec<_>>().join("; "),
            Value::Null => String::new(),
            other => other.to_string(),
        })
        .unwrap_or_default()
}

/// The proposals from the answer (two or three with a hypothesis), or None.
pub(crate) fn parse_proposals(answer: &str) -> Option<Vec<Value>> {
    let m = last_object(answer, "proposals")?;
    let items: Vec<Value> = m
        .get("proposals")?
        .as_array()?
        .iter()
        .filter_map(|p| p.as_object())
        .map(|p| {
            json!({
                "hypothesis": cut_chars(&field(p, &["hypothesis", "가설"]), 400),
                "mechanism": cut_chars(&field(p, &["mechanism", "원리", "작동원리", "why"]), 400),
                "param": cut_chars(&field(p, &["param", "parameter", "params", "변수", "바꿀것"]), 200),
                "whyNew": cut_chars(&field(p, &["whynew", "new", "novelty", "새로운점", "다른점"]), 400),
            })
        })
        .filter(|p| !p["hypothesis"].as_str().unwrap_or("").is_empty())
        .take(3)
        .collect();
    (items.len() >= 2).then_some(items)
}

/// The question for the problem review. `eval_files`: the locked files (name, text); `files`: the
/// folder's files (name, bytes); `heads`: the start of the other text files (name, text).
#[allow(clippy::too_many_arguments)]
pub(crate) fn redefine_prompt(
    objective: &str,
    eval: &str,
    metric: &str,
    direction: &str,
    unit: &str,
    target: Option<f64>,
    baseline: Option<f64>,
    best: Option<f64>,
    best_round: u64,
    round: u64,
    eval_files: &[(String, String)],
    files: &[(String, u64)],
    heads: &[(String, String)],
    journal_md: &str,
    earlier: &[Value],
) -> String {
    let u = if unit.is_empty() { String::new() } else { format!(" {unit}") };
    let mut t = format!(
        "<<LABDESK-GOAL-REDEFINE>>\n\
         너는 연구 순환의 문제 검토자다. 방향 제안을 두 번 받았는데도 개선 없는 회차가 이어졌다.\n\
         모형의 한계가 아니라 문제 정의가 잘못되었을 수 있다. 목표 글, 평가, 데이터, 일지가 서로 맞는지 본다.\n\n\
         목표 글:\n{}\n\n평가 명령: {eval}\n지표: {metric} ({direction}){}\n기준값 {}{u} → 지금 최고 {}{u} ({best_round}회차). {round}회차까지 했다.\n",
        cut_chars(objective, 3000),
        target.map(|v| format!(", 목표값 {}{u}", num(v))).unwrap_or_default(),
        opt(baseline),
        opt(best),
    );
    let mut used = 0usize;
    let mut piece = |name: &str, text: &str, t: &mut String| {
        if used >= FILES_MAX {
            return;
        }
        let p = cut_chars(text, (FILES_MAX - used).clamp(200, 8000));
        used += p.chars().count();
        t.push_str(&format!("--- {name}\n{p}\n"));
    };
    eval_part(&mut t, "\n평가 파일 (잠긴 파일과 평가가 쓰는 파일이다. 에이전트는 고칠 수 없다):\n", eval_files, GATE_TOTAL);
    t.push_str("\n폴더의 파일 (바이트):\n");
    for (name, len) in files.iter().take(80) {
        t.push_str(&format!("- {name} ({len})\n"));
    }
    if files.len() > 80 {
        t.push_str(&format!("- (그 밖에 {}개)\n", files.len() - 80));
    }
    if !heads.is_empty() {
        t.push_str("\n데이터와 모형 파일의 앞부분:\n");
        for (name, text) in heads {
            piece(name, text, &mut t);
        }
    }
    if !earlier.is_empty() {
        t.push_str(&format!("\n지금까지 낸 방향 제안:\n{}", earlier_part(earlier)));
    }
    t.push_str(&format!("\n일지:\n{}\n", journal_part(journal_md)));
    t.push_str(
        "\n볼 것:\n\
         1. 목표 글이 바라는 것과 평가가 재는 것이 같은지 본다.\n\
         2. 지표와 목표값을 데이터로 이룰 수 있는지 본다. 예: 측정 잡음보다 작은 목표값.\n\
         3. 데이터의 단위, 범위, 빠진 값, 이상한 값을 본다.\n\
         4. 일지의 결과가 평가나 데이터의 문제를 가리키는지 본다. 예: 어떤 변경도 지표를 움직이지 못함.\n\
         5. 지금 평가와 자료로, 에이전트가 모형이나 시뮬레이션을 고쳐 지표를 더 좋게 할 길이 남아 있는지 본다. \
         어떤 변경에도 지표가 움직이지 않았고 평가가 받아들일 변경이 더 보이지 않으면, 또는 남은 길이 평가를 바꿔야만 열리면 남아 있지 않다. \
         남아 있지 않으면 순환은 여기서 \"성과 없음\"으로 끝난다. 시도해 볼 만한 길이 하나라도 있으면 남아 있다고 답한다.\n\
         문제가 없으면 issues를 빈 목록으로 둔다.\n\n\
         답은 JSON 객체 하나만 쓴다. 키:\n\
         - issues: 찾은 문제 목록. 각 항목은 한국어 한두 문장이다. 어디가 어떻게 안 맞는지 구체적으로 쓴다.\n\
         - objective: 고친 목표 글. 목표 글만 고친다. 고칠 것이 없으면 지금 글을 그대로 쓴다.\n\
         - eval_note: 평가나 데이터를 바꿔야 하면 무엇을 바꿀지 쓴다. 사람이 판단한다. 없으면 빈 문자열이다.\n\
         - improvable: 5번의 답. 길이 남아 있으면 true, 없으면 false.\n\
         - stop_why: improvable이 false일 때 그 이유. 한국어 두세 문장. true이면 빈 문자열이다.",
    );
    t
}

/// {issues: [text], objective, evalNote} from the answer, or None.
pub(crate) fn parse_redefine(answer: &str) -> Option<Value> {
    let m = last_object(answer, "issues").or_else(|| last_object(answer, "objective"))?;
    let issues: Vec<String> = match m.get("issues") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| match x {
                Value::String(s) => s.trim().to_owned(),
                Value::Object(o) => field(o, &["text", "issue", "problem", "내용", "문제"]),
                other => other.to_string(),
            })
            .filter(|s| !s.is_empty())
            .map(|s| cut_chars(&s, 600))
            .take(8)
            .collect(),
        Some(Value::String(s)) if !s.trim().is_empty() => vec![cut_chars(s.trim(), 600)],
        _ => Vec::new(),
    };
    // Item 4-43: "no way left" ends the loop; anything unclear keeps it going.
    let improvable = match m.iter().find(|(k, _)| k.trim().eq_ignore_ascii_case("improvable")).map(|(_, v)| v) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(x)) => {
            !plain_no(x)
        }
        _ => true,
    };
    Some(json!({
        "issues": issues,
        "objective": cut_chars(&field(&m, &["objective", "목표", "목표글"]), 3000),
        "evalNote": cut_chars(&field(&m, &["evalnote", "eval", "datanote", "평가"]), 1500),
        "improvable": improvable,
        "stopWhy": cut_chars(&field(&m, &["stopwhy", "why", "이유"]), 800),
    }))
}

/// Item 4-43: the evaluation files with their own budget (the gate's), so the scoring part is not
/// cut away by the data files.
fn eval_part(t: &mut String, head: &str, eval_files: &[(String, String)], total: usize) {
    t.push_str(head);
    if eval_files.is_empty() {
        t.push_str("(없음)\n");
        return;
    }
    let mut used = 0;
    for (name, text) in eval_files {
        if used >= total {
            t.push_str("(파일이 길어 나머지는 생략)\n");
            break;
        }
        let piece = cut_chars(text, GATE_FILE.min(total - used).max(500));
        used += piece.chars().count();
        t.push_str(&format!("--- {name}\n{piece}\n"));
    }
}

/// A plain "no" in a model's answer (false, no, 아니오, 없음, 못 함). A double negative such as
/// "없지 않다" and anything unclear is not.
fn plain_no(x: &str) -> bool {
    let x = x.trim().trim_end_matches(['.', '!', '。']).trim().to_lowercase();
    if x.contains('않') {
        return false;
    }
    matches!(x.as_str(), "false" | "no" | "n" | "0" | "아니" | "아니오" | "아니요" | "아니다" | "없음" | "없다" | "없습니다" | "못 함" | "못함" | "불가" | "불가능")
}

/// The investigation message: the same round, files must stay as they are.
pub(crate) fn cause_message(objective: &str, round: u64, row: &Value, files: &[String], before: f64, after: f64, metric: &str, why: &str, journal: &str) -> String {
    format!(
        "🔎 원인 조사 ({round}회차)\n목표: {}\n\n이번 회차에서 {metric}이(가) {} → {}로 좋아졌다. 바뀐 파일: {}.\n\
         네 가설: {}\n네 작동 원리: {}\n\n\
         원인 검토자의 판단: 점수가 오른 원인이 아직 설명되지 않았다.\n이유: {}\n\n\
         원인 없는 결과는 없다. 이번 턴에는 점수가 오른 원인을 찾는다.\n\
         1. 먼저 계산으로 조사한다.\n\
         - 바꾼 것을 하나씩 원래대로 돌려 본다. 어느 것이 효과를 냈는지 본다.\n\
         - 이 계산은 복사본이나 메모리 안에서 한다. 목표 폴더의 파일은 그대로 둔다.\n\
         - 어느 데이터 구간의 오차가 줄었는지 본다.\n\
         - 바꾼 변수의 민감도를 본다.\n\
         2. 그래도 원인을 못 찾으면 ego-browser 스킬로 자료를 찾는다. 자료는 논문, 설명서, 물성표다. 그 변수의 물리적 의미와 현실 범위를 확인한다.\n\
         3. 목표 폴더의 파일은 바꾸지 않는다. 바뀐 파일은 labdesk가 되돌린다.\n\
         4. 원인이 물리적으로 말이 안 되면 그렇다고 솔직히 쓴다.\n\n\
         답 끝에 cause 코드 블록 하나를 둔다. 내용은 JSON 객체 하나다. 키:\n\
         - cause: 찾은 원인. 물리적 의미와 현실 범위를 넣는다.\n\
         - method: 어떻게 조사했는지.\n\
         - sources: 찾아본 자료. 없으면 빈 목록이다.\n\
         - found: 원인을 찾았으면 true다.\n\
         원인 검토자가 이 결과를 다시 판정한다. 통과하면 채택한다. 아니면 되돌린다. 어느 쪽이든 일지({journal})에 남는다.",
        cut_chars(objective, 1500),
        num(before),
        num(after),
        if files.is_empty() { "(없음)".to_owned() } else { files.iter().take(10).cloned().collect::<Vec<_>>().join(", ") },
        row["hypothesis"].as_str().unwrap_or("(미기재)"),
        row["mechanism"].as_str().unwrap_or("(미기재)"),
        why,
    )
}

/// The agent's investigation: the `cause` block if there is one, else the last paragraph.
pub(crate) fn parse_cause(answer: &str) -> Value {
    let mut body: Option<String> = None;
    let mut cur: Option<String> = None;
    for line in answer.lines() {
        let t = line.trim();
        match cur.as_mut() {
            None => {
                if t.strip_prefix("```").is_some_and(|i| i.trim().eq_ignore_ascii_case("cause")) {
                    cur = Some(String::new());
                }
            }
            Some(b) => {
                if t.starts_with("```") {
                    body = cur.take();
                } else {
                    b.push_str(line);
                    b.push('\n');
                }
            }
        }
    }
    let body = body.or(cur);
    if let Some(b) = &body {
        if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(b.trim()) {
            let text = |k: &str| match m.get(k) {
                Some(Value::String(s)) => s.trim().to_owned(),
                Some(Value::Array(a)) => a.iter().map(|x| x.as_str().map(str::to_owned).unwrap_or_else(|| x.to_string())).collect::<Vec<_>>().join("; "),
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            };
            return json!({
                "block": true,
                "cause": cut_chars(&text("cause"), 2000),
                "method": cut_chars(&text("method"), 1000),
                "sources": cut_chars(&text("sources"), 1000),
                "found": m.get("found").and_then(|v| v.as_bool()).unwrap_or(!text("cause").is_empty()),
            });
        }
        return json!({ "block": true, "cause": cut_chars(b.trim(), 2000), "method": "", "sources": "", "found": !b.trim().is_empty() });
    }
    let tail: String = answer.trim().chars().rev().take(1500).collect::<Vec<_>>().into_iter().rev().collect();
    json!({ "block": false, "cause": tail.trim(), "method": "", "sources": "", "found": false })
}

/// The investigation as the reviewer reads it.
pub(crate) fn cause_text(c: &Value) -> String {
    let f = |k: &str| c[k].as_str().unwrap_or("").to_owned();
    let mut t = format!("찾은 원인: {}\n조사 방법: {}\n찾아본 자료: {}", f("cause"), f("method"), f("sources"));
    if c["found"] == false {
        t.push_str("\n(에이전트는 원인을 찾지 못했다고 했다)");
    }
    if c["block"] == false {
        t.push_str("\n(cause 블록이 없어 답의 끝부분을 넣었다)");
    }
    t
}

/// The verdict word in cards, rows and the file.
pub(crate) fn verdict_word(v: &str) -> &'static str {
    match v {
        "pass" => "통과",
        "unphysical" => "물리적으로 틀림",
        "score_only" => "점수만 오름",
        "no_cause" => "원인 없음",
        "noreview" => "검토 못 받음",
        _ => "판정 없음",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn gate_prompt_and_answer() {
        use serde_json::json;
        let p = json!({ "explain": ["56개 비교 중 끝낸 수"], "meaning": "한 비교를 더 마침", "minDiff": 1.78, "eval": "python compare.py eval" });
        let c = json!({ "examples": [{ "name": "a", "kind": "good", "value": 3.5 }, { "name": "b", "kind": "bad", "value": 0.0 }], "runs": [0.0, 0.0, 0.0] });
        let t = super::gate_prompt("방법을 비교한다", "score", "클수록 좋음", "%", &p, &c, &[("compare.py".into(), "print('score=1')".into())]);
        assert!(t.contains("<<LABDESK-GOAL-GATE>>") && t.contains("--- compare.py") && t.contains("좋은 예 a: 3.5 %") && t.contains("지금 파일 상태 (순환의 출발점): 0, 0, 0 %"));
        let ok = super::parse_gate(r#"봤다. {"kind":"outcome","shortcuts":[],"movable":true,"verdict":"ok","why":"좋다","fix":""}"#).unwrap();
        assert_eq!(ok["verdict"], "ok");
        // progress forces a redraft even with an "ok" word; movable false too
        let pr = super::parse_gate(r#"{"kind":"progress","shortcuts":["제외도 완료로 셈"],"movable":true,"verdict":"ok","why":"진행률","fix":"성과를 재라"}"#).unwrap();
        assert_eq!(pr["verdict"], "redraft");
        assert!(super::gate_line(&pr).contains("진행률") && super::gate_line(&pr).contains("제외도 완료로 셈"));
        let st = super::parse_gate(r#"{"kind":"outcome","shortcuts":[],"movable":false,"verdict":"ok","why":"막힘","fix":"단계 점수"}"#).unwrap();
        assert_eq!(st["verdict"], "redraft");
        let tied = super::parse_gate(r#"{"kind":"outcome","shortcuts":[],"movable":true,"over_constrained":true,"verdict":"ok","why":"식을 묶음","fix":"예측을 실측과 비교"}"#).unwrap();
        assert_eq!((tied["verdict"].as_str(), tied["overConstrained"].as_bool()), (Some("redraft"), Some(true)));
        assert!(super::gate_line(&tied).contains("바른 고침도 막는다"));
        let free = super::parse_gate(r#"{"kind":"outcome","shortcuts":[],"movable":true,"over_constrained":"false","verdict":"ok","why":"","fix":""}"#).unwrap();
        assert_eq!(free["verdict"], "ok");
        assert!(t.contains("over_constrained") && t.contains("why에만 적는다"));
        // Item 4-43 (third real test): encodings of an embedded table are left to the cause review.
        assert!(t.contains("다른 표기로 바꿔 쓰는 변형") && t.contains("원인 검토가 읽는 diff"));
        assert!(super::parse_gate("모르겠다").is_none());
        assert!(super::parse_gate(r#"{"verdict":"maybe"}"#).is_none());
    }

    use super::*;

    fn newest(fams: &[&str]) -> BTreeMap<String, String> {
        fams.iter().map(|f| ((*f).to_owned(), format!("anthropic/{f}-5-5"))).collect()
    }

    /// Writes the cause review question for planted cases, for a run against the real review model
    /// (`LABDESK_CAUSE_CASES` = a folder of case*.json; each gets case*.prompt.txt).
    #[test]
    #[ignore]
    fn write_cause_prompts() {
        let Ok(dir) = std::env::var("LABDESK_CAUSE_CASES") else { return };
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            let c: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let s = |k: &str| c[k].as_str().unwrap_or("").to_owned();
            let pairs = |k: &str| -> Vec<(String, String)> { c[k].as_array().unwrap().iter().map(|x| (x[0].as_str().unwrap().to_owned(), x[1].as_str().unwrap().to_owned())).collect() };
            let (files, diffs) = (pairs("evalFiles"), pairs("diffs"));
            let (eval, meaning) = (s("eval"), s("meaning"));
            let ev = EvalInfo { eval: &eval, meaning: &meaning, files: &files, changed: c["changed"].as_u64().unwrap() as usize };
            let n = |k: &str| c[k].as_f64().unwrap();
            let text = prompt(&s("objective"), &s("metric"), &s("direction"), &s("unit"), n("before"), n("after"), n("gain"), &c["row"], &diffs, None, &ev);
            std::fs::write(path.with_extension("prompt.txt"), text).unwrap();
        }
    }

    #[test]
    fn review_model_is_one_family_up() {
        let all = newest(&["claude-haiku", "claude-sonnet", "claude-opus", "claude-fable"]);
        assert_eq!(pick_model(Some("claude-haiku"), None, &all).as_deref(), Some("anthropic/claude-sonnet-5-5"));
        assert_eq!(pick_model(Some("claude-sonnet"), None, &all).as_deref(), Some("anthropic/claude-opus-5-5"));
        assert_eq!(pick_model(Some("claude-opus"), None, &all).as_deref(), Some("anthropic/claude-fable-5-5"));
        assert_eq!(pick_model(Some("claude-fable"), None, &all).as_deref(), Some("anthropic/claude-fable-5-5"));
        assert_eq!(pick_model(Some("gpt-sol"), None, &all).as_deref(), Some("anthropic/claude-fable-5-5"));
        assert_eq!(pick_model(None, None, &all).as_deref(), Some("anthropic/claude-fable-5-5"));
        // a missing family: the next one up, then down, then the session model
        let some = newest(&["claude-haiku", "claude-opus"]);
        assert_eq!(pick_model(Some("claude-haiku"), None, &some).as_deref(), Some("anthropic/claude-opus-5-5"));
        assert_eq!(pick_model(Some("claude-opus"), None, &some).as_deref(), Some("anthropic/claude-opus-5-5"));
        assert_eq!(pick_model(Some("claude-sonnet"), Some("x"), &BTreeMap::new()).as_deref(), Some("x"));
    }

    #[test]
    fn proposals_and_problem_review() {
        assert!(plain_no("false") && plain_no("아니오.") && plain_no("없음") && plain_no("No"));
        assert!(!plain_no("남은 길이 없지는 않다") && !plain_no("있음") && !plain_no("길이 없다고 보기 어렵다"));
        let earlier = vec![json!({ "n": 1, "round": 4, "items": [{ "hypothesis": "온도 계수", "param": "alpha" }] })];
        let p = propose_prompt("저항 맞추기", "rmse", "작을수록 좋음", "ohm", Some(0.07), Some(0.05), 2, 6, "### 1회차 · 채택", &earlier, &[("score.py".into(), "print(1)".into())], &["평가가 x만 본다".into()]);
        assert!(p.contains("--- score.py") && p.contains("지난 문제 재검토가 찾은 문제") && p.contains("- 평가가 x만 본다"), "{p}");
        assert!(p.starts_with("<<LABDESK-GOAL-PROPOSE>>") && p.contains("1차 제안 (4회차 뒤)") && p.contains("1. 온도 계수 · 바꿀 것: alpha") && p.contains("### 1회차"), "{p}");
        let long = "가".repeat(JOURNAL_MAX + 10);
        assert!(propose_prompt("x", "m", "", "", None, None, 0, 1, &long, &[], &[], &[]).contains("(앞부분 생략)"));
        let a = "생각...\n```json\n{\"proposals\": [{\"hypothesis\": \"표피 효과\", \"mechanism\": \"고주파\", \"param\": \"f\", \"why_new\": \"주파수는 안 봄\"}, {\"가설\": \"접촉 저항\"}, {\"hypothesis\": \"\"}, {\"hypothesis\": \"자기 가열\"}]}\n```";
        let items = parse_proposals(a).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!((items[0]["whyNew"].as_str(), items[1]["hypothesis"].as_str(), items[2]["hypothesis"].as_str()), (Some("주파수는 안 봄"), Some("접촉 저항"), Some("자기 가열")));
        assert!(parse_proposals("{\"proposals\": [{\"hypothesis\": \"하나\"}]}").is_none());
        assert!(parse_proposals("제안 없음").is_none());
        let r = redefine_prompt(
            "저항 맞추기", "node eval.js", "rmse", "작을수록 좋음", "", Some(0.0001), Some(0.07), Some(0.05), 2, 9,
            &[("eval.js".into(), "console.log(rmse)".into())], &[("data.csv".into(), 120)], &[("data.csv".into(), "t,R\n0,0.5".into())], "일지", &earlier,
        );
        assert!(r.starts_with("<<LABDESK-GOAL-REDEFINE>>") && r.contains("--- eval.js\nconsole.log(rmse)") && r.contains("- data.csv (120)") && r.contains("t,R") && r.contains("목표값 0.0001"), "{r}");
        let v = parse_redefine("{\"issues\": [\"목표값이 잡음보다 작다\", {\"text\": \"단위가 다르다\"}], \"objective\": \"새 목표\", \"eval_note\": \"잡음을 재라\"}").unwrap();
        assert_eq!((v["issues"][1].as_str(), v["objective"].as_str(), v["evalNote"].as_str()), (Some("단위가 다르다"), Some("새 목표"), Some("잡음을 재라")));
        let none = parse_redefine("{\"issues\": [], \"objective\": \"그대로\"}").unwrap();
        assert_eq!(none["issues"].as_array().map(Vec::len), Some(0));
        assert!(parse_redefine("모르겠다").is_none());
    }

    #[test]
    fn answers_are_read() {
        assert_eq!(parse("판단:\n```json\n{\"verdict\": \"unphysical\", \"why\": \"g=8.6은 지구에서 불가능\"}\n```").unwrap(), ("unphysical".into(), "g=8.6은 지구에서 불가능".into()));
        assert_eq!(parse("{\"verdict\":\"no_cause\",\"why\":\"값만 찾음\"} 끝").unwrap().0, "no_cause");
        assert_eq!(parse("{\"verdict\":\"통과\",\"why\":{\"a\":1}}").unwrap().0, "pass");
        // the last object with a verdict wins; text with braces before it does not confuse it
        assert_eq!(parse("식 {x} 와 {\"verdict\":\"pass\",\"why\":\"a}b\"} 그리고 {\"verdict\":\"unphysical\",\"why\":\"c\"}").unwrap().0, "unphysical");
        assert!(parse("verdict: pass").is_none());
        assert!(parse("{\"verdict\":\"maybe\"}").is_none());
    }

    #[test]
    fn prompt_and_cause() {
        let row = json!({ "hypothesis": "h", "mechanism": "m", "basis": "추측", "source": "", "param": "g", "block": true });
        let ef = [("score.py".to_owned(), "print('rmse=1')".to_owned())];
        let ev = EvalInfo { eval: "python score.py", meaning: "낙하 시간 오차", files: &ef, changed: 11 };
        let p = prompt("낙하", "rmse", "작을수록 좋음", "m", 0.3, 0.15, 0.15, &row, &[("params.json".into(), "-  \"g\": 9.81\n+  \"g\": 8.68".into())], None, &ev);
        assert!(p.contains("평가 명령: python score.py") && p.contains("점수의 뜻: 낙하 시간 오차") && p.contains("--- score.py") && p.contains("바뀐 파일 11개 중 1개") && p.contains("score_only") && p.contains("표로 모형에 박아 넣음"), "eval info: {p}");
        assert_eq!(parse("{\"verdict\":\"score_only\",\"why\":\"건수만 셈\"}").unwrap().0, "score_only");
        // a long code diff leaves room for a short data file after it
        let long = "+x\n".repeat(20_000);
        let p2 = prompt("낙하", "rmse", "작을수록 좋음", "m", 0.3, 0.15, 0.15, &row, &[("sim.js".into(), long), ("params.json".into(), "+  \"table\": [1, 2, 3]".into())], None, &ev);
        assert!(p2.contains("\"table\": [1, 2, 3]") && !p2.contains("나머지는 생략"));
        assert_eq!(parse("{\"verdict\":\"점수만 오름\",\"why\":\"x\"}").unwrap().0, "score_only");
        assert!(p.starts_with("<<LABDESK-GOAL-REVIEW>>"), "head");
        assert!(p.contains("+  \"g\": 8.68"), "diff");
        assert!(p.contains("이전 최고 0.3 m → 이번 0.15 m"), "values: {p}");
        assert!(!p.contains("두 번째 판정"), "first look");
        let p2 = prompt("낙하", "rmse", "", "", 1.0, 0.5, 0.5, &row, &[], Some("찾은 원인: 항력"), &EvalInfo::default());
        assert!(p2.contains("두 번째 판정") && p2.contains("(바뀐 파일 없음)"));
        let c = parse_cause("조사했다.\n```cause\n{\"cause\":\"선형 항력\",\"method\":\"하나씩 되돌림\",\"sources\":[\"교과서 p.3\"],\"found\":true}\n```");
        assert_eq!((c["cause"].as_str(), c["sources"].as_str(), c["found"].as_bool()), (Some("선형 항력"), Some("교과서 p.3"), Some(true)));
        assert!(cause_text(&c).contains("찾은 원인: 선형 항력"));
        let none = parse_cause("모르겠다");
        assert_eq!((none["block"].as_bool(), none["found"].as_bool()), (Some(false), Some(false)));
        let m = cause_message("낙하", 3, &row, &["params.json".into()], 0.3, 0.15, "rmse", "이유 없음", "f.md");
        // No literal fence: an echoed message must not look like the agent's cause block.
        assert!(m.contains("목표: 낙하") && m.contains("ego-browser") && !m.contains("```"));
    }
}
