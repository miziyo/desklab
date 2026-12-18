//! Simulation harness parts of the goal loop (a child of goal.rs). User, 2026-12-17: tools that
//! make research easy for a mechanical engineer (ANSYS, MATLAB, PyBaMM), without solver code in
//! labdesk:
//!
//! 1. Solver logs. Fluent or MATLAB often fail with only an exit code; the cause is in a `.log`,
//!    `.trn` or `.out` file. When an evaluation fails, labdesk reads its output and the goal's log
//!    files (`logs`, written mostly by the evaluation) and gives the agent only the error-keyword
//!    lines and the last 30 lines. A run that printed its metric but whose log says "divergence"
//!    gets those lines as a warning in the journal.
//! 2. Physics checks. A check command prints one JSON line per check (`name`, `value`, `limit`,
//!    `ok`). The user cannot always judge physics, so the gate turns itself on only when three
//!    objective tests pass (user, 2026-12-17: "당연쓰 예지"): every deliberately broken case
//!    (`mutants`) fails a check, the current files and every reference case pass, and two
//!    different models find the checks physically sound. Otherwise the checks only warn, and a
//!    card says which test failed. A gain the gate rejects is put aside
//!    (`labdesk-candidates/r<round>-check`), not lost. The cause review stays as it was.
//! 3. Run records. Each concluded round writes `labdesk-runs/r<round>/manifest.json` (outside
//!    file history, like the journal): time, evaluation seconds, git commit, solver version, the
//!    changed parameter, the values and the KPIs. A KPI may carry a design limit (`max`, `min`):
//!    a gain that breaks it is not kept.
//! 4. Everything here is commands and output formats: a new solver needs a script, not a change
//!    to labdesk.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value, json};

use super::*;

/// Folder (inside the goal folder) of the run records. File history skips it.
pub(crate) const RUNS_DIR: &str = "labdesk-runs";
/// Lines of a log's end given to the agent.
const TAIL_LINES: usize = 30;
const KEY_LINES: usize = 12;
const WARN_LINES: usize = 6;
const DIGEST_MAX: usize = 3000;
const LINE_MAX: usize = 200;
const MAX_LOGS: usize = 4;
const LOG_READ_BYTES: u64 = 256 * 1024;
const MAX_PATTERNS: usize = 8;
const MAX_KPIS: usize = 12;
const MAX_CASES: usize = 8;
/// Marker of the evaluation's digest inside an error text (split again for the journal row).
pub(crate) const LOG_MARK: &str = "\n평가 로그 요약:\n";

/// The last evaluation run of a session: what it printed, how long it took, and the warning
/// lines of its logs. Read right after the runs of a candidate.
#[derive(Clone, Debug, Default)]
pub(crate) struct EvalLast {
    pub out: String,
    pub secs: f64,
    pub warn: String,
}

// --- 1. Solver logs --------------------------------------------------------------------------

/// Phrases of a failing or diverging solver (lower case). "error" also matches Python and MATLAB.
const KEYWORDS: &[&str] = &[
    "error",
    "exception",
    "diverg",
    "floating point",
    "segmentation fault",
    "not converged",
    "did not converge",
    "failed to converge",
    "fatal",
    "traceback",
    "license",
    "out of memory",
    "killed",
    "abort",
    "singular",
];
/// The ones that matter even when the run printed its metric.
const WARN_KEYWORDS: &[&str] = &["diverg", "floating point", "not converged", "did not converge", "failed to converge", "singular"];

fn has_nan(low: &str) -> bool {
    low.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "nan")
}

fn is_key_line(line: &str, warn_only: bool) -> bool {
    let low = line.to_lowercase();
    // "0 errors" in a build summary is not an error.
    let words: &[&str] = if warn_only { WARN_KEYWORDS } else { KEYWORDS };
    let hit = words.iter().any(|k| low.contains(k)) || has_nan(&low);
    hit && !(low.contains("0 error") && !words.iter().filter(|k| **k != "error").any(|k| low.contains(k)))
}

fn cut_line(l: &str) -> String {
    cut_chars(l.trim(), LINE_MAX)
}

/// The keyword lines of every source (name, text), each once, with where it was.
fn key_lines(sources: &[(String, String)], warn_only: bool, max: usize) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for (name, text) in sources {
        for (i, line) in text.lines().enumerate() {
            if out.len() >= max {
                return out;
            }
            if line.trim().is_empty() || !is_key_line(line, warn_only) {
                continue;
            }
            let t = cut_line(line);
            if seen.contains(&t) {
                continue;
            }
            seen.push(t.clone());
            out.push(format!("[{name}:{}] {t}", i + 1));
        }
    }
    out
}

/// What the agent gets from a failed evaluation: the error-keyword lines of the output and the
/// logs, then the last lines of the most telling source (a log when there is one, else the error
/// output, else the output). `sources` are (name, text); logs first.
pub(crate) fn digest(sources: &[(String, String)]) -> String {
    let keys = key_lines(sources, false, KEY_LINES);
    let main = sources.iter().find(|(n, t)| !t.trim().is_empty() && n != "stdout" && n != "stderr").or_else(|| sources.iter().find(|(n, t)| n == "stderr" && !t.trim().is_empty())).or_else(|| sources.iter().find(|(_, t)| !t.trim().is_empty()));
    let mut t = String::new();
    if !keys.is_empty() {
        t.push_str("오류 키워드 줄:\n");
        for k in &keys {
            t.push_str(&format!("{k}\n"));
        }
    }
    if let Some((name, text)) = main {
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let tail = &lines[lines.len().saturating_sub(TAIL_LINES)..];
        t.push_str(&format!("마지막 {}줄 ({name}):\n", tail.len()));
        for l in tail {
            t.push_str(&format!("{}\n", cut_line(l)));
        }
    }
    let names: Vec<&str> = sources.iter().filter(|(n, _)| n != "stdout" && n != "stderr").map(|(n, _)| n.as_str()).collect();
    if !names.is_empty() {
        t.push_str(&format!("읽은 로그 파일: {}\n", names.join(", ")));
    }
    if t.chars().count() > DIGEST_MAX {
        // Keep the end: the last lines say how it ended.
        let n = t.chars().count();
        t = format!("…{}", t.chars().skip(n - DIGEST_MAX).collect::<String>());
    }
    t
}

/// Divergence lines of a run that still printed its metric ("" when none).
pub(crate) fn warn_digest(sources: &[(String, String)]) -> String {
    key_lines(sources, true, WARN_LINES).join("\n")
}

