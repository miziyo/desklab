//! Round journal of the goal loop (item 48): one row per improvement round.
//!
//! - The agent writes a `journal` block at the end of each round answer: the hypothesis, the
//!   mechanism (why it should help; always required), the basis of the hypothesis (문헌,
//!   시뮬레이션, 이전 회차 결과, 추측) with its source, the changed parameter, the similar past
//!   round it judged itself, what differs from it, and a one-line reading of the previous round's
//!   result against its mechanism.
//! - labdesk adds what it knows itself and the agent cannot change: changed files, values, the
//!   verdict and the basis of the result (simulation runs, real measurement, calibration, real
//!   experiment).
//! - A missing block or field never stops the loop: the row keeps the changed files and the last
//!   paragraph of the answer, and the next round message says what was missing.
//! - The rows go to the next round messages (item 50: the previous round in full, every older
//!   round as one line with the reason it was dropped, and a list of parameters dropped twice or
//!   more, so the agent repeats neither a hypothesis nor a failed direction), to the cards, to `labdesk-journal.md` in the goal folder (written only by labdesk, outside file
//!   history and the evaluation locks), and at the end to one short project memory that points to
//!   the file.

use serde_json::{Map, Value, json};

use super::cut_chars;

pub(crate) const FILE: &str = "labdesk-journal.md";
/// The reason a dropped round shows in its one line of the round message.
const REASON_MAX: usize = 60;
/// A parameter dropped this many times is listed as a failed direction.
const FAILED_DIRECTION: usize = 2;
const TEXT_MAX: usize = 600;
const TITLE_MAX: usize = 60;
const MEMORY_MAX: usize = 300;
const BLOCK_INFOS: &[&str] = &["journal", "round-journal", "labdesk-journal"];

fn text_of(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Array(a) => a.iter().map(text_of).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", "),
        Value::Object(_) => v.to_string(),
    }
}

fn key_norm(k: &str) -> String {
    k.trim().to_lowercase().chars().filter(|c| !matches!(c, ' ' | '_' | '-' | '"' | '\'')).collect()
}

/// The field names the agent may use for each journal field (normalized: lower case, no spaces,
/// `_` or `-`).
const ALIASES: &[(&str, &[&str])] = &[
    ("hypothesis", &["hypothesis", "가설", "idea"]),
    ("mechanism", &["mechanism", "why", "reason", "rationale", "원리", "작동원리", "이유"]),
    ("basis", &["basis", "evidence", "grade", "근거", "가설근거"]),
    ("source", &["source", "sources", "reference", "references", "citation", "출처"]),
    ("param", &["param", "parameter", "params", "variable", "변수", "바꾼변수"]),
    ("similarTo", &["similarto", "similar", "similarround", "비슷한회차"]),
    ("difference", &["difference", "diff", "different", "differencefrom", "다른점"]),
    ("resultNote", &["resultnote", "previousresult", "lastresult", "결과해석", "지난결과"]),
    ("proposal", &["proposal", "proposalno", "proposalnumber", "제안", "제안번호", "따른제안"]),
];

/// Item 54: the proposal a row followed: "1".."3", "자유", or "" (none in force).
fn proposal_tag(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    let l = t.to_lowercase();
    if l.contains("자유") || l.contains("free") || l.contains("없음") || l == "none" {
        return "자유".into();
    }
    match l.chars().find(|c| c.is_ascii_digit()) {
        Some(d @ '1'..='3') => d.to_string(),
        _ => cut_chars(t, 20),
    }
}

/// "2차 제안 1번", "자유 (제안 밖)" or "".
pub(crate) fn proposal_shown(row: &Value) -> String {
    match row["proposal"].as_str().unwrap_or("") {
        "" => String::new(),
        "자유" => "자유 (제안 밖)".into(),
        p => match row["proposalSet"].as_u64() {
            Some(n) => format!("{n}차 제안 {p}번"),
            None => format!("제안 {p}번"),
        },
    }
}

fn fields(body: &str) -> Option<Map<String, Value>> {
    if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(body.trim()) {
        return Some(m);
    }
    // `key: value` lines (YAML-like) when the block is not JSON.
    let mut m = Map::new();
    for line in body.lines() {
        let l = line.trim().trim_start_matches("- ");
        if let Some((k, v)) = l.split_once(':') {
            if !k.trim().is_empty() && k.chars().count() <= 30 {
                m.insert(k.trim().to_owned(), Value::String(v.trim().trim_matches('"').to_owned()));
            }
        }
    }
    (!m.is_empty()).then_some(m)
}

/// The last `journal` block of an answer (its body), or None.
fn block(answer: &str) -> Option<String> {
    blocks(answer).pop()
}

/// Every `journal` block of an answer (their bodies), in order.
fn blocks(answer: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut cur: Option<String> = None;
    for line in answer.lines() {
        let t = line.trim();
        match cur.as_mut() {
            None => {
                if let Some(info) = t.strip_prefix("```") {
                    if BLOCK_INFOS.contains(&info.trim().to_lowercase().as_str()) {
                        cur = Some(String::new());
                    }
                }
            }
            Some(body) => {
                if t.starts_with("```") {
                    // The example from the round message (quoted or echoed) is not the agent's block.
                    let b = cur.take().unwrap_or_default();
                    if !b.contains(EXAMPLE_HYPOTHESIS) {
                        found.push(b);
                    }
                } else {
                    body.push_str(line);
                    body.push('\n');
                }
            }
        }
    }
    // An unclosed block still counts: the answer ended inside it.
    if let Some(b) = cur.filter(|b| !b.contains(EXAMPLE_HYPOTHESIS)) {
        found.push(b);
    }
    found
}

/// One of the four bases, or the agent's own word when it is none of them.
pub(crate) fn basis(raw: &str) -> String {
    let l = raw.trim().to_lowercase();
    if l.is_empty() {
        return String::new();
    }
    let has = |ws: &[&str]| ws.iter().any(|w| l.contains(w));
    if has(&["문헌", "논문", "설명서", "literature", "paper", "manual", "datasheet", "reference"]) {
        "문헌".into()
    } else if has(&["시뮬", "simulat"]) {
        "시뮬레이션".into()
    } else if has(&["이전", "지난", "previous", "prior", "round", "회차", "측정", "measure", "result", "결과"]) {
        "이전 회차 결과".into()
    } else if has(&["추측", "가정", "guess", "intuition", "hunch", "speculat"]) {
        "추측".into()
    } else {
        cut_chars(raw.trim(), 30)
    }
}

fn no_similar(t: &str) -> bool {
    let l = t.trim().to_lowercase();
    l.is_empty() || ["없음", "없다", "none", "no", "-", "null", "n/a", "0"].contains(&l.as_str())
}

/// Last paragraph of an answer outside code blocks: kept when the journal block is missing.
fn last_paragraph(answer: &str) -> String {
    let mut paras: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_code = false;
    for line in answer.lines() {
        if line.trim().starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            continue;
        }
        if line.trim().is_empty() {
            if !cur.trim().is_empty() {
                paras.push(std::mem::take(&mut cur));
            }
            cur.clear();
        } else {
            cur.push_str(line.trim());
            cur.push(' ');
        }
    }
    if !cur.trim().is_empty() {
        paras.push(cur);
    }
    paras.last().map(|p| cut_chars(p.trim(), 300)).unwrap_or_default()
}

/// What the agent's answer says about its round: the fields, and which ones are missing.
pub(crate) fn parse(answer: &str) -> Value {
    row_of(block(answer).and_then(|b| fields(&b)), answer)
}