/// A glob over `/`-separated relative paths: `*` and `?` stay inside one folder, `**` crosses
/// folders. A pattern without `/` matches the file name in any folder.
pub(crate) fn glob_match(pat: &str, rel: &str) -> bool {
    fn go(p: &[char], s: &[char]) -> bool {
        match p.first() {
            None => s.is_empty(),
            Some('*') if p.get(1) == Some(&'*') => {
                let rest = if p.get(2) == Some(&'/') { &p[3..] } else { &p[2..] };
                (0..=s.len()).any(|i| (i == 0 || s[i - 1] == '/') && go(rest, &s[i..])) || (0..=s.len()).any(|i| go(rest, &s[i..]) && !s[..i].is_empty() && s[..i].iter().all(|c| *c != '/'))
            }
            Some('*') => (0..=s.len()).take_while(|i| *i == 0 || s[*i - 1] != '/').any(|i| go(&p[1..], &s[i..])),
            Some('?') => s.first().is_some_and(|c| *c != '/') && go(&p[1..], &s[1..]),
            Some(c) => s.first().is_some_and(|x| x.eq_ignore_ascii_case(c)) && go(&p[1..], &s[1..]),
        }
    }
    let pat = pat.trim().replace('\\', "/");
    let pat = pat.trim_start_matches("./");
    let rel = rel.replace('\\', "/");
    let target = if pat.contains('/') { rel.as_str() } else { rel.rsplit('/').next().unwrap_or(&rel) };
    go(&pat.chars().collect::<Vec<_>>(), &target.chars().collect::<Vec<_>>())
}

fn skip_dir(name: &str) -> bool {
    name.starts_with("labdesk-") || matches!(name, ".git" | "node_modules" | ".venv" | "venv" | "__pycache__")
}

/// The log files of a run: files under `dir` (4 folders deep) that match a pattern and changed
/// since the run started, newest first, each read from its last 256 KB.
pub(crate) fn read_logs(dir: &Path, patterns: &[String], since: SystemTime) -> Vec<(String, String)> {
    if patterns.is_empty() {
        return Vec::new();
    }
    let since = since.checked_sub(Duration::from_secs(2)).unwrap_or(since);
    let mut found: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), String::new(), 0usize)];
    let mut seen = 0usize;
    while let Some((d, prefix, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            seen += 1;
            if seen > 20_000 {
                break;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if depth < 4 && !skip_dir(&name) {
                    stack.push((e.path(), rel, depth + 1));
                }
            } else if ft.is_file() && patterns.iter().any(|p| glob_match(p, &rel)) {
                if let Some(m) = e.metadata().and_then(|m| m.modified()).ok().filter(|m| *m >= since) {
                    found.push((m, rel, e.path()));
                }
            }
        }
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    found.into_iter().take(MAX_LOGS).filter_map(|(_, rel, p)| read_tail(&p).map(|t| (rel, t))).collect()
}

fn read_tail(p: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(p).ok()?;
    let len = f.metadata().ok()?.len();
    if len > LOG_READ_BYTES {
        f.seek(SeekFrom::Start(len - LOG_READ_BYTES)).ok()?;
    }
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    if len > LOG_READ_BYTES {
        // The seek can land inside a UTF-8 character: drop its trailing bytes, or the whole tail
        // fails UTF-8 and is decoded as EUC-KR.
        let skip = buf.iter().take(3).take_while(|b| (0x80..0xC0).contains(*b)).count();
        buf.drain(..skip);
    }
    Some(match String::from_utf8(buf) {
        Ok(s) => s,
        Err(e) => {
            let b = e.into_bytes();
            let (text, _, bad) = encoding_rs::EUC_KR.decode(&b);
            if bad { String::from_utf8_lossy(&b).into_owned() } else { text.into_owned() }
        }
    })
}

/// Split an evaluation error into its short reason and the log digest after `LOG_MARK`.
pub(crate) fn split_error(err: &str) -> (&str, &str) {
    match err.find(LOG_MARK) {
        Some(i) => (&err[..i], &err[i + LOG_MARK.len()..]),
        None => (err, ""),
    }
}

// --- Settings: from the draft block or the /goal lines -----------------------------------------

fn texts(v: Option<&Value>, max: usize) -> Vec<String> {
    v.and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).map(|x| cut_chars(x.trim(), 200)).filter(|x| !x.is_empty()).take(max).collect()).unwrap_or_default()
}

fn name_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= 40 && n.chars().all(|c| c.is_alphanumeric() || "_.-".contains(c))
}

fn kpi_of(v: &Value) -> Result<Value, String> {
    let name = v["name"].as_str().map(str::trim).unwrap_or("");
    if !name_ok(name) {
        return Err(format!("KPI 이름은 영문, 숫자, _ . - 만 씁니다: {name}"));
    }
    let num = |k: &str| v[k].as_f64().filter(|x| x.is_finite());
    Ok(json!({
        "name": name, "unit": cut_chars(v["unit"].as_str().unwrap_or("").trim(), 20),
        "max": num("max"), "min": num("min"), "basis": cut_chars(v["basis"].as_str().unwrap_or("").trim(), 200),
    }))
}

fn cases(v: Option<&Value>, what: &str) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for c in v.and_then(|x| x.as_array()).into_iter().flatten().take(MAX_CASES) {
        let (name, how) = match c {
            Value::String(s) => (s.trim().to_owned(), String::new()),
            _ => (c["name"].as_str().unwrap_or("").trim().to_owned(), c["how"].as_str().or(c["source"].as_str()).unwrap_or("").trim().to_owned()),
        };
        if !name_ok(&name) {
            return Err(format!("{what} 이름은 영문, 숫자, _ . - 만 씁니다: {name}"));
        }
        out.push(json!({ "name": name, "how": cut_chars(&how, 200) }));
    }
    Ok(out)
}

/// The simulation keys of an `eval-proposal` block: `logs`, `version_cmd`, `kpis`, `checks`.
/// Null when there are none.
pub(crate) fn parse_proposal(m: &Map<String, Value>) -> Result<Value, String> {
    let mut out = json!({});
    let logs = texts(m.get("logs"), MAX_PATTERNS);
    if !logs.is_empty() {
        out["logs"] = json!(logs);
    }
    if let Some(v) = m.get("version_cmd").and_then(|x| x.as_str()).map(str::trim).filter(|x| !x.is_empty()) {
        out["versionCmd"] = json!(cut_chars(v, 300));
    }
    let mut kpis = Vec::new();
    for k in m.get("kpis").and_then(|x| x.as_array()).into_iter().flatten().take(MAX_KPIS) {
        let k = kpi_of(k)?;
        if (k["max"].is_number() || k["min"].is_number()) && k["basis"].as_str().unwrap_or("").is_empty() {
            return Err(format!("KPI {}의 기준값에 basis(근거)가 없습니다", k["name"].as_str().unwrap_or("")));
        }
        kpis.push(k);
    }
    if !kpis.is_empty() {
        out["kpis"] = json!(kpis);
    }
    if let Some(c) = m.get("checks").filter(|c| !c.is_null()) {
        let cmd = c["cmd"].as_str().map(str::trim).filter(|x| !x.is_empty()).ok_or("checks에 cmd(검사 명령)가 없습니다")?;
        let mut items = Vec::new();
        for it in c["items"].as_array().into_iter().flatten().take(MAX_KPIS) {
            let name = it["name"].as_str().map(str::trim).unwrap_or("");
            let basis = it["basis"].as_str().map(str::trim).unwrap_or("");
            if name.is_empty() {
                return Err("검사 항목에 name이 없습니다".into());
            }
            if basis.is_empty() {
                return Err(format!("검사 {name}의 기준값에 basis(근거: 문헌, 위키, 기준 실행의 잡음)가 없습니다"));
            }
            items.push(json!({
                "name": cut_chars(name, 80), "formula": cut_chars(it["formula"].as_str().unwrap_or("").trim(), 300),
                "limit": cut_chars(&it["limit"].as_str().map(str::to_owned).unwrap_or_else(|| if it["limit"].is_null() { String::new() } else { it["limit"].to_string() }), 80), "basis": cut_chars(basis, 300),
            }));
        }
        if items.is_empty() {
            return Err("checks.items(검사 항목: name, formula, limit, basis)가 없습니다".into());
        }
        let mutants = cases(c.get("mutants"), "망가진 사례")?;
        if mutants.is_empty() {
            return Err("checks.mutants(일부러 망가뜨린 사례)가 없습니다. 검사가 그것을 잡는지 labdesk가 시험합니다".into());
        }
        out["checks"] = json!({ "cmd": cut_chars(cmd, 500), "items": items, "mutants": mutants, "refs": cases(c.get("refs"), "정답 사례")? });
    }
    Ok(if out.as_object().is_some_and(|o| o.is_empty()) { Value::Null } else { out })
}

/// KPIs from a `/goal` line: `T_max<=45 C, dV, cap>=2.9 Ah`.
pub(crate) fn parse_kpi_line(text: &str) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for part in text.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()).take(MAX_KPIS) {
        let p = part.replace('≤', "<=").replace('≥', ">=");
        let (name, rest, op) = if let Some((n, r)) = p.split_once("<=") {
            (n, r, "max")
        } else if let Some((n, r)) = p.split_once(">=") {
            (n, r, "min")
        } else if let Some((n, r)) = p.split_once('<') {
            (n, r, "max")
        } else if let Some((n, r)) = p.split_once('>') {
            (n, r, "min")
        } else {
            (p.as_str(), "", "")
        };
        let mut toks = rest.split_whitespace();
        let mut k = json!({ "name": name.trim() });
        if !op.is_empty() {
            let v = toks.next().and_then(|v| v.parse::<f64>().ok()).ok_or_else(|| format!("KPI 기준값을 읽지 못했습니다: {part}"))?;
            k[op] = json!(v);
            k["basis"] = json!("사용자가 정한 설계 제약");
        }
        k["unit"] = json!(toks.collect::<Vec<_>>().join(" "));
        out.push(kpi_of(&k)?);
    }
    Ok(out)
}

/// Names from a `/goal` line: `flip_current, double_heat`.
pub(crate) fn parse_case_line(text: &str) -> Result<Vec<Value>, String> {
    cases(Some(&json!(text.split(',').map(str::trim).filter(|x| !x.is_empty()).collect::<Vec<_>>())), "사례")
}

/// Lines for the round message: what labdesk does with the logs, KPIs and checks.
pub(crate) fn rules(sim: &Value) -> String {
    if !sim.is_object() {
        return String::new();
    }
    let mut t = String::new();
    if let Some(k) = sim["kpis"].as_array().filter(|a| !a.is_empty()) {
        let shown: Vec<String> = k.iter().map(kpi_shown).collect();
        t.push_str(&format!("KPI (평가 출력의 `이름=값` 줄, labdesk가 회차마다 기록): {}\n", shown.join(", ")));
        if k.iter().any(|x| x["max"].is_number() || x["min"].is_number()) {
            t.push_str("설계 제약을 어긴 변경은 점수가 좋아도 채택하지 않는다.\n");
        }
    }
    match sim["gate"]["state"].as_str() {
        Some("on") => t.push_str("물리 검사 게이트가 켜져 있다. 검사를 통과하지 못한 개선은 채택하지 않고 따로 보관한다.\n"),
        Some(_) => t.push_str("물리 검사는 경고만 한다 (게이트 꺼짐). 경고는 일지에 남는다.\n"),
        None => {}
    }
    if !t.is_empty() {
        t.insert_str(0, "\n시뮬레이션 기록:\n");
    }
    t
}

fn kpi_shown(k: &Value) -> String {
    let name = k["name"].as_str().unwrap_or("");
    let unit = k["unit"].as_str().filter(|u| !u.is_empty()).map(|u| format!(" {u}")).unwrap_or_default();
    match (k["min"].as_f64(), k["max"].as_f64()) {
        (Some(lo), Some(hi)) => format!("{name} {lo}~{hi}{unit}"),
        (None, Some(hi)) => format!("{name} ≤ {hi}{unit}"),
        (Some(lo), None) => format!("{name} ≥ {lo}{unit}"),
        _ => format!("{name}{unit}"),
    }
}

// --- 3. KPIs and design limits -----------------------------------------------------------------

/// The KPI values in an evaluation's output, with whether each is inside its limits.
pub(crate) fn kpi_values(out: &str, kpis: &[Value]) -> Vec<Value> {
    kpis.iter()
        .map(|k| {
            let name = k["name"].as_str().unwrap_or("");
            let v = super::parse_named_metric(out, &[name]).filter(|x| x.is_finite());
            let limited = k["max"].is_number() || k["min"].is_number();
            let ok = match v {
                Some(x) => k["max"].as_f64().is_none_or(|hi| x <= hi) && k["min"].as_f64().is_none_or(|lo| x >= lo),
                None => !limited,
            };
            json!({ "name": name, "value": v, "unit": k["unit"], "max": k["max"], "min": k["min"], "ok": ok })
        })
        .collect()
}

/// The broken design limits, as short Korean lines.
pub(crate) fn limit_breaks(vals: &[Value]) -> Vec<String> {
    vals.iter()
        .filter(|v| v["ok"] == false)
        .map(|v| match v["value"].as_f64() {
            Some(x) => format!("{} = {} ({})", v["name"].as_str().unwrap_or(""), super::fmt_num(x), kpi_shown(v)),
            None => format!("{} 값이 출력에 없음 (제약 {})", v["name"].as_str().unwrap_or(""), kpi_shown(v)),
        })
        .collect()
}