/// Item 51: the journal blocks of a candidate round. Each block names its candidate with
/// `candidate` ("c1", "1", "후보 2", "main"); the name is None when it names none.
pub(crate) fn parse_cands(answer: &str) -> Vec<(Option<String>, Value)> {
    blocks(answer)
        .iter()
        .filter_map(|b| fields(b))
        .map(|m| {
            let name = m.iter().find(|(k, _)| matches!(key_norm(k).as_str(), "candidate" | "cand" | "후보" | "candidateid")).and_then(|(_, v)| cand_name(&text_of(v)));
            (name, row_of(Some(m), answer))
        })
        .collect()
}

/// "c1".."c9" or "main" from what an agent wrote ("후보 2", "C2", "2", "candidate 3", "main").
pub(crate) fn cand_name(t: &str) -> Option<String> {
    let l = t.trim().to_lowercase();
    if l.contains("main") || l.contains("직접") {
        return Some("main".into());
    }
    let d: String = l.chars().filter(|c| c.is_ascii_digit()).collect();
    match d.parse::<u32>() {
        Ok(n) if (1..=9).contains(&n) => Some(format!("c{n}")),
        _ => None,
    }
}

/// "후보 2 " for a candidate row (item 51), "" for a one-candidate round.
pub(crate) fn cand_label(row: &Value) -> String {
    match row["cand"].as_str() {
        Some("main") => "직접 고친 후보 ".into(),
        Some(c) if c.starts_with('c') => format!("후보 {} ", &c[1..]),
        _ => String::new(),
    }
}

fn row_of(found: Option<Map<String, Value>>, answer: &str) -> Value {
    let mut out = Map::new();
    for (name, _) in ALIASES {
        out.insert((*name).into(), json!(""));
    }
    let mut missing: Vec<&str> = Vec::new();
    match found {
        Some(m) => {
            for (k, v) in &m {
                let nk = key_norm(k);
                if let Some((name, _)) = ALIASES.iter().find(|(_, al)| al.contains(&nk.as_str())) {
                    if out[*name] == "" {
                        out.insert((*name).into(), json!(cut_chars(&text_of(v), TEXT_MAX)));
                    }
                }
            }
            let b = basis(out["basis"].as_str().unwrap_or(""));
            out.insert("basis".into(), json!(b));
            let pr = proposal_tag(out["proposal"].as_str().unwrap_or(""));
            out.insert("proposal".into(), json!(pr));
            if no_similar(out["similarTo"].as_str().unwrap_or("")) {
                out.insert("similarTo".into(), json!(""));
            }
            let get = |k: &str| out[k].as_str().unwrap_or("").to_owned();
            let (hyp, mech, bas, src, sim, diff) = (get("hypothesis"), get("mechanism"), get("basis"), get("source"), get("similarTo"), get("difference"));
            if hyp.is_empty() {
                missing.push("hypothesis");
            }
            if mech.is_empty() {
                missing.push("mechanism");
            }
            if bas.is_empty() {
                missing.push("basis");
            }
            let state = source_state(&bas, &src);
            if state == "none" {
                missing.push("source");
            }
            out.insert("sourceState".into(), json!(state));
            if !sim.is_empty() && diff.is_empty() {
                missing.push("difference");
            }
            out.insert("block".into(), json!(true));
        }
        None => {
            missing.push("block");
            out.insert("block".into(), json!(false));
            out.insert("sourceState".into(), json!(""));
            out.insert("fallback".into(), json!(last_paragraph(answer)));
        }
    }
    out.insert("missing".into(), json!(missing));
    Value::Object(out)
}

/// found | notfound | none for a literature basis, "" for the others.
pub(crate) fn source_state(basis: &str, source: &str) -> &'static str {
    if basis != "문헌" {
        return "";
    }
    let l = source.trim().to_lowercase();
    if l.is_empty() || ["없음", "-", "none", "null"].contains(&l.as_str()) {
        "none"
    } else if l.starts_with("못 찾") || l.starts_with("못찾") || l.contains("찾지 못") || l.contains("not found") || l.contains("couldn't find") || l.contains("could not find") {
        "notfound"
    } else {
        "found"
    }
}

/// The parameter names of a `param` field: agents often list several ("g, c", "v0 및 b").
fn param_names(p: &str) -> Vec<String> {
    param_words(p).into_iter().map(|w| w.to_lowercase()).collect()
}

/// The same words as `param_names`, as the agent wrote them (for showing).
fn param_words(p: &str) -> Vec<String> {
    p.split(|c: char| matches!(c, ',' | ';' | '/' | '|' | '+' | '&' | '、') || c.is_whitespace())
        .map(|w| w.trim().trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '`' | '"' | '\'')).to_owned())
        .filter(|w| !w.is_empty() && !["and", "및", "와", "과", "그리고"].contains(&w.to_lowercase().as_str()))
        .collect()
}

/// Earlier reverted rows that changed one of the same parameters: the agent should have named
/// one as similar. Marks the row (missing "similar", `sameParamAs`, `sameParams`) when it named
/// none. Kept rows and calibrations are not failed hypotheses.
///
/// Also re-tuning: when every parameter of the round was already changed by kept rounds, the
/// round only moves values again. A small change of such a parameter that moves the result a lot
/// is a warning sign, so the row is marked (`retuneOf`, `retuneParams`) and, without a
/// `difference`, missing "retune".
pub(crate) fn check_similar(rows: &[Value], row: &mut Value) {
    let mine = param_names(row["param"].as_str().unwrap_or(""));
    if mine.is_empty() {
        return;
    }
    // Sibling candidates of the same round (item 51) are not earlier rounds.
    let round = row["round"].as_u64();
    let rows: Vec<&Value> = rows.iter().filter(|r| r["round"].as_u64() != round || round.is_none()).collect();
    let kept: Vec<&Value> = rows.iter().copied().filter(|r| r["verdict"] == "keep").collect();
    let kept_names: Vec<String> = kept.iter().flat_map(|r| param_names(r["param"].as_str().unwrap_or(""))).collect();
    if mine.iter().all(|n| kept_names.contains(n)) {
        let rounds: Vec<u64> = kept
            .iter()
            .filter(|r| param_names(r["param"].as_str().unwrap_or("")).iter().any(|n| mine.contains(n)))
            .filter_map(|r| r["round"].as_u64())
            .collect();
        row["retuneOf"] = json!(rounds);
        row["retuneParams"] = json!(mine);
        if row["difference"].as_str().unwrap_or("").trim().is_empty() {
            if let Some(m) = row["missing"].as_array_mut() {
                m.push(json!("retune"));
            }
        }
    }
    if !row["similarTo"].as_str().unwrap_or("").is_empty() {
        return;
    }
    let mut rounds: Vec<u64> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for r in rows.iter().filter(|r| !matches!(r["verdict"].as_str(), Some("keep" | "calib" | "notreviewed" | "passed" | "uninvestigated" | "noreview")) && r["noChange"] != true) {
        let shared: Vec<String> = param_names(r["param"].as_str().unwrap_or("")).into_iter().filter(|n| mine.contains(n)).collect();
        if !shared.is_empty() {
            rounds.extend(r["round"].as_u64());
            for n in shared {
                if !names.contains(&n) {
                    names.push(n);
                }
            }
        }
    }
    if !rounds.is_empty() {
        row["sameParamAs"] = json!(rounds);
        row["sameParams"] = json!(names);
        if let Some(m) = row["missing"].as_array_mut() {
            m.push(json!("similar"));
        }
    }
}

/// The result basis labdesk gives a round judged by the evaluation command.
pub(crate) fn eval_basis(runs: usize) -> String {
    format!("시뮬레이션/계산 (평가 {runs}회)")
}