/// The draft request's part about logs, KPIs and checks (optional keys of the block).
pub(crate) fn draft_rules(sim: &Value) -> String {
    let mut t = String::from(
        "\n시뮬레이션이면 (솔버, 해석 스크립트) 블록에 아래 키도 넣는다. 해당 없으면 뺀다:\n\
         - logs: 솔버가 쓰는 로그 파일 패턴 배열 (예: [\"*.trn\", \"solve.log\"]). 평가가 실패하면 labdesk가 이 파일에서 오류 줄과 마지막 줄만 뽑아 알려 준다.\n\
         - version_cmd: 솔버 버전을 한 줄 출력하는 명령.\n\
         - kpis: 회차마다 기록할 결과 숫자 배열. 원소는 name, unit, 그리고 설계 제약이면 max 또는 min과 basis(근거)다. 평가 출력에 `이름=값` 줄로 찍는다. 제약을 어긴 개선은 채택되지 않는다.\n\
         - checks: 물리 검사. 객체 키는 cmd, items, mutants, refs다.\n\
           cmd는 검사 명령이다. {case} 자리가 비면 지금 파일을, 사례 이름이 오면 그 사례를 검사한다. 출력은 검사마다 JSON 한 줄: {\"name\", \"value\", \"limit\", \"ok\": true/false}.\n\
           items는 검사 항목 배열이다 (name, formula(식), limit(기준값), basis(기준값의 근거: 문헌, 위키, 기준 실행의 잡음 크기)). 근거 없는 기준값은 거부된다.\n\
           mutants는 일부러 망가뜨린 사례 배열이다 (name, how). 예: 전류 부호 뒤집기, 발열 2배, 시간 간격 10배. 검사는 이것을 모두 잡아야 한다.\n\
           refs는 실측이나 문헌과 맞는 검증된 사례 이름 배열이다 (있을 때만). 검사는 이것을 통과시켜야 한다.\n\
           예: 배터리면 전하량 보존 (전류 적분 대 SOC 변화), 에너지 수지 (발열 대 온도 상승과 냉각), 잔차 수렴.\n\
           labdesk는 망가진 사례를 모두 잡고, 정답 사례를 통과시키고, 서로 다른 모델 2개가 맞다고 볼 때만 게이트를 켠다. 아니면 경고만 한다.\n",
    );
    if let Some(k) = sim["kpis"].as_array().filter(|a| !a.is_empty()) {
        t.push_str(&format!("사용자가 정한 KPI와 설계 제약 (그대로 쓴다): {}\n", k.iter().map(kpi_shown).collect::<Vec<_>>().join(", ")));
    }
    t
}

// --- 2. Physics checks ---------------------------------------------------------------------------

/// The check lines of a check command's output: JSON objects with `name` and `ok`.
pub(crate) fn check_lines(out: &str) -> Vec<Value> {
    out.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(|v| v["name"].is_string() && v["ok"].is_boolean())
        .map(|v| json!({ "name": cut_chars(v["name"].as_str().unwrap_or(""), 80), "value": v["value"], "limit": v["limit"], "ok": v["ok"] }))
        .take(MAX_KPIS * 2)
        .collect()
}

/// Ok when there are check lines and all say ok; Err with the failed ones.
pub(crate) fn checks_pass(lines: &[Value]) -> Result<(), String> {
    if lines.is_empty() {
        return Err("검사 줄이 없음 (JSON 한 줄에 name, value, limit, ok)".into());
    }
    let bad: Vec<String> = lines
        .iter()
        .filter(|l| l["ok"] == false)
        .map(|l| {
            let mut t = l["name"].as_str().unwrap_or("").to_owned();
            if !l["value"].is_null() {
                t.push_str(&format!(" = {}", l["value"]));
            }
            if !l["limit"].is_null() {
                t.push_str(&format!(" (기준 {})", l["limit"].as_str().map(str::to_owned).unwrap_or_else(|| l["limit"].to_string())));
            }
            t
        })
        .collect();
    if bad.is_empty() { Ok(()) } else { Err(bad.join(", ")) }
}

/// The three objective tests of the gate. `trial`: {current: {pass, why}, refs: [{name, pass,
/// why}], mutants: [{name, caught, why}]}; `reviews`: [{verdict, why, model}]. Returns whether
/// the gate turns on and the lines that say why.
pub(crate) fn gate_decision(trial: &Value, reviews: &[Value]) -> (bool, Vec<String>) {
    let mut lines = Vec::new();
    let mut on = true;
    let muts = trial["mutants"].as_array().cloned().unwrap_or_default();
    let caught = muts.iter().filter(|m| m["caught"] == true).count();
    let ok1 = !muts.is_empty() && caught == muts.len();
    on &= ok1;
    lines.push(format!("{} 망가진 사례 {}개 중 {}개를 잡음", mark(ok1), muts.len(), caught));
    for m in muts.iter().filter(|m| m["caught"] != true) {
        lines.push(format!("   - 못 잡음: {} {}", m["name"].as_str().unwrap_or(""), m["why"].as_str().unwrap_or("")));
    }
    let refs = trial["refs"].as_array().cloned().unwrap_or_default();
    let refs_ok = refs.iter().filter(|r| r["pass"] == true).count();
    let ok2 = trial["current"]["pass"] == true && refs_ok == refs.len();
    on &= ok2;
    lines.push(format!(
        "{} 정답 사례 통과: 지금 파일 {}{}",
        mark(ok2),
        if trial["current"]["pass"] == true { "통과" } else { "실패" },
        if refs.is_empty() { String::new() } else { format!(", 검증된 사례 {}개 중 {}개", refs.len(), refs_ok) }
    ));
    if trial["current"]["pass"] != true {
        lines.push(format!("   - 지금 파일: {}", trial["current"]["why"].as_str().unwrap_or("")));
    }
    for r in refs.iter().filter(|r| r["pass"] != true) {
        lines.push(format!("   - 실패: {} {}", r["name"].as_str().unwrap_or(""), r["why"].as_str().unwrap_or("")));
    }
    let sound = reviews.iter().filter(|r| r["verdict"] == "sound").count();
    let models: Vec<&str> = reviews.iter().filter_map(|r| r["model"].as_str()).collect();
    let distinct = models.len() >= 2 && models[0] != models[1];
    let ok3 = reviews.len() >= 2 && sound == reviews.len() && distinct;
    on &= ok3;
    lines.push(format!("{} 독립 검토 {}개 중 {}개가 물리적으로 맞다고 봄{}", mark(ok3), reviews.len(), sound, if reviews.len() >= 2 && !distinct { " (같은 모델이라 독립이 아님)" } else { "" }));
    for r in reviews.iter().filter(|r| r["verdict"] != "sound") {
        lines.push(format!("   - {}: {}", r["model"].as_str().unwrap_or("검토 모델"), r["why"].as_str().unwrap_or("")));
    }
    (on, lines)
}

fn mark(ok: bool) -> &'static str {
    if ok { "✅" } else { "❌" }
}

/// The question to one reviewer: are these checks physically sound for this objective?
pub(crate) fn review_prompt(objective: &str, checks: &Value, trial: &Value) -> String {
    let mut t = String::from(
        "<<LABDESK-GOAL-CHECKS>>\n당신은 공학 시뮬레이션의 독립 검토자다. 아래 물리 검사가 이 목표의 결과를 검증하기에 물리적으로 맞는지 판단한다.\n\
         볼 것: 식이 맞는 보존 법칙이나 수지를 재는가, 기준값과 그 근거가 타당한가, 맞는 결과를 버리거나 틀린 결과를 통과시킬 허점이 없는가.\n",
    );
    t.push_str(&format!("\n목표: {}\n\n검사 항목:\n", cut_chars(objective, 1000)));
    for it in checks["items"].as_array().into_iter().flatten() {
        t.push_str(&format!(
            "- {}: 식 {} · 기준 {} · 근거 {}\n",
            it["name"].as_str().unwrap_or(""),
            it["formula"].as_str().unwrap_or(""),
            it["limit"].as_str().unwrap_or(""),
            it["basis"].as_str().unwrap_or("")
        ));
    }
    t.push_str("\nlabdesk가 직접 돌린 시험:\n");
    t.push_str(&format!("- 지금 파일: {}\n", if trial["current"]["pass"] == true { "통과" } else { "실패" }));
    for m in trial["mutants"].as_array().into_iter().flatten() {
        t.push_str(&format!("- 망가진 사례 {} ({}): {}\n", m["name"].as_str().unwrap_or(""), m["how"].as_str().unwrap_or(""), if m["caught"] == true { "잡음" } else { "못 잡음" }));
    }
    for r in trial["refs"].as_array().into_iter().flatten() {
        t.push_str(&format!("- 정답 사례 {}: {}\n", r["name"].as_str().unwrap_or(""), if r["pass"] == true { "통과" } else { "실패" }));
    }
    t.push_str("\n답은 JSON 객체 하나다: {\"verdict\": \"sound\" 또는 \"unsound\", \"why\": \"한두 문장\"}\n");
    t
}

/// The reviewer's verdict: ("sound" | "unsound", why).
pub(crate) fn parse_review(text: &str) -> Option<(String, String)> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    let v: Value = serde_json::from_str(text.get(start..=end)?).ok()?;
    let verdict = v["verdict"].as_str()?;
    if verdict != "sound" && verdict != "unsound" {
        return None;
    }
    Some((verdict.to_owned(), cut_chars(v["why"].as_str().unwrap_or("").trim(), 300)))
}

// --- Running (labdesk runs every command, never the agent's turn) --------------------------------

/// Run the check command for one case ("" = the goal folder as it is). Ok(lines) when it ran.
pub(crate) async fn run_checks(s: &Session, g: &Goal, case: &str) -> Result<Vec<Value>, String> {
    let cmd = g.sim["checks"]["cmd"].as_str().unwrap_or("");
    let line = fill_slot(cmd, "case", case);
    // A check script may exit non-zero when a check fails: its check lines still count.
    let cap = run_capture(s, &line, Path::new(&g.dir), g.eval_minutes).await?;
    let lines = check_lines(&cap.out);
    match cap.failed {
        None => Ok(lines),
        Some(why) if !lines.is_empty() && why != "중지했습니다" && why != "시간 초과" => Ok(lines),
        Some(why) => Err(why),
    }
}

/// Test the checks and decide the gate (after the baseline). Returns the stored gate.
pub(crate) async fn gate_trial(state: &Arc<AppState>, s: &Arc<Session>) -> Option<Value> {
    let g = load(s)?;
    let checks = g.sim["checks"].clone();
    if !checks.is_object() {
        return None;
    }
    let one = |r: Result<Vec<Value>, String>| match r {
        Ok(lines) => match checks_pass(&lines) {
            Ok(()) => (true, String::new(), lines),
            Err(e) => (false, e, lines),
        },
        Err(e) => (false, format!("검사 명령 실패: {}", cut_chars(&e, 200)), Vec::new()),
    };
    let (pass, why, lines) = one(run_checks(s, &g, "").await);
    let mut trial = json!({ "current": { "pass": pass, "why": why, "lines": lines }, "refs": [], "mutants": [] });
    for r in checks["refs"].as_array().cloned().unwrap_or_default() {
        let name = r["name"].as_str().unwrap_or("").to_owned();
        let (pass, why, _) = one(run_checks(s, &g, &name).await);
        trial["refs"].as_array_mut().unwrap().push(json!({ "name": name, "pass": pass, "why": why }));
    }
    for m in checks["mutants"].as_array().cloned().unwrap_or_default() {
        let name = m["name"].as_str().unwrap_or("").to_owned();
        let r = run_checks(s, &g, &name).await;
        // A broken case is caught when the command ran and a check said no. A command that
        // crashed on it proves nothing about the checks.
        let (caught, why) = match &r {
            Ok(lines) if lines.iter().any(|l| l["ok"] == false) => (true, String::new()),
            Ok(lines) if lines.is_empty() => (false, "검사 줄이 없음".to_owned()),
            Ok(_) => (false, "모든 검사가 통과시킴".to_owned()),
            Err(e) => (false, format!("검사 명령 실패: {}", cut_chars(e, 200))),
        };
        trial["mutants"].as_array_mut().unwrap().push(json!({ "name": name, "how": m["how"], "caught": caught, "why": why }));
    }
    // Checks typed in a /goal line have no item list: the names come from the check's own lines.
    let mut checks = checks;
    if checks["items"].as_array().is_none_or(|a| a.is_empty()) {
        let items: Vec<Value> = trial["current"]["lines"].as_array().into_iter().flatten().map(|l| json!({ "name": l["name"], "formula": "", "limit": l["limit"].as_str().map(str::to_owned).unwrap_or_else(|| if l["limit"].is_null() { String::new() } else { l["limit"].to_string() }), "basis": "사용자가 /goal에 적은 검사" })).collect();
        checks["items"] = json!(items);
    }
    let reviews = review_checks(state, s, &g, &checks, &trial).await;
    let (on, lines) = gate_decision(&trial, &reviews);
    let gate = json!({ "state": if on { "on" } else { "warn" }, "lines": lines, "trial": trial, "reviews": reviews, "at": now_ms_u64(), "warned": 0, "rejected": 0 });
    modify(state, s, |g| g.sim["gate"] = gate.clone()).await;
    let head = if on { "🧪 물리 검사 게이트를 켰습니다 (객관 시험 3가지 통과)." } else { "🧪 물리 검사는 경고만 합니다 (객관 시험을 다 통과하지 못함). 확인해 주세요." };
    card(state, s, "checks", json!({ "state": gate["state"], "lines": gate["lines"], "items": checks["items"], "head": head })).await;
    if !on {
        notify(state, s, NotifyKind::Goal);
    }
    Some(gate)
}