/// The verdict word in rows, cards and the file.
pub(crate) fn verdict_word(row: &Value) -> &'static str {
    if row["noChange"] == true {
        return "변경 없음";
    }
    match row["verdict"].as_str().unwrap_or("") {
        "keep" => "채택",
        "calib" => "보정",
        "unphysical" => "물리적으로 틀림, 되돌림",
        "nocause" => "원인 미확인, 되돌림",
        "scoreonly" => "점수만 오름 (목표의 결과는 그대로), 되돌림",
        "nodiff" => "차이 없음, 되돌림",
        "notreviewed" => "점수 오름, 다른 후보 채택 (검토 안 함)",
        "passed" => "원인 검토 통과, 다른 후보 채택",
        "uninvestigated" => "원인 미확인 (조사 안 함), 다른 후보 채택",
        "unconfirmed" => "다시 재니 개선 사라짐, 되돌림",
        "noreview" => "점수 오름, 원인 검토를 받지 못해 보류",
        "badlock" => "평가 파일을 고쳐 제외",
        "evalfail" => "평가 실패, 되돌림",
        "checkfail" => "물리 검사 실패, 되돌림 (파일 보관)",
        "limit" => "설계 제약 어김, 되돌림 (파일 보관)",
        _ => "되돌림",
    }
}

/// Four significant digits (a fixed number of decimals hid small values: 0.00028 became 0.0003).
fn sig(v: f64) -> String {
    if !v.is_finite() {
        return v.to_string();
    }
    let decimals = if v == 0.0 { 0 } else { (3 - v.abs().log10().floor() as i32).clamp(0, 15) as usize };
    let s = format!("{:.*}", decimals, v);
    // Only trailing decimal zeros go (an integer like 12340 keeps its zeros).
    let s = if decimals > 0 { s.trim_end_matches('0').trim_end_matches('.') } else { s.as_str() };
    if s == "-0" { "0".into() } else { s.to_owned() }
}

fn title(row: &Value) -> String {
    let h = row["hypothesis"].as_str().unwrap_or("");
    let t = if !h.is_empty() {
        h.to_owned()
    } else if row["noChange"] == true {
        "변경 없음".into()
    } else {
        let f = row["fallback"].as_str().unwrap_or("");
        if f.is_empty() { "가설 미기재".into() } else { format!("(형식 없음) {f}") }
    };
    cut_chars(&t, TITLE_MAX)
}

fn basis_shown(row: &Value) -> String {
    let b = row["basis"].as_str().unwrap_or("");
    if b.is_empty() {
        return "미기재".into();
    }
    let src = row["source"].as_str().unwrap_or("");
    if b != "문헌" {
        // The agent often puts its own calculation or reasoning here: worth showing.
        return if src.is_empty() { b.to_owned() } else { format!("{b} ({})", cut_chars(src, 80)) };
    }
    match row["sourceState"].as_str().unwrap_or("") {
        "found" => format!("문헌 ({})", cut_chars(src, 80)),
        "notfound" => format!("문헌 (출처 {})", cut_chars(src, 80)),
        _ => "문헌 (출처 미기재)".into(),
    }
}

fn outcome(row: &Value) -> String {
    let w = verdict_word(row);
    let gain = row["gain"].as_f64();
    match (row["verdict"].as_str(), gain) {
        (Some("keep"), Some(g)) => format!("{w} {}{}", if g >= 0.0 { "+" } else { "" }, sig(g)),
        (Some("calib"), _) => w.to_owned(),
        (_, Some(g)) if row["noChange"] != true => format!("{w} ({}{})", if g >= 0.0 { "+" } else { "" }, sig(g)),
        _ => w.to_owned(),
    }
}

/// A round that changed something and was not kept: a failed hypothesis.
fn dropped(row: &Value) -> bool {
    // A candidate that gained but lost to a better one (item 51) is not a failed direction.
    row["noChange"] != true && !matches!(row["verdict"].as_str(), Some("keep" | "calib" | "notreviewed" | "passed" | "uninvestigated" | "noreview"))
}

/// What kind of failure, for the failed-direction list.
fn drop_kind(row: &Value) -> &'static str {
    match row["verdict"].as_str().unwrap_or("") {
        "unphysical" => "물리적으로 틀림",
        "nocause" => "원인 미확인",
        "scoreonly" => "점수만 오름",
        "nodiff" => "차이 없음",
        "badlock" => "평가 파일 고침",
        "checkfail" => "물리 검사 실패",
        "limit" => "설계 제약 어김",
        _ => "개선 없음",
    }
}

/// Why a dropped round was dropped: the review for unphysical or unexplained gains, otherwise
/// the agent's own reading of that result (written in the next round; `record_round` stores it on
/// the round it reads).
fn drop_reason(row: &Value) -> String {
    let why = row["review"]["why"].as_str().unwrap_or("");
    if matches!(row["verdict"].as_str(), Some("unphysical" | "nocause" | "scoreonly" | "checkfail" | "limit")) && !why.is_empty() {
        return cut_chars(why, REASON_MAX);
    }
    cut_chars(row["resultNote"].as_str().unwrap_or(""), REASON_MAX)
}

/// One line of an older round: number, parameter, hypothesis, verdict with the value, and for a
/// dropped round the reason.
fn short_line(row: &Value) -> String {
    let r = row["round"].as_u64().unwrap_or(0);
    let param = row["param"].as_str().unwrap_or("");
    let mut t = format!("{r}회차 {}{}{} → {}", cand_label(row), if param.is_empty() { String::new() } else { format!("[{param}] ") }, title(row), outcome(row));
    if let Some(v) = row["value"].as_f64() {
        if row["noChange"] != true {
            t.push_str(&format!(" = {}", sig(v)));
        }
    }
    if row.get("retuneOf").is_some() {
        t.push_str(" · 값 재조정");
    }
    let pr = proposal_shown(row);
    if !pr.is_empty() {
        t.push_str(&format!(" · {pr}"));
    }
    if dropped(row) {
        let why = drop_reason(row);
        if !why.is_empty() {
            t.push_str(&format!(" · 이유: {why}"));
        }
    }
    t
}

/// The previous round in full.
fn full_block(row: &Value) -> String {
    let n = row["round"].as_u64().unwrap_or(0);
    let mut t = format!("바로 앞 {n}회차 {}(전체):\n", cand_label(row));
    let mut line = |label: &str, v: &str| {
        if !v.trim().is_empty() {
            t.push_str(&format!("  - {label}: {}\n", v.trim()));
        }
    };
    let h = row["hypothesis"].as_str().unwrap_or("");
    line("가설", &if h.is_empty() { title(row) } else { h.to_owned() });
    line("작동 원리", row["mechanism"].as_str().unwrap_or(""));
    line("근거", &basis_shown(row));
    line("바꾼 변수", row["param"].as_str().unwrap_or(""));
    line("따른 제안", &proposal_shown(row));
    line("비슷한 회차", row["similarTo"].as_str().unwrap_or(""));
    line("다른 점", row["difference"].as_str().unwrap_or(""));
    let vals = match (row["before"].as_f64(), row["value"].as_f64()) {
        (Some(b), Some(v)) if row["noChange"] != true => format!(" ({} → {})", sig(b), sig(v)),
        _ => String::new(),
    };
    line("결과", &format!("{}{vals}", outcome(row)));
    if row.get("retuneOf").is_some() {
        line("표시", "값 재조정");
    }
    let gate = matches!(row["verdict"].as_str(), Some("checkfail" | "limit"));
    line(if gate { "검사" } else { "원인 검토" }, row["review"]["why"].as_str().unwrap_or(""));
    line("보관한 파일", row["putAside"].as_str().unwrap_or(""));
    for x in row["extra"].as_array().into_iter().flatten() {
        line("참고", x.as_str().unwrap_or(""));
    }
    line("결과 해석", row["resultNote"].as_str().unwrap_or(""));
    // Thread 2026-12-17: the solver's error lines of a failed evaluation, as labdesk cut them.
    if let Some(log) = row["evalLog"].as_str().filter(|l| !l.trim().is_empty()) {
        t.push_str("  - 평가 로그 요약 (labdesk가 뽑은 오류 줄과 마지막 줄):\n");
        for l in log.lines() {
            t.push_str(&format!("    {l}\n"));
        }
    }
    t
}