/// Two different models judge the checks. The second is the pair judge's model (another
/// company when there is one), else the one-family-up reviewer.
async fn review_checks(state: &Arc<AppState>, s: &Arc<Session>, g: &Goal, checks: &Value, trial: &Value) -> Vec<Value> {
    let prompt = review_prompt(&g.objective, checks, trial);
    let dir = PathBuf::from(&g.dir);
    let first = review_model(state, s).await;
    let (judge, _) = judge_model(state, s).await;
    // The second must be another model: the pair judge, the one-family-up reviewer, Opus, then
    // any newest model of another family.
    let raw = state.store.get_session(&s.id).await.ok().flatten().and_then(|r| r.model);
    let mut options: Vec<String> = vec![judge];
    options.extend(fallback_review_model(state, s, raw).await);
    options.push(goalab::JUDGE_MODEL.to_owned());
    options.extend(super::super::newest_by_family(&state.active_models().unwrap_or_default()).into_values());
    let second = options.into_iter().find(|m| Some(m) != first.as_ref());
    let models: Vec<Option<String>> = vec![first.clone(), second];
    let mut out = Vec::new();
    for m in models {
        let mut got = json!({ "verdict": "none", "why": "검토 답을 받지 못함", "model": m });
        for _ in 0..2 {
            match super::super::review_answer(state, "goal_checks", s, &dir, m.as_deref(), &prompt, None).await {
                Ok(t) => {
                    if let Some((v, why)) = parse_review(&t) {
                        got = json!({ "verdict": v, "why": why, "model": m });
                        break;
                    }
                    got["why"] = json!(format!("검토 답의 형식이 틀림: {}", cut_chars(t.trim(), 120)));
                }
                Err(e) => got["why"] = json!(format!("검토 실패: {}", cut_chars(&format!("{e:#}"), 200))),
            }
        }
        out.push(got);
    }
    out
}

/// What the gate and the design limits say about the files in the goal folder (a measured gain).
/// None: keep it. Some(review): reject it with this review (`verdict` checkfail or limit). A
/// warning (gate off) goes to the row.
pub(crate) async fn judge_gain(state: &Arc<AppState>, s: &Arc<Session>, g: &Goal, row: &mut Value) -> Option<Value> {
    let breaks = limit_breaks(&serde_json::from_value::<Vec<Value>>(row["kpis"].clone()).unwrap_or_default());
    if !breaks.is_empty() {
        return Some(json!({ "verdict": "limit", "why": format!("설계 제약 어김: {}", breaks.join(", ")) }));
    }
    if !g.sim["checks"].is_object() {
        return None;
    }
    let (ok, why) = match run_checks(s, g, "").await {
        Ok(lines) => {
            row["checks"] = json!(lines);
            match checks_pass(&lines) {
                Ok(()) => (true, String::new()),
                Err(e) => (false, e),
            }
        }
        Err(e) => (false, format!("검사 명령 실패: {}", cut_chars(&e, 200))),
    };
    if ok {
        return None;
    }
    if g.sim["gate"]["state"] == "on" {
        modify(state, s, |g| g.sim["gate"]["rejected"] = json!(g.sim["gate"]["rejected"].as_u64().unwrap_or(0) + 1)).await;
        return Some(json!({ "verdict": "checkfail", "why": format!("물리 검사 실패: {why}") }));
    }
    modify(state, s, |g| g.sim["gate"]["warned"] = json!(g.sim["gate"]["warned"].as_u64().unwrap_or(0) + 1)).await;
    row["checkWarn"] = json!(true);
    if let Some(a) = row["extra"].as_array_mut() {
        a.push(json!(format!("물리 검사 경고 (게이트 꺼짐, 채택에는 영향 없음): {}", cut_chars(&why, 200))));
    }
    None
}

/// Put the KPI values, the evaluation time and the log warnings of the last run on a row.
pub(crate) fn row_facts(s: &Session, g: &Goal, row: &mut Value) {
    let last = s.goal_eval.lock().map(|l| l.clone()).unwrap_or_default();
    if last.secs > 0.0 {
        row["evalSecs"] = json!((last.secs * 100.0).round() / 100.0);
    }
    if let Some(k) = g.sim["kpis"].as_array().filter(|a| !a.is_empty()) {
        row["kpis"] = json!(kpi_values(&last.out, k));
    }
    if !last.warn.is_empty() {
        if !row["extra"].is_array() {
            row["extra"] = json!([]);
        }
        if let Some(a) = row["extra"].as_array_mut() {
            a.push(json!(format!("평가 로그 경고: {}", cut_chars(&last.warn.replace('\n', " | "), 400))));
        }
    }
}

/// Run a command line and return its first output line (the solver version), "" on failure.
async fn first_line(s: &Session, g: &Goal, cmd: &str) -> String {
    match run_command(s, cmd, Path::new(&g.dir), 2).await {
        Ok(out) => out.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| cut_chars(l, 200)).unwrap_or_default(),
        Err(e) => format!("(확인 실패: {})", cut_chars(&e, 100)),
    }
}

/// The git commit of the goal folder ("" when it is not a git repository), with "+수정" when it
/// has uncommitted changes.
async fn git_commit(dir: &Path) -> String {
    let run = |args: &'static [&'static str]| {
        let mut c = tokio::process::Command::new("git");
        c.args(args).current_dir(dir).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        #[cfg(windows)]
        c.creation_flags(0x0800_0000);
        c
    };
    let head = match tokio::time::timeout(Duration::from_secs(10), run(&["rev-parse", "--short=12", "HEAD"]).output()).await {
        Ok(Ok(o)) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_owned(),
        _ => return String::new(),
    };
    let dirty = match tokio::time::timeout(Duration::from_secs(10), run(&["status", "--porcelain", "--untracked-files=no"]).output()).await {
        Ok(Ok(o)) => !o.stdout.is_empty(),
        _ => false,
    };
    if dirty { format!("{head}+수정") } else { head }
}

/// The solver version, asked once per goal (the version command can be slow).
pub(crate) async fn solver_version(state: &AppState, s: &Session, g: &Goal) -> String {
    if let Some(v) = g.sim["version"].as_str() {
        return v.to_owned();
    }
    let Some(cmd) = g.sim["versionCmd"].as_str().filter(|c| !c.is_empty()) else { return String::new() };
    let v = first_line(s, g, cmd).await;
    // Keep only a real answer: a failed or empty one is asked again next time.
    if !v.is_empty() && !v.starts_with("(확인 실패") {
        let shown = v.clone();
        modify(state, s, |g| g.sim["version"] = json!(shown)).await;
    }
    v
}

/// The record of one concluded round (or the baseline).
#[allow(clippy::too_many_arguments)]
pub(crate) fn manifest(g: &Goal, round: u64, rows: &[Value], commit: &str, version: &str, snapshot: &str, at: &str, best_runs: &[f64]) -> Value {
    let cands: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "candidate": r["cand"], "verdict": r["verdict"], "value": r["value"], "before": r["before"], "gain": r["gain"],
                "param": r["param"], "hypothesis": r["hypothesis"], "files": r["files"], "evalSecs": r["evalSecs"],
                "kpis": r["kpis"], "checks": r["checks"], "checkWarn": r["checkWarn"], "review": r["review"]["verdict"], "evalError": r["evalError"],
            })
        })
        .collect();
    json!({
        "goal": g.id, "objective": cut_chars(&g.objective, 300), "round": round, "time": at,
        "metric": g.metric, "direction": if g.maximize { "max" } else { "min" }, "unit": g.unit,
        "eval": g.eval, "dir": g.dir, "gitCommit": commit, "solverVersion": version, "labdeskSnapshot": snapshot,
        "best": g.best, "bestRound": g.best_round, "baseline": g.baseline, "bestRuns": best_runs,
        "gate": g.sim["gate"]["state"], "kpiLimits": g.sim["kpis"], "candidates": cands,
    })
}