/// Parameters dropped `FAILED_DIRECTION` times or more, with the rounds and kinds.
fn failed_directions(rows: &[Value]) -> Vec<String> {
    // (matching name, name as first written, rounds with kinds)
    let mut by: Vec<(String, String, Vec<(u64, &'static str)>)> = Vec::new();
    for r in rows.iter().filter(|r| dropped(r)) {
        for w in param_words(r["param"].as_str().unwrap_or("")) {
            let n = w.to_lowercase();
            let hit = (r["round"].as_u64().unwrap_or(0), drop_kind(r));
            match by.iter_mut().find(|(k, _, _)| *k == n) {
                Some((_, _, v)) => v.push(hit),
                None => by.push((n, w, vec![hit])),
            }
        }
    }
    by.into_iter()
        .filter(|(_, _, v)| v.len() >= FAILED_DIRECTION)
        .map(|(_, k, v)| format!("{k}: {}번 버림 ({})", v.len(), v.iter().map(|(r, w)| format!("{r}회차 {w}")).collect::<Vec<_>>().join(", ")))
        .collect()
}

const EXAMPLE_HYPOTHESIS: &str = "마찰 계수를 0.3에서 0.2로 낮추면 정지 오차가 준다";
const EXAMPLE: &str = "```journal\n{\"hypothesis\": \"마찰 계수를 0.3에서 0.2로 낮추면 정지 오차가 준다\",\n \"mechanism\": \"정지 직전 쿨롱 마찰이 위치 오차를 남긴다. 마찰이 작으면 그 오차가 준다\",\n \"basis\": \"문헌\", \"source\": \"재료 설명서 p.12: 마찰 계수 0.18~0.22\",\n \"param\": \"friction\", \"similar_to\": \"없음\", \"difference\": \"\",\n \"result_note\": \"지난 회차: 감쇠를 늘려 진동이 줄었다 → mechanism과 맞음\"}\n```";

/// The journal part of a round message: the block rule with an example, the past hypotheses and
/// what was missing last round. `prior`: a journal file from earlier goals in this folder.
pub(crate) fn message(rows: &[Value], round: u64, file: &str, prior: bool) -> String {
    let mut t = String::from(
        "\n일지 규칙 (매 회차):\n\
         1. 답 끝에 journal 코드 블록 하나를 둔다. 후보 회차에서는 후보마다 하나를 둔다.\n\
         2. 블록 내용은 JSON 객체 하나다.\n\
         3. 짧은 문장으로 쓴다. 한 문장에는 한 가지 내용만 쓴다.\n\
         4. 바꾼 것이 없어도 블록을 둔다. 그 이유는 mechanism에 쓴다.\n\
         키:\n\
         - hypothesis: 이번 가설. 한 문장으로 쓴다.\n\
         - mechanism: 왜 나아질지. 물리 원리, 수식, 모형의 성질로 쓴다. 근거가 추측이면 추측이라고 쓴다.\n\
         - basis: 가설 근거. 문헌, 시뮬레이션(따로 돌려 봄), 이전 회차 결과, 추측 중 하나다.\n\
         - source: 문헌이면 문서와 쪽수를 쓴다. 찾았지만 없으면 \"못 찾음: 찾아본 곳\"을 쓴다.\n\
         - param: 바꾼 변수 이름. 바꾼 것이 없으면 빈 문자열이다.\n\
         - similar_to: 아래 지난 가설을 읽고 비슷한 회차 번호를 직접 판단한다. 없으면 \"없음\"이다.\n\
         - difference: 비슷한 회차와 무엇이 다른지 쓴다. 왜 이번에는 될지도 쓴다. 값만 바꾸는 것은 다른 가설이 아니다. \
         다른 변경이 채택되어 조건이 바뀌었으면 그 조건을 쓴다. 채택된 회차의 변수 값만 다시 맞출 때는 새 이유를 쓴다. \
         그 변수가 민감한지도 쓴다. 민감한 변수는 작은 값 변화로 결과가 크게 바뀐다.\n\
         - result_note: 지난 회차 하나의 결과가 그 회차의 mechanism과 맞는지 한 줄로 쓴다. 결과는 labdesk가 잰 값이다. \
         이번 회차의 결과는 쓰지 않는다. 이번 결과는 labdesk가 잰다.\n예:\n",
    );
    t.push_str(EXAMPLE);
    t.push('\n');
    if prior && round == 1 {
        t.push_str(&format!("\n이 폴더에는 지난 목표의 일지가 있다: {file}\n먼저 이 일지를 읽는다. 이미 해 본 가설과 그 결과를 확인한다.\n"));
    }
    if rows.is_empty() {
        return t;
    }
    t.push_str("\n지난 가설 (결과는 labdesk가 잰 값):\n");
    let last = &rows[rows.len() - 1];
    // The previous round in full; with candidates (item 51) only its kept one (else the one that
    // gained most), the others as lines with their reasons (details are in the file).
    let last_round = last["round"].as_u64();
    let split = rows.iter().position(|r| r["round"].as_u64() == last_round).unwrap_or(rows.len() - 1);
    let recent = &rows[split..];
    let gain = |r: &Value| if r["noChange"] == true { f64::NEG_INFINITY } else { r["gain"].as_f64().unwrap_or(f64::NEG_INFINITY) };
    let main = recent
        .iter()
        .position(|r| r["verdict"] == "keep")
        .or_else(|| (0..recent.len()).max_by(|a, b| gain(&recent[*a]).total_cmp(&gain(&recent[*b]))))
        .unwrap_or(recent.len() - 1);
    for r in &rows[..split] {
        t.push_str(&format!("- {}\n", short_line(r)));
    }
    for (k, r) in recent.iter().enumerate() {
        if k != main {
            t.push_str(&format!("- {}\n", short_line(r)));
        }
    }
    t.push_str(&full_block(&recent[main]));
    let failed = failed_directions(rows);
    if !failed.is_empty() {
        t.push_str("여러 번 버린 방향 (종류를 보고 판단한다. 물리적으로 틀린 방향은 피한다. 개선이 없던 방향은 다른 방법으로만 다시 시도한다):\n");
        for f in failed {
            t.push_str(&format!("- {f}\n"));
        }
    }
    t.push_str(&format!("전체 일지: {file}\n지난 회차의 자세한 내용(작동 원리, 근거, 다른 점)은 이 파일에 있다. 비슷한 회차를 판단할 때는 이 파일을 읽는다.\n"));
    let n = last["round"].as_u64().unwrap_or(0);
    for m in last["missing"].as_array().into_iter().flatten().filter_map(|m| m.as_str()) {
        let line = match m {
            "block" => format!("지난 {n}회차 답에 journal 블록이 없었다. 이번에는 journal 블록을 둔다."),
            "hypothesis" => format!("지난 {n}회차 journal에 hypothesis가 없었다."),
            "mechanism" => format!("지난 {n}회차 journal에 mechanism이 없었다. mechanism에 왜 나아질지 쓴다."),
            "basis" => format!("지난 {n}회차 journal에 basis가 없었다."),
            "source" => format!("지난 {n}회차는 문헌 근거인데 source가 없었다. 찾았으면 출처를 쓴다. 못 찾았으면 \"못 찾음: 찾아본 곳\"을 쓴다."),
            "difference" => format!("지난 {n}회차는 similar_to를 적었지만 difference가 없었다."),
            "retune" => {
                let of: Vec<String> = last["retuneOf"].as_array().into_iter().flatten().filter_map(|x| x.as_u64()).map(|x| format!("{x}회차")).collect();
                let names: Vec<&str> = last["retuneParams"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
                format!(
                    "지난 {n}회차는 채택된 {}에서 이미 바꾼 변수({})의 값만 다시 맞췄는데 difference가 없었다. 새 이유를 쓴다. 그 변수가 민감한지도 쓴다. 민감한 변수는 작은 값 변화로 결과가 크게 바뀐다.",
                    of.join(", "),
                    names.join(", ")
                )
            }
            "similar" => {
                let same: Vec<String> = last["sameParamAs"].as_array().into_iter().flatten().filter_map(|x| x.as_u64()).map(|x| format!("{x}회차")).collect();
                let names: Vec<&str> = last["sameParams"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
                let names = if names.is_empty() { last["param"].as_str().unwrap_or("").to_owned() } else { names.join(", ") };
                format!("지난 {n}회차는 되돌린 {}와 같은 변수({names})를 바꿨는데 similar_to가 없었다. 비슷한 가설인지 직접 판단한다.", same.join(", "))
            }
            _ => continue,
        };
        t.push_str(&line);
        t.push('\n');
    }
    if last["resultNote"].as_str().unwrap_or("").is_empty() && last["noChange"] != true {
        t.push_str(&format!("이번 블록의 result_note에 지난 {n}회차 결과가 그 mechanism과 맞는지 쓴다.\n"));
    }
    t
}

fn md_cell(t: &str) -> String {
    t.replace('\n', " ").replace("<!--", "<!−−")
}

/// This goal's part of `labdesk-journal.md`.
pub(crate) fn markdown(goal_id: &str, objective: &str, head: &str, rows: &[Value], end: &str) -> String {
    let mut t = format!("<!-- labdesk-goal:{goal_id} -->\n## 목표: {}\n\n{}\n\n", md_cell(&cut_chars(objective.lines().next().unwrap_or(""), 200)), md_cell(head));
    if rows.is_empty() {
        t.push_str("(아직 기록한 회차가 없습니다)\n\n");
    }
    let mut last_model = "";
    for r in rows {
        let n = r["round"].as_u64().unwrap_or(0);
        let vals = match (r["before"].as_f64(), r["value"].as_f64()) {
            (Some(b), Some(v)) => format!(" · {} → {}", sig(b), sig(v)),
            _ => String::new(),
        };
        t.push_str(&format!("### {n}회차 {}· {}{vals}\n", cand_label(r), outcome(r)));
        let line = |label: &str, v: &str, t: &mut String| {
            if !v.is_empty() {
                t.push_str(&format!("- {label}: {}\n", md_cell(v)));
            }
        };
        // The file keeps the whole hypothesis; lists and titles are cut.
        let h = r["hypothesis"].as_str().unwrap_or("");
        line("가설", &if h.is_empty() { title(r) } else { h.to_owned() }, &mut t);
        line("작동 원리", r["mechanism"].as_str().unwrap_or(""), &mut t);
        line("가설 근거", &basis_shown(r), &mut t);
        line("바꾼 변수", r["param"].as_str().unwrap_or(""), &mut t);
        // Item 4-39: the model, on the first row and where it changed.
        let model = r["model"].as_str().unwrap_or("");
        if !model.is_empty() && model != last_model {
            line("모델", model, &mut t);
            last_model = model;
        }
        line("따른 제안", &proposal_shown(r), &mut t);
        let files: Vec<String> = r["files"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(str::to_owned)).collect();
        if !files.is_empty() {
            let more = r["fileCount"].as_u64().unwrap_or(files.len() as u64) as usize;
            line("바뀐 파일", &format!("{}{}", files.join(", "), if more > files.len() { format!(" 외 {}개", more - files.len()) } else { String::new() }), &mut t);
        }
        line("결과 근거", r["resultBasis"].as_str().unwrap_or(""), &mut t);
        for x in r["extra"].as_array().into_iter().flatten() {
            line("더함", x.as_str().unwrap_or(""), &mut t);
        }
        if let Some(of) = r["retuneOf"].as_array() {
            let rounds: Vec<String> = of.iter().filter_map(|x| x.as_u64()).map(|x| format!("{x}회차")).collect();
            let names: Vec<&str> = r["retuneParams"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
            line("값 재조정", &format!("{}에 채택된 변수({})의 값만 다시 맞춤", rounds.join(", "), names.join(", ")), &mut t);
        }
        let sim = r["similarTo"].as_str().unwrap_or("");
        if !sim.is_empty() {
            line("비슷한 회차", &format!("{sim} · 다른 점: {}", r["difference"].as_str().unwrap_or("(미기재)")), &mut t);
        }
        if r["review"].is_object() {
            let v = r["review"]["verdict"].as_str().unwrap_or("");
            let word = match v {
                "pass" => "통과",
                "unphysical" => "물리적으로 틀림",
                "score_only" => "점수만 오름",
                "no_cause" => "원인 없음",
                _ => "판정 없음",
            };
            let model = r["review"]["model"].as_str().unwrap_or("");
            line(
                "원인 검토",
                &format!("{word}{}{} — {}", if model.is_empty() { String::new() } else { format!(" ({model})") }, if r["review"]["investigated"] == true { ", 원인 조사 뒤" } else { "" }, r["review"]["why"].as_str().unwrap_or("")),
                &mut t,
            );
        }
        if r["cause"].is_object() {
            let c = &r["cause"];
            line("원인 조사", &format!("{} · 방법: {} · 자료: {}", c["cause"].as_str().unwrap_or(""), c["method"].as_str().unwrap_or(""), c["sources"].as_str().unwrap_or("")), &mut t);
        }
        line("결과 해석 (다음 회차에 에이전트가 씀)", r["resultNote"].as_str().unwrap_or(""), &mut t);
        let missing: Vec<&str> = r["missing"].as_array().into_iter().flatten().filter_map(|m| m.as_str()).collect();
        if !missing.is_empty() {
            line("빠진 것", &missing.iter().map(|m| missing_word(m)).collect::<Vec<_>>().join(", "), &mut t);
        }
        t.push('\n');
    }
    if !end.is_empty() {
        t.push_str(&format!("**끝:** {}\n\n", md_cell(end)));
    }
    t.push_str(&format!("<!-- /labdesk-goal:{goal_id} -->\n"));
    t
}

pub(crate) fn missing_word(m: &str) -> &'static str {
    match m {
        "block" => "일지 블록",
        "hypothesis" => "가설",
        "mechanism" => "작동 원리",
        "basis" => "가설 근거",
        "source" => "출처",
        "difference" => "다른 점",
        "similar" => "비슷한 회차 판단",
        "retune" => "값 재조정 이유",
        _ => "기타",
    }
}

/// The file with this goal's part put in place (or added at the end).
pub(crate) fn merge_file(existing: &str, goal_id: &str, section: &str) -> String {
    let start = format!("<!-- labdesk-goal:{goal_id} -->");
    let end = format!("<!-- /labdesk-goal:{goal_id} -->");
    if let (Some(a), Some(b)) = (existing.find(&start), existing.find(&end)) {
        if b > a {
            let tail = &existing[b + end.len()..];
            let tail = tail.strip_prefix('\n').unwrap_or(tail);
            return format!("{}{}{}", &existing[..a], section, tail);
        }
    }
    let mut t = if existing.trim().is_empty() {
        "# labdesk 목표 순환 일지\n\nlabdesk가 쓰는 파일입니다. 고치지 마세요. 목표마다 회차별 가설, 작동 원리, 근거, 결과가 있습니다.\n\n".to_owned()
    } else {
        let mut e = existing.to_owned();
        if !e.ends_with('\n') {
            e.push('\n');
        }
        e.push('\n');
        e
    };
    t.push_str(section);
    t
}

/// The one project memory a finished goal leaves: the kept hypotheses with the biggest gains,
/// how many were reverted, and where the whole journal is. None when no round was recorded.
pub(crate) fn memory_text(objective: &str, rounds: u64, rows: &[Value], file: &str) -> Option<String> {
    if rows.is_empty() {
        return None;
    }
    let mut kept: Vec<&Value> = rows.iter().filter(|r| r["verdict"] == "keep").collect();
    kept.sort_by(|a, b| b["gain"].as_f64().unwrap_or(0.0).total_cmp(&a["gain"].as_f64().unwrap_or(0.0)));
    let reverted = rows.iter().filter(|r| !matches!(r["verdict"].as_str(), Some("keep" | "calib" | "notreviewed" | "passed" | "uninvestigated" | "noreview")) && r["noChange"] != true).count();
    let head = format!("목표 순환 「{}」 ({rounds}회차)", short(objective.lines().next().unwrap_or("").trim(), 40));
    let rejected = rows.iter().filter(|r| matches!(r["verdict"].as_str(), Some("unphysical" | "nocause" | "scoreonly"))).count();
    let tail = if rejected > 0 {
        format!("되돌림 {reverted}개 (원인 검토 탈락 {rejected}개). 전체 가설과 이유: {file}")
    } else {
        format!("되돌림 {reverted}개. 전체 가설과 이유: {file}")
    };
    for take in (0..=kept.len().min(3)).rev() {
        let body = if take == 0 {
            "채택 없음".to_owned()
        } else {
            let items: Vec<String> = kept[..take].iter().map(|r| format!("{} (+{})", short(&title(r), 40), sig(r["gain"].as_f64().unwrap_or(0.0)))).collect();
            format!("채택: {}", items.join("; "))
        };
        let t = format!("{head}: {body}. {tail}");
        if t.chars().count() <= MEMORY_MAX || take == 0 {
            return Some(t);
        }
    }
    None
}

fn short(t: &str, n: usize) -> String {
    if t.chars().count() <= n { t.to_owned() } else { format!("{}…", t.chars().take(n).collect::<String>().trim_end()) }
}

/// Paths of goal journals named in a memory text (kept through dreaming merges).
pub(crate) fn journal_paths(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '`' | '"' | '\'' | '「' | '」' | ',' | ';'))
        .map(|w| w.trim_end_matches(['.', ':']))
        .filter(|w| w.ends_with(FILE))
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(round: u64, a: &str, verdict: &str, gain: f64) -> Value {
        let mut r = parse(a);
        r["round"] = json!(round);
        r["verdict"] = json!(verdict);
        r["gain"] = json!(gain);
        r
    }

    #[test]
    fn parses_loose_blocks() {
        let a = "고쳤다.\n```journal\n{\"hypothesis\":\"h\",\"Mechanism\":\"m\",\"basis\":\"literature (paper)\",\"source\":{\"doc\":\"d\",\"page\":3},\"param\":\"friction\",\"similar_to\":\"none\"}\n```";
        let p = parse(a);
        assert_eq!(p["hypothesis"], "h");
        assert_eq!(p["mechanism"], "m");
        assert_eq!(p["basis"], "문헌");
        assert_eq!(p["sourceState"], "found");
        assert!(p["source"].as_str().unwrap().contains("\"page\":3"));
        assert_eq!(p["similarTo"], "");
        assert_eq!(p["missing"], json!([]));
        // key: value lines, an unclosed block, Korean keys
        let p = parse("```journal\n가설: 감쇠를 늘림\n작동 원리: 진동 에너지가 준다\n근거: 추측\n");
        assert_eq!((p["hypothesis"].as_str(), p["mechanism"].as_str(), p["basis"].as_str()), (Some("감쇠를 늘림"), Some("진동 에너지가 준다"), Some("추측")));
        // missing fields
        let p = parse("```journal\n{\"hypothesis\":\"h\",\"basis\":\"문헌\",\"similar_to\":\"3\"}\n```");
        assert_eq!(p["missing"], json!(["mechanism", "source", "difference"]));
        // the example from the round message (echoed or quoted) does not count
        let echoed = format!("echo: {}\n\nstep 3 done", message(&[], 2, "f.md", false));
        assert_eq!(parse(&echoed)["missing"], json!(["block"]));
        let both = format!("{}\n```journal\n{{\"hypothesis\":\"mine\",\"mechanism\":\"m\",\"basis\":\"추측\"}}\n```", message(&[], 2, "f.md", false));
        assert_eq!(parse(&both)["hypothesis"], "mine");
        // no block: the last paragraph stays
        let p = parse("첫 문단\n\n```py\nx=1\n```\n\n마지막 문단: gain을 줄였다");
        assert_eq!(p["missing"], json!(["block"]));
        assert_eq!(p["fallback"], "마지막 문단: gain을 줄였다");
    }

    #[test]
    fn values_keep_four_significant_digits() {
        assert_eq!(sig(0.00028), "0.00028");
        assert_eq!(sig(0.0002799999999999999), "0.00028");
        assert_eq!(sig(0.0000512345), "0.00005123");
        assert_eq!(sig(1e-19), "0");
        assert_eq!(sig(-1e-19), "0");
        assert_eq!(sig(12345.6), "12346");
        assert_eq!(sig(12340.0), "12340");
        assert_eq!(sig(0.15), "0.15");
        assert_eq!(sig(-2.5), "-2.5");
        assert_eq!(sig(0.0), "0");
    }

    #[test]
    fn proposal_key() {
        let p = parse("```journal\n{\"hypothesis\":\"h\",\"mechanism\":\"m\",\"basis\":\"추측\",\"제안\":\"제안 2\"}\n```");
        assert_eq!(p["proposal"].as_str(), Some("2"));
        let free = parse("```journal\n{\"hypothesis\":\"h\",\"mechanism\":\"m\",\"basis\":\"추측\",\"proposal\":\"free\"}\n```");
        assert_eq!(free["proposal"].as_str(), Some("자유"));
        assert_eq!(parse("```journal\n{\"hypothesis\":\"h\"}\n```")["proposal"].as_str(), Some(""));
        let mut r = p.clone();
        r["round"] = json!(5);
        r["proposalSet"] = json!(2);
        assert_eq!(proposal_shown(&r), "2차 제안 2번");
        assert!(short_line(&r).contains("· 2차 제안 2번") && full_block(&r).contains("따른 제안: 2차 제안 2번"));
        assert!(markdown("g", "o", "h", &[r], "").contains("- 따른 제안: 2차 제안 2번"));
        assert_eq!(proposal_shown(&free), "자유 (제안 밖)");
    }

    #[test]
    fn bases_and_sources() {
        assert_eq!(basis("Simulation run"), "시뮬레이션");
        assert_eq!(basis("이전 회차 결과"), "이전 회차 결과");
        assert_eq!(basis("previous round"), "이전 회차 결과");
        assert_eq!(basis("추측"), "추측");
        assert_eq!(basis("직감"), "직감");
        assert_eq!(source_state("문헌", "못 찾음: 설명서 3~5장"), "notfound");
        assert_eq!(source_state("문헌", "not found in the manual"), "notfound");
        assert_eq!(source_state("문헌", ""), "none");
        assert_eq!(source_state("문헌", "p.12"), "found");
        assert_eq!(source_state("추측", ""), "");
    }

    #[test]
    fn same_parameter_needs_a_judgement() {
        let rows = vec![row(1, "```journal\n{\"hypothesis\":\"a\",\"mechanism\":\"m\",\"basis\":\"추측\",\"param\":\"Friction\"}\n```", "unsure", -0.1)];
        let mut r = row(2, "```journal\n{\"hypothesis\":\"b\",\"mechanism\":\"m\",\"basis\":\"추측\",\"param\":\"friction\",\"similar_to\":\"없음\"}\n```", "keep", 0.2);
        check_similar(&rows, &mut r);
        assert_eq!(r["sameParamAs"], json!([1]));
        assert!(r["missing"].as_array().unwrap().contains(&json!("similar")));
        let mut r = row(2, "```journal\n{\"hypothesis\":\"b\",\"mechanism\":\"m\",\"basis\":\"추측\",\"param\":\"friction\",\"similar_to\":\"1\",\"difference\":\"감쇠가 바뀜\"}\n```", "keep", 0.2);
        check_similar(&rows, &mut r);
        assert!(r.get("sameParamAs").is_none());
        // several names in one field: one shared name is enough
        let rows2 = vec![row(1, "```journal\n{\"hypothesis\":\"a\",\"mechanism\":\"m\",\"basis\":\"추측\",\"param\":\"c\"}\n```", "unsure", -0.1)];
        let mut r = row(2, "```journal\n{\"hypothesis\":\"b\",\"mechanism\":\"m\",\"basis\":\"추측\",\"param\":\"g, c\"}\n```", "keep", 0.2);
        check_similar(&rows2, &mut r);
        assert_eq!((r["sameParamAs"].clone(), r["sameParams"].clone()), (json!([1]), json!(["c"])));
        assert_eq!(param_names("v0 및 b; (g)"), vec!["v0", "b", "g"]);
        let calib = vec![row(1, "```journal\n{\"param\":\"gain\"}\n```", "calib", 0.0)];
        let mut r = row(2, "```journal\n{\"hypothesis\":\"b\",\"mechanism\":\"m\",\"basis\":\"추측\",\"param\":\"gain\"}\n```", "keep", 0.2);
        check_similar(&calib, &mut r);
        assert!(r.get("sameParamAs").is_none(), "a calibration is not a failed hypothesis");
        // re-tuning a kept parameter: marked; without a difference it is missing a reason
        let kept1 = vec![row(1, "```journal\n{\"param\":\"c\"}\n```", "keep", 0.3), row(2, "```journal\n{\"param\":\"g, c\"}\n```", "keep", 0.1)];
        let mut r = row(3, "```journal\n{\"hypothesis\":\"b\",\"mechanism\":\"m\",\"basis\":\"추측\",\"param\":\"g, c\"}\n```", "keep", 0.01);
        check_similar(&kept1, &mut r);
        assert_eq!((r["retuneOf"].clone(), r["retuneParams"].clone()), (json!([1, 2]), json!(["g", "c"])));
        assert!(r["missing"].as_array().unwrap().contains(&json!("retune")));
        assert!(message(&[r.clone()], 4, "f.md", false).contains("채택된 1회차, 2회차에서 이미 바꾼 변수(g, c)의 값만 다시 맞췄는데"));
        let mut r = row(3, "```journal\n{\"hypothesis\":\"b\",\"mechanism\":\"m\",\"basis\":\"추측\",\"param\":\"g, c, y_offset\"}\n```", "keep", 0.01);
        check_similar(&kept1, &mut r);
        assert!(r.get("retuneOf").is_none(), "a new parameter is not re-tuning");
        let mut r = row(3, "```journal\n{\"hypothesis\":\"b\",\"mechanism\":\"m\",\"basis\":\"추측\",\"param\":\"c\",\"similar_to\":\"2\",\"difference\":\"감쇠 모형이 바뀜, 민감하지 않음\"}\n```", "keep", 0.01);
        check_similar(&kept1, &mut r);
        assert!(r.get("retuneOf").is_some() && r["missing"] == json!([]));
        // a kept round with the same parameter is not a failed hypothesis
        let kept = vec![row(1, "```journal\n{\"param\":\"friction\"}\n```", "keep", 0.1)];
        let mut r = row(2, "```journal\n{\"hypothesis\":\"b\",\"mechanism\":\"m\",\"basis\":\"추측\",\"param\":\"friction\"}\n```", "keep", 0.2);
        check_similar(&kept, &mut r);
        assert!(r.get("sameParamAs").is_none());
    }

    #[test]
    fn message_lists_and_reminds() {
        let m = message(&[], 1, "D:/g/labdesk-journal.md", true);
        assert!(m.contains("```journal") && m.contains("지난 목표의 일지가 있다: D:/g/labdesk-journal.md"));
        let rows: Vec<Value> = (1..=25).map(|i| row(i, &format!("```journal\n{{\"hypothesis\":\"h{i}\",\"mechanism\":\"m\",\"basis\":\"추측\"}}\n```"), if i % 2 == 0 { "keep" } else { "unsure" }, 0.01)).collect();
        let m = message(&rows, 26, "f.md", true);
        assert!(m.contains("- 1회차 h1 → 되돌림 (+0.01)\n- 2회차 h2 → 채택 +0.01\n"));
        assert!(m.contains("바로 앞 25회차 (전체):\n  - 가설: h25\n  - 작동 원리: m\n  - 근거: 추측\n  - 결과: 되돌림 (+0.01)\n"));
        assert!(!m.contains("- 25회차"));
        assert!(m.contains("전체 일지: f.md\n") && m.contains("비슷한 회차를 판단할 때는 이 파일을 읽는다"));
        assert!(!m.contains("지난 목표의 일지"));
        assert!(m.contains("지난 25회차 결과가 그 mechanism과 맞는지"));
        let mut last = row(3, "no block here", "unsure", -0.2);
        last["sameParamAs"] = json!([1]);
        let m = message(&[last], 4, "f.md", false);
        assert!(m.contains("지난 3회차 답에 journal 블록이 없었다"));
        assert!(m.contains("(형식 없음) no block here"));
    }

    /// Item 50: older rounds as one line with the reason, the previous round in full, parameters
    /// dropped twice listed with their kinds, and a 20-round message that stays short.
    #[test]
    fn short_lines_reasons_and_failed_directions() {
        let mk = |i: u64, param: &str, verdict: &str, gain: f64, note: &str| {
            let a = format!(
                "```journal\n{{\"hypothesis\":\"{i}번째 가설: 구리선 열 모형에서 {param} 항을 고쳐 저항 곡선의 휘어짐을 맞춘다\",\
                 \"mechanism\":\"전류가 만드는 줄 열과 표면 대류 냉각의 균형이 온도를 정하고, 온도가 저항을 정한다. {param} 값이 그 균형의 시간 상수를 바꾸므로 곡선의 모양이 달라진다. 이 효과는 처음 30초에 가장 크다\",\
                 \"basis\":\"추측\",\"param\":\"{param}\",\"similar_to\":\"없음\",\"result_note\":\"{note}\"}}\n```"
            );
            let mut r = row(i, &a, verdict, gain);
            r["value"] = json!(0.05 - i as f64 * 0.001);
            r["before"] = json!(0.05);
            if verdict == "unphysical" {
                r["review"] = json!({"verdict": "unphysical", "why": format!("맨 구리선에는 피복이 없어 열용량을 이렇게 키울 물리적 근거가 없다. 지름 0.2 mm 구리선의 열용량은 약 0.9 J/K이다 ({i})")});
            }
            r
        };
        let mut rows = vec![
            // a note sits on the round it reads (record_round moves it there); the last has none yet
            mk(1, "beta", "unsure", -0.002, "1회차: 선형 항은 시간에 따라 계속 커져 물리적으로 맞지 않았다"),
            mk(2, "C", "unphysical", 0.01, "2회차: 열용량 변경은 거부됨"),
            mk(3, "h", "keep", 0.02, "3회차: 대류 계수로 곡선이 맞아짐 → mechanism과 맞음"),
            mk(4, "C", "unsure", -0.001, "4회차: 열용량을 조금 바꿔도 나빠졌다, 시간 상수가 이미 맞기 때문"),
            mk(5, "alpha", "keep", 0.003, ""),
        ];
        let m = message(&rows, 6, "f.md", false);
        // the reason of a plain revert is the next round's reading of it; of an unphysical one the review
        assert!(m.contains("- 1회차 [beta] 1번째 가설"), "{m}");
        assert!(m.contains("· 이유: 1회차: 선형 항은 시간에 따라 계속 커져 물리적으로 맞지 않았다\n"), "{m}");
        assert!(m.contains("· 이유: 맨 구리선에는 피복이 없어 열용량을 이렇게 키울 물리적 근거가 없다. 지름 0.2 mm 구리선의 열…\n") || m.contains("· 이유: 맨 구리선에는 피복이 없어"), "{m}");
        assert!(m.contains("- 4회차 [C]") && m.contains("· 이유: 4회차: 열용량을 조금 바꿔도 나빠졌다"), "{m}");
        assert!(!m.contains("- 3회차 [h] 3번째 가설: 구리선 열 모형에서 h 항을 고쳐 저항 곡선의 휘어짐을 맞춘다 → 채택 +0.02 = 0.047 · 이유"), "{m}");
        assert!(m.contains("바로 앞 5회차 (전체):\n  - 가설: 5번째 가설") && m.contains("  - 결과: 채택 +0.003 (0.05 → 0.045)\n"), "{m}");
        assert!(m.contains("여러 번 버린 방향") && m.contains("- C: 2번 버림 (2회차 물리적으로 틀림, 4회차 개선 없음)\n"), "{m}");
        assert!(!m.contains("- beta: ") && !m.contains("- h: "), "{m}");
        // 20 rounds: every round stays in the message, older ones short
        for i in 6..=20 {
            let (p, v) = match i % 4 { 0 => ("C", "unphysical"), 1 => ("h", "unsure"), 2 => ("alpha", "keep"), _ => ("tau", "nodiff") };
            if let Some(prev) = rows.last_mut() {
                prev["resultNote"] = json!(format!("{}회차: 결과가 mechanism과 대체로 맞았다, 다음에는 다른 항을 본다", i - 1));
            }
            rows.push(mk(i, p, v, 0.001, ""));
        }
        let m = message(&rows, 21, "D:/goal/labdesk-journal.md", false);
        let hist = &m[m.find("지난 가설 (결과").unwrap()..];
        for i in 1..=20 {
            assert!(m.contains(&format!("{i}번째 가설")), "round {i} missing");
        }
        eprintln!("20-round journal part: whole {} chars, history {} chars", m.chars().count(), hist.chars().count());
        assert!(hist.chars().count() < 3200, "history {} chars", hist.chars().count());
    }

    /// Item 51: three rows per round; only the kept one of the previous round is in full.
    #[test]
    fn candidate_rounds_in_the_message() {
        let mut rows = Vec::new();
        for i in 1..=20u64 {
            for (k, (p, v)) in [("C", "unphysical"), ("h", "keep"), ("tau", "notreviewed")].iter().enumerate() {
                let a = format!(
                    "```journal\n{{\"candidate\":\"c{}\",\"hypothesis\":\"{i}회차 후보 {} 가설: 구리선 열 모형에서 {p} 항을 고쳐 저항 곡선의 휘어짐을 맞춘다\",\"mechanism\":\"줄 열과 대류 냉각의 균형이 온도를 정한다. {p} 값이 그 균형의 시간 상수를 바꾸므로 곡선의 모양이 달라진다\",\"basis\":\"추측\",\"param\":\"{p}\"}}\n```",
                    k + 1,
                    k + 1
                );
                let mut r = row(i, &a, v, 0.001 * (k as f64 + 1.0));
                r["cand"] = json!(format!("c{}", k + 1));
                r["value"] = json!(0.05 - i as f64 * 0.001);
                if *v == "unphysical" {
                    r["review"] = json!({"verdict": "unphysical", "why": "맨 구리선에는 피복이 없어 열용량을 이렇게 키울 물리적 근거가 없다"});
                }
                rows.push(r);
            }
        }
        let m = message(&rows, 21, "f.md", false);
        assert!(m.contains("바로 앞 20회차 후보 2 (전체):") && !m.contains("바로 앞 20회차 후보 1 (전체)"), "only the kept candidate in full");
        assert!(m.contains("- 20회차 후보 1 [C]") && m.contains("- 20회차 후보 3 [tau]") && m.contains("점수 오름, 다른 후보 채택"));
        assert!(!m.contains("- tau: "), "a candidate that lost to a better one is not a failed direction");
        let hist = &m[m.find("지난 가설 (결과").unwrap()..];
        eprintln!("20 rounds x 3 candidates: history {} chars", hist.chars().count());
    }

    #[test]
    fn file_sections_and_memory() {
        let rows = vec![
            row(1, "```journal\n{\"hypothesis\":\"마찰 0.2\",\"mechanism\":\"쿨롱 마찰\",\"basis\":\"문헌\",\"source\":\"못 찾음: 설명서\"}\n```", "keep", 0.05),
            row(2, "```journal\n{\"hypothesis\":\"질량 1.1배\",\"mechanism\":\"관성\",\"basis\":\"추측\"}\n```", "unsure", -0.02),
        ];
        let sec = markdown("g1", "목표\n둘째 줄", "지표 score", &rows, "");
        assert!(sec.contains("### 1회차 · 채택 +0.05") && sec.contains("문헌 (출처 못 찾음: 설명서)") && sec.ends_with("<!-- /labdesk-goal:g1 -->\n"));
        let f = merge_file("", "g1", &sec);
        assert!(f.starts_with("# labdesk 목표 순환 일지"));
        let f2 = merge_file(&f, "g2", &markdown("g2", "다른 목표", "", &[], ""));
        let f3 = merge_file(&f2, "g1", &markdown("g1", "목표", "", &rows, "끝남"));
        assert!(f3.contains("**끝:** 끝남") && f3.contains("labdesk-goal:g2") && f3.matches("<!-- labdesk-goal:g1 -->").count() == 1);
        assert!(f3.find("labdesk-goal:g1").unwrap() < f3.find("labdesk-goal:g2").unwrap());
        let m = memory_text("목표", 2, &rows, "D:\\g\\labdesk-journal.md").unwrap();
        assert_eq!(m, "목표 순환 「목표」 (2회차): 채택: 마찰 0.2 (+0.05). 되돌림 1개. 전체 가설과 이유: D:\\g\\labdesk-journal.md");
        assert_eq!(journal_paths(&m), vec!["D:\\g\\labdesk-journal.md".to_owned()]);
        assert!(memory_text("x", 0, &[], "f").is_none());
    }
}