/// Write `labdesk-runs/<name>/manifest.json` in the goal folder. Errors only go to the log: a
/// record must never stop the loop.
pub(crate) async fn write_manifest(state: &AppState, s: &Session, name: &str, round: u64, rows: &[Value], snapshot: &str) {
    let Some(g) = load(s) else { return };
    let commit = git_commit(Path::new(&g.dir)).await;
    let version = solver_version(state, s, &g).await;
    let g = load(s).unwrap_or(g);
    let at = state.store.local_stamp().await.unwrap_or_default();
    let m = manifest(&g, round, rows, &commit, &version, snapshot, &at, &g.best_runs);
    let dir = Path::new(&g.dir).join(RUNS_DIR).join(name);
    let text = serde_json::to_string_pretty(&m).unwrap_or_default();
    let r = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("manifest.json"), text)
    })
    .await;
    if !matches!(r, Ok(Ok(()))) {
        tracing::warn!("goal: run record not written: {r:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(n: &str, t: &str) -> (String, String) {
        (n.to_owned(), t.to_owned())
    }

    #[test]
    fn digest_keeps_keyword_lines_and_the_log_tail() {
        let mut log = String::new();
        for i in 0..100 {
            log.push_str(&format!("iter {i} residual 1e-3\n"));
        }
        log.insert_str(0, "Warning: turbulence viscosity limited\nError: floating point exception\n");
        log.push_str("Divergence detected in AMG solver: x-momentum\n");
        let d = digest(&[src("solve.trn", &log), src("stderr", "exit 2"), src("stdout", "start\n")]);
        assert!(d.contains("[solve.trn:2] Error: floating point exception"), "{d}");
        assert!(d.contains("Divergence detected"), "{d}");
        assert!(d.contains("마지막 30줄 (solve.trn)") && d.contains("iter 99") && !d.contains("iter 60 "), "{d}");
        assert!(d.contains("읽은 로그 파일: solve.trn"));
        // Without a log the error output is the main source; "0 errors" and "nano" are not hits.
        let d = digest(&[src("stderr", "compiled: 0 errors\nnanowire ok\nTraceback (most recent call last):\nValueError: bad\n"), src("stdout", "x\n")]);
        assert!(d.contains("[stderr:3] Traceback") && !d.contains("[stderr:1]") && !d.contains("[stderr:2]") && d.contains("(stderr)"), "{d}");
        assert!(digest(&[src("stdout", "T = NaN\n")]).contains("[stdout:1] T = NaN"));
        assert!(digest(&[]).is_empty());
    }

    #[test]
    fn warnings_only_for_divergence() {
        assert_eq!(warn_digest(&[src("a.log", "Error: minor\nsolution did not converge in 50 iterations\n")]), "[a.log:2] solution did not converge in 50 iterations");
        assert_eq!(warn_digest(&[src("a.log", "all fine\n")]), "");
    }

    #[test]
    fn globs() {
        assert!(glob_match("*.trn", "case/run1.trn"));
        assert!(glob_match("solve.log", "out/solve.log"));
        assert!(glob_match("out/*.log", "out/a.log") && !glob_match("out/*.log", "out/x/a.log"));
        assert!(glob_match("out/**/*.log", "out/x/y/a.log") && glob_match("out/**/*.log", "out/a.log"));
        assert!(glob_match("run?.OUT", "run1.out") && !glob_match("run?.out", "run12.out"));
        assert!(!glob_match("*.log", "a.log.bak"));
    }

    #[test]
    fn reads_only_logs_written_since_the_run() {
        let d = std::env::temp_dir().join(format!("labdesk-sim-{}", random_token()));
        std::fs::create_dir_all(d.join("case")).unwrap();
        std::fs::create_dir_all(d.join("labdesk-candidates")).unwrap();
        std::fs::write(d.join("case/a.trn"), "Error: x\n").unwrap();
        std::fs::write(d.join("labdesk-candidates/b.trn"), "no").unwrap();
        let logs = read_logs(&d, &["*.trn".into()], SystemTime::now() - Duration::from_secs(60));
        assert_eq!(logs, vec![("case/a.trn".to_owned(), "Error: x\n".to_owned())]);
        assert!(read_logs(&d, &["*.trn".into()], SystemTime::now() + Duration::from_secs(60)).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_cut_log_keeps_korean_text() {
        let d = std::env::temp_dir().join(format!("labdesk-sim-tail-{}", random_token()));
        std::fs::create_dir_all(&d).unwrap();
        let line = "반복 1 잔차 1e-3 수렴 중\n";
        let mut text = String::from("ㄱ");
        while (text.len() as u64) < LOG_READ_BYTES + 5000 {
            text.push_str(line);
        }
        text.push_str("오류: 발산\n");
        std::fs::write(d.join("a.log"), &text).unwrap();
        let t = read_tail(&d.join("a.log")).unwrap();
        // The cut drops only the bytes of a split character, so the tail stays UTF-8.
        assert!(t.ends_with("오류: 발산\n") && t.contains("반복 1 잔차") && !t.contains('\u{FFFD}'));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn proposal_keys() {
        let m = |v: Value| parse_proposal(v.as_object().unwrap());
        assert_eq!(m(json!({})).unwrap(), Value::Null);
        let p = m(json!({
            "logs": ["*.trn", "solve.log"], "version_cmd": "fluent -v",
            "kpis": [{ "name": "T_max", "unit": "C", "max": 45, "basis": "셀 제조사 규격" }, { "name": "dV" }],
            "checks": { "cmd": "python check.py {case}", "items": [{ "name": "charge", "formula": "∫I dt vs ΔSOC", "limit": "1%", "basis": "기준 실행 잡음의 5배" }],
                        "mutants": [{ "name": "flip_current", "how": "전류 부호 뒤집기" }], "refs": ["paper_case"] }
        }))
        .unwrap();
        assert_eq!(p["logs"], json!(["*.trn", "solve.log"]));
        assert_eq!(p["kpis"][0]["max"], json!(45.0));
        assert_eq!(p["checks"]["mutants"][0]["name"], "flip_current");
        assert_eq!(p["checks"]["refs"][0]["name"], "paper_case");
        // A limit without its basis, checks without broken cases: refused.
        assert!(m(json!({ "kpis": [{ "name": "T", "max": 45 }] })).unwrap_err().contains("basis"));
        assert!(m(json!({ "checks": { "cmd": "c", "items": [{ "name": "a", "basis": "b" }] } })).unwrap_err().contains("mutants"));
        assert!(m(json!({ "checks": { "cmd": "c", "items": [{ "name": "a" }], "mutants": ["x"] } })).unwrap_err().contains("basis"));
    }

    #[test]
    fn kpi_lines_and_limits() {
        let k = parse_kpi_line("T_max<=45 C, dV, cap ≥ 2.9 Ah").unwrap();
        assert_eq!((k[0]["max"].as_f64(), k[0]["unit"].as_str()), (Some(45.0), Some("C")));
        assert!(k[1]["max"].is_null() && k[1]["min"].is_null());
        assert_eq!(k[2]["min"].as_f64(), Some(2.9));
        assert!(parse_kpi_line("T<=hot").is_err());
        let v = kpi_values("T_max=47.5\ndV: 0.2\nscore=1\n", &k);
        assert_eq!((v[0]["value"].as_f64(), v[0]["ok"].as_bool()), (Some(47.5), Some(false)));
        assert_eq!(v[1]["ok"], true);
        assert_eq!((v[2]["value"].clone(), v[2]["ok"].as_bool()), (Value::Null, Some(false)));
        assert_eq!(limit_breaks(&v), vec!["T_max = 47.5 (T_max ≤ 45 C)".to_owned(), "cap 값이 출력에 없음 (제약 cap ≥ 2.9 Ah)".to_owned()]);
    }

    #[test]
    fn check_lines_and_gate() {
        let l = check_lines("start\n{\"name\":\"charge\",\"value\":0.4,\"limit\":1,\"ok\":true}\n{\"name\":\"energy\",\"value\":7,\"limit\":\"5%\",\"ok\":false}\n{\"x\":1}\n");
        assert_eq!(l.len(), 2);
        assert_eq!(checks_pass(&l).unwrap_err(), "energy = 7 (기준 5%)");
        assert!(checks_pass(&l[..1]).is_ok() && checks_pass(&[]).is_err());
        let trial = json!({ "current": { "pass": true }, "refs": [{ "name": "r", "pass": true }], "mutants": [{ "name": "a", "caught": true }, { "name": "b", "caught": true }] });
        let rev = |a: &str, b: &str| vec![json!({ "verdict": "sound", "model": a }), json!({ "verdict": "sound", "model": b })];
        let (on, lines) = gate_decision(&trial, &rev("m1", "m2"));
        assert!(on, "{lines:?}");
        assert!(lines[0].contains("2개 중 2개"));
        assert!(!gate_decision(&trial, &rev("m1", "m1")).0, "the same model twice is not independent");
        let mut t2 = trial.clone();
        t2["mutants"][1]["caught"] = json!(false);
        t2["mutants"][1]["why"] = json!("모든 검사가 통과시킴");
        let (on, lines) = gate_decision(&t2, &rev("m1", "m2"));
        assert!(!on && lines.iter().any(|l| l.contains("못 잡음: b")));
        let mut t3 = trial.clone();
        t3["current"]["pass"] = json!(false);
        assert!(!gate_decision(&t3, &rev("m1", "m2")).0);
        assert!(!gate_decision(&trial, &[json!({ "verdict": "sound", "model": "m1" }), json!({ "verdict": "unsound", "why": "x", "model": "m2" })]).0);
    }

    #[test]
    fn reviews_and_errors() {
        assert_eq!(parse_review("ok {\"verdict\":\"sound\",\"why\":\"맞음\"}"), Some(("sound".into(), "맞음".into())));
        assert_eq!(parse_review("{\"verdict\":\"maybe\"}"), None);
        assert!(review_prompt("목표", &json!({ "items": [{ "name": "charge", "formula": "f", "limit": "1%", "basis": "b" }] }), &json!({ "current": { "pass": true }, "mutants": [{ "name": "a", "how": "h", "caught": true }] })).starts_with("<<LABDESK-GOAL-CHECKS>>"));
        let e = format!("종료 코드 1: x{LOG_MARK}오류 키워드 줄:\n[a.log:1] Error\n");
        assert_eq!(split_error(&e), ("종료 코드 1: x", "오류 키워드 줄:\n[a.log:1] Error\n"));
        assert_eq!(split_error("plain"), ("plain", ""));
    }

    #[test]
    fn manifest_has_what_a_comparison_needs() {
        let g = Goal { id: "g1".into(), metric: "score".into(), maximize: false, sim: json!({ "kpis": [{ "name": "T_max", "max": 45.0 }], "gate": { "state": "on" } }), ..Goal::default() };
        let rows = vec![json!({ "cand": "c1", "verdict": "keep", "value": 3.0, "param": "h", "evalSecs": 12.5, "kpis": [{ "name": "T_max", "value": 44.0 }], "review": { "verdict": "pass" } })];
        let m = manifest(&g, 2, &rows, "abc123", "fluent 24.1", "snap", "2026-12-17 16:00", &[3.0]);
        assert_eq!((m["round"].as_u64(), m["gitCommit"].as_str(), m["solverVersion"].as_str(), m["gate"].as_str()), (Some(2), Some("abc123"), Some("fluent 24.1"), Some("on")));
        assert_eq!(m["candidates"][0]["kpis"][0]["value"], 44.0);
        assert_eq!((m["candidates"][0]["evalSecs"].as_f64(), m["candidates"][0]["review"].as_str()), (Some(12.5), Some("pass")));
    }
}
