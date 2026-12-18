//! Real instruments in the goal loop (item 47): the pure rules. The simulation explores; a
//! PC-connected instrument measures only the conditions the agent asks for, inside limits the
//! user approved. labdesk, not the agent's scripts, checks every setpoint and reading.
//!
//! Numbers come from reports/실측 잡음과 시뮬레이션 보정 기준.md and the user's decisions
//! (2026-11-22, "추천대로"):
//! - Safe limit = (instrument manual range ∩ device-under-test rating) × 0.8 (a house policy,
//!   not a literature value).
//! - Unattended runs only when the manual states the communication-loss behaviour and no voltage
//!   limit goes above 42 V (Keithley 2450 interlock level); otherwise each batch needs a click.
//!   High-risk work does not run at night (22–7 h).
//! - Agreement per point, three outcomes: agree when |E| + U ≤ τ, disagree when |E| − U > τ,
//!   otherwise undecided. τ = max(5 % of the measured value, 2 × instrument accuracy),
//!   U = t(0.975, ν_eff) × √(u_A² + u_B² + u_sim²) (GUM; ASME V&V 20 reads E ± U as an interval).
//! - Noise: the first point is measured 3 times; an undecided point is measured once more.
//! - Calibration: one parameter, strictly inside its range; a jump over 25 % of the range waits
//!   for a person; after it, 2 new conditions confirm; a failed confirmation stops the work.

use serde_json::{Map, Value, json};

use super::cut_chars;
use super::goalstats;

/// Folder (inside the goal folder) that holds the instrument scripts. File history skips it, so
/// a revert never touches it; labdesk hashes it instead.
pub(crate) const INSTRUMENT_DIR: &str = "labdesk-instrument";
pub(crate) const SAFETY: f64 = 0.8;
pub(crate) const UNATTENDED_MAX_VOLTS: f64 = 42.0;
pub(crate) const TOLERANCE: f64 = 0.05;
pub(crate) const NOISE_REPEATS: usize = 3;
pub(crate) const DEFAULT_BUDGET: u64 = 10;
pub(crate) const MAX_BUDGET: u64 = 200;
pub(crate) const CONFIRM_POINTS: usize = 2;
pub(crate) const JUMP_SHARE: f64 = 0.25;
pub(crate) const NIGHT_FROM: u32 = 22;
pub(crate) const NIGHT_TO: u32 = 7;
pub(crate) const MAX_POINTS: usize = 10;
const KINDS: &[&str] = &["voltage", "current", "power", "temperature", "frequency", "time", "position", "speed", "other"];

fn valid_name(n: &str) -> bool {
    let mut c = n.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && n.len() <= 31 && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

fn pair(v: Option<&Value>) -> Option<(f64, f64)> {
    let a = v?.as_array()?;
    if a.len() != 2 {
        return None;
    }
    let (lo, hi) = (a[0].as_f64()?, a[1].as_f64()?);
    (lo.is_finite() && hi.is_finite() && lo < hi).then_some((lo, hi))
}

/// The approved operating range: manual range ∩ rating, then pulled toward zero by `SAFETY` on
/// the side(s) away from zero. None when nothing is left.
pub(crate) fn safe_range(manual: (f64, f64), rating: Option<(f64, f64)>) -> Option<(f64, f64)> {
    let (mut lo, mut hi) = manual;
    if let Some((rlo, rhi)) = rating {
        lo = lo.max(rlo);
        hi = hi.min(rhi);
    }
    if lo >= hi {
        return None;
    }
    // 12 significant digits: 12 x 0.8 is 9.6, not 9.600000000000001.
    let tidy = |x: f64| format!("{x:.11e}").parse::<f64>().unwrap_or(x);
    let lo = tidy(if lo < 0.0 { lo * SAFETY } else { lo });
    let hi = tidy(if hi > 0.0 { hi * SAFETY } else { hi });
    (lo < hi).then_some((lo, hi))
}

fn check_limit(v: &Value, what: &str) -> Result<Value, String> {
    let m = v.as_object().ok_or_else(|| format!("{what} 항목이 객체가 아닙니다"))?;
    let name = m.get("name").and_then(|x| x.as_str()).unwrap_or("");
    if !valid_name(name) {
        return Err(format!("{what} 이름이 틀렸습니다: '{name}' (영문, 숫자, _만)"));
    }
    let kind = m.get("kind").and_then(|x| x.as_str()).unwrap_or("other");
    if !KINDS.contains(&kind) {
        return Err(format!("{name}의 kind는 {} 중 하나입니다", KINDS.join(", ")));
    }
    let manual = pair(m.get("manual")).ok_or_else(|| format!("{name}의 manual은 설명서의 [최소, 최대] 두 숫자여야 합니다"))?;
    let rating = match m.get("rating").or_else(|| m.get("dut")) {
        None | Some(Value::Null) => None,
        Some(r) => Some(pair(Some(r)).ok_or_else(|| format!("{name}의 rating은 측정 대상 정격 [최소, 최대]여야 합니다"))?),
    };
    let source = m.get("source").and_then(|x| x.as_str()).map(str::trim).unwrap_or("");
    if source.is_empty() {
        return Err(format!("{name}의 source(설명서 쪽수나 절)가 없습니다"));
    }
    let safe = safe_range(manual, rating).ok_or_else(|| format!("{name}: 설명서 범위와 정격이 겹치지 않습니다"))?;
    Ok(json!({
        "name": name, "unit": cut_chars(m.get("unit").and_then(|x| x.as_str()).unwrap_or(""), 20), "kind": kind,
        "manual": [manual.0, manual.1], "rating": rating.map(|r| json!([r.0, r.1])), "source": cut_chars(source, 200),
        "safe": [safe.0, safe.1],
    }))
}

/// Limits as an array of objects, or as an object keyed by the identifier
/// (`{"voltage": {"unit": "V", ...}}`): then the key is the name.
fn limit_list(v: Option<&Value>) -> Option<Vec<Value>> {
    match v? {
        Value::Array(a) => Some(a.clone()),
        Value::Object(o) => Some(
            o.iter()
                .map(|(k, x)| {
                    let mut x = x.clone();
                    if let Some(obj) = x.as_object_mut() {
                        if let Some(label) = obj.insert("name".into(), json!(k)) {
                            obj.entry("label").or_insert(label);
                        }
                    }
                    x
                })
                .collect(),
        ),
        _ => None,
    }
}

/// A number given as a number, a numeric string or an object with one numeric field.
fn number_in(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        Value::Object(o) => {
            let nums: Vec<f64> = o.values().filter_map(|x| x.as_f64()).collect();
            if nums.len() == 1 { Some(nums[0]) } else { o.get("value").and_then(|x| x.as_f64()) }
        }
        _ => None,
    }
}

/// Text from a string, number or true/false ("" otherwise).
fn loose_text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Bool(true)) => "설명서에 있음".into(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// Placeholders `{name}` in a command line.
pub(crate) fn placeholders(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = cmd;
    while let Some(i) = rest.find('{') {
        let after = &rest[i + 1..];
        match after.find('}') {
            Some(j) => {
                let n = &after[..j];
                if !n.is_empty() && !out.iter().any(|x| x == n) {
                    out.push(n.to_owned());
                }
                rest = &after[j + 1..];
            }
            None => break,
        }
    }
    out
}

/// The `instrument-proposal` block: checked and normalized (with the safe ranges).
pub(crate) fn check_proposal(body: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_str(body.trim()).map_err(|e| format!("JSON이 아닙니다: {e}"))?;
    let m = v.as_object().ok_or("JSON 객체가 아닙니다")?;
    let text = |k: &str| m.get(k).and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let model = text("model").ok_or("model(기구 모델명)이 없습니다")?;
    let probe = text("probe_cmd").ok_or("probe_cmd(읽기만 하는 확인 명령)가 없습니다")?;
    let measure = text("measure_cmd").ok_or("measure_cmd(설정, 측정, 출력 끄기 명령)가 없습니다")?;
    let off = text("off_cmd").ok_or("off_cmd(안전 끄기 명령)가 없습니다")?;
    let params: Vec<Value> = limit_list(m.get("params")).ok_or("params(설정값 목록)가 없습니다")?.iter().map(|p| check_limit(p, "설정값")).collect::<Result<_, _>>()?;
    if params.is_empty() {
        return Err("params(설정값)가 하나 이상 있어야 합니다".into());
    }
    let readings: Vec<Value> = match m.get("readings") {
        None | Some(Value::Null) => Vec::new(),
        Some(r) => limit_list(Some(r)).ok_or("readings는 배열이어야 합니다")?.iter().map(|p| check_limit(p, "읽는 값")).collect::<Result<_, _>>()?,
    };
    let mut names: Vec<&str> = Vec::new();
    for l in params.iter().chain(&readings) {
        let n = l["name"].as_str().unwrap_or("");
        if names.contains(&n) {
            return Err(format!("이름이 겹칩니다: {n}"));
        }
        names.push(n);
    }
    // Every setpoint goes through labdesk: the measure command names each one, and nothing else.
    let slots = placeholders(&measure);
    for p in &params {
        let n = p["name"].as_str().unwrap_or("");
        if !slots.iter().any(|s| s == n) {
            return Err(format!("measure_cmd에 설정값 자리 {{{n}}}가 없습니다"));
        }
    }
    if let Some(x) = slots.iter().find(|s| !params.iter().any(|p| p["name"] == s.as_str()) && s.as_str() != "dir") {
        return Err(format!("measure_cmd의 자리 {{{x}}}가 params에 없습니다"));
    }
    for (k, c) in [("probe_cmd", &probe), ("off_cmd", &off)] {
        if placeholders(c).iter().any(|x| x != "dir") {
            return Err(format!("{k}에는 설정값 자리를 쓰지 않습니다"));
        }
    }
    // Agents write the accuracy as 0.005, "0.005" or {"value": 0.005}.
    let accuracy = match m.get("accuracy") {
        None | Some(Value::Null) => 0.0,
        Some(a) => number_in(a).filter(|a| *a >= 0.0 && a.is_finite()).ok_or("accuracy(측정값의 기구 사양 오차 반폭)는 0 이상의 숫자여야 합니다")?,
    };
    let risk = text("risk").unwrap_or_default();
    if !["low", "medium", "high"].contains(&risk.as_str()) {
        return Err("risk는 low, medium, high 중 하나입니다".into());
    }
    let budget = match m.get("budget") {
        None | Some(Value::Null) => None,
        Some(b) => Some(b.as_u64().filter(|b| (1..=MAX_BUDGET).contains(b)).ok_or_else(|| format!("budget은 1~{MAX_BUDGET} 정수입니다"))?),
    };
    Ok(json!({
        "model": cut_chars(&model, 200),
        "connection": cut_chars(&text("connection").unwrap_or_default(), 300),
        "manual": cut_chars(&text("manual").unwrap_or_default(), 500),
        "driver": cut_chars(&text("driver").unwrap_or_default(), 300),
        "probeCmd": cut_chars(&probe, 500),
        "measureCmd": cut_chars(&measure, 500),
        "offCmd": cut_chars(&off, 500),
        "params": params,
        "readings": readings,
        "accuracy": accuracy,
        "accuracySource": cut_chars(&text("accuracy_source").unwrap_or_default(), 200),
        "floor": 2.0 * accuracy,
        "risk": risk,
        "riskWhy": cut_chars(&text("risk_why").unwrap_or_default(), 500),
        "commLoss": cut_chars(&loose_text(m.get("comm_loss")), 300),
        "commLossSource": cut_chars(&text("comm_loss_source").unwrap_or_default(), 200),
        "budget": budget,
    }))
}

/// May batches run without a click? (allowed, why not)
pub(crate) fn unattended(p: &Value) -> (bool, String) {
    if p["commLossSource"].as_str().unwrap_or("").trim().is_empty() {
        return (false, "설명서에서 통신이 끊길 때의 동작을 확인하지 못했습니다".into());
    }
    let all = p["params"].as_array().into_iter().flatten().chain(p["readings"].as_array().into_iter().flatten());
    for l in all {
        let name = l["name"].as_str().unwrap_or("");
        if l["kind"] == "other" {
            return (false, format!("{name}의 종류(kind)가 other라서 위험을 판단할 수 없습니다"));
        }
        if l["kind"] == "voltage" && l["unit"] != "V" {
            return (false, format!("{name}의 전압 단위가 V가 아닙니다 ({})", l["unit"].as_str().unwrap_or("")));
        }
        if l["kind"] == "voltage" {
            let s = &l["safe"];
            let top = s[0].as_f64().unwrap_or(0.0).abs().max(s[1].as_f64().unwrap_or(0.0).abs());
            if top > UNATTENDED_MAX_VOLTS {
                return (false, format!("{}의 한계가 {} V를 넘습니다", l["name"].as_str().unwrap_or(""), UNATTENDED_MAX_VOLTS));
            }
        }
    }
    (true, String::new())
}

pub(crate) fn is_night(hour: u32) -> bool {
    hour >= NIGHT_FROM || hour < NIGHT_TO
}

/// A number as labdesk writes it into a command line: plain decimal, never `inf`/`NaN`.
pub(crate) fn plain(v: f64) -> String {
    let s = format!("{v}");
    if s.contains('e') || s.contains('E') { format!("{v:.12}").trim_end_matches('0').trim_end_matches('.').to_owned() } else { s }
}

/// Check a point's setpoints against the approved limits; the values to put into the command.
pub(crate) fn check_params(params: &Map<String, Value>, limits: &[Value]) -> Result<Vec<(String, f64)>, String> {
    if let Some(k) = params.keys().find(|k| !limits.iter().any(|l| l["name"] == k.as_str())) {
        return Err(format!("승인하지 않은 설정값입니다: {k}"));
    }
    let mut out = Vec::new();
    for l in limits {
        let n = l["name"].as_str().unwrap_or("");
        let v = params.get(n).and_then(|x| x.as_f64()).ok_or_else(|| format!("설정값 {n}이 없거나 숫자가 아닙니다"))?;
        if !v.is_finite() {
            return Err(format!("설정값 {n}이 유한한 숫자가 아닙니다"));
        }
        let (lo, hi) = (l["safe"][0].as_f64().unwrap_or(0.0), l["safe"][1].as_f64().unwrap_or(0.0));
        if v < lo || v > hi {
            return Err(format!("설정값 {n} = {} 가 승인한 한계 [{}, {}] 밖입니다", plain(v), plain(lo), plain(hi)));
        }
        out.push((n.to_owned(), v));
    }
    Ok(out)
}

pub(crate) fn fill(cmd: &str, values: &[(String, f64)]) -> String {
    let mut c = cmd.to_owned();
    for (n, v) in values {
        c = c.replace(&format!("{{{n}}}"), &plain(*v));
    }
    c
}

fn read_key(out: &str, key: &str) -> Option<f64> {
    for line in out.lines().rev() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix(key) {
            if let Some(v) = rest.trim_start().strip_prefix(['=', ':']) {
                return v.trim().split_whitespace().next()?.parse::<f64>().ok().filter(|x| x.is_finite());
            }
        }
    }
    None
}

/// The measured value and each declared reading from the measure command's output. A missing
/// reading is a failure, never a pass.
pub(crate) fn parse_run(out: &str, readings: &[Value]) -> Result<(f64, Vec<(String, f64)>), String> {
    let value = read_key(out, "value").ok_or("측정 출력에 value=값 줄이 없습니다")?;
    let mut got = Vec::new();
    for r in readings {
        let n = r["name"].as_str().unwrap_or("");
        let v = read_key(out, &format!("read.{n}")).ok_or_else(|| format!("측정 출력에 read.{n}=값 줄이 없습니다"))?;
        got.push((n.to_owned(), v));
    }
    Ok((value, got))
}

/// The first reading outside its approved range.
pub(crate) fn over_limit(got: &[(String, f64)], readings: &[Value]) -> Option<String> {
    for (n, v) in got {
        let l = readings.iter().find(|r| r["name"] == n.as_str())?;
        let (lo, hi) = (l["safe"][0].as_f64().unwrap_or(0.0), l["safe"][1].as_f64().unwrap_or(0.0));
        if *v < lo || *v > hi {
            return Some(format!("{n} = {} {} 가 한계 [{}, {}] 밖입니다", plain(*v), l["unit"].as_str().unwrap_or(""), plain(lo), plain(hi)));
        }
    }
    None
}

/// The `measure-request` block: up to `MAX_POINTS` points with setpoints and predictions.
pub(crate) fn check_request(body: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_str(body.trim()).map_err(|e| format!("JSON이 아닙니다: {e}"))?;
    let m = v.as_object().ok_or("JSON 객체가 아닙니다")?;
    let pts = m.get("points").and_then(|x| x.as_array()).ok_or("points(잴 조건 목록)가 없습니다")?;
    if pts.is_empty() || pts.len() > MAX_POINTS {
        return Err(format!("points는 1~{MAX_POINTS}개입니다"));
    }
    let mut out = Vec::new();
    for p in pts {
        let params = p.get("params").and_then(|x| x.as_object()).ok_or("각 점에 params 객체가 있어야 합니다")?;
        let prediction = p.get("prediction").and_then(|x| x.as_f64()).filter(|x| x.is_finite()).ok_or("각 점에 prediction(시뮬레이션 예측, 숫자)이 있어야 합니다")?;
        let u_sim = p.get("u_sim").and_then(|x| x.as_f64()).filter(|x| *x >= 0.0 && x.is_finite()).unwrap_or(0.0);
        out.push(json!({ "params": params, "prediction": prediction, "uSim": u_sim }));
    }
    let purpose = m.get("purpose").and_then(|x| x.as_str()).unwrap_or("");
    Ok(json!({ "points": out, "final": purpose == "final", "why": cut_chars(m.get("why").and_then(|x| x.as_str()).unwrap_or(""), 500) }))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Kind {
    Agree,
    Disagree,
    Undecided,
}

impl Kind {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Kind::Agree => "agree",
            Kind::Disagree => "disagree",
            Kind::Undecided => "undecided",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Verdict {
    pub mean: f64,
    pub e: f64,
    pub u: f64,
    pub tau: f64,
    pub kind: Kind,
}

/// The pooled noise of all repeated groups: (s, degrees of freedom). None before any repeat.
pub(crate) fn pooled(groups: &[Vec<f64>]) -> Option<(f64, u64)> {
    let (mut ss, mut df) = (0.0, 0u64);
    for g in groups.iter().filter(|g| g.len() >= 2) {
        ss += goalstats::sum_sq(g);
        df += (g.len() - 1) as u64;
    }
    (df > 0).then(|| ((ss / df as f64).sqrt(), df))
}

/// One point's verdict. `noise` is the pooled (s, df); `accuracy` the instrument's half-width.
pub(crate) fn verdict(prediction: f64, values: &[f64], noise: Option<(f64, u64)>, accuracy: f64, u_sim: f64) -> Verdict {
    let n = values.len().max(1) as f64;
    let mean = goalstats::mean(values);
    let e = prediction - mean;
    let tau = (TOLERANCE * mean.abs()).max(2.0 * accuracy);
    let u_b = accuracy / 3f64.sqrt();
    let Some((s, df)) = noise else {
        return Verdict { mean, e, u: f64::INFINITY, tau, kind: Kind::Undecided };
    };
    let u_a = s / n.sqrt();
    let u_val = (u_a * u_a + u_b * u_b + u_sim * u_sim).sqrt();
    // Welch–Satterthwaite with only the repeat term finite.
    let k = if u_a > 0.0 && df > 0 {
        let nu = (u_val.powi(4) / (u_a.powi(4) / df as f64)).floor().max(1.0);
        if nu > 1e6 { 1.96 } else { goalstats::t_upper(0.025, nu as u64) }
    } else {
        1.96
    };
    let u = k * u_val;
    let kind = if e.abs() + u <= tau {
        Kind::Agree
    } else if e.abs() - u > tau {
        Kind::Disagree
    } else {
        Kind::Undecided
    };
    Verdict { mean, e, u, tau, kind }
}

/// Values further than 3 s from the group's median.
pub(crate) fn outliers(values: &[f64], s: f64) -> Vec<usize> {
    if values.len() < 3 || s <= 0.0 {
        return Vec::new();
    }
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let med = v[v.len() / 2];
    values.iter().enumerate().filter(|(_, x)| (*x - med).abs() > 3.0 * s).map(|(i, _)| i).collect()
}

/// The `calibration` block: one simulation parameter changed after a disagreement.
pub(crate) fn check_calibration(body: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_str(body.trim()).map_err(|e| format!("JSON이 아닙니다: {e}"))?;
    let m = v.as_object().ok_or("JSON 객체가 아닙니다")?;
    let param = m.get("param").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()).ok_or("param(바꾼 시뮬레이션 변수 하나)이 없습니다")?;
    let num = |k: &str| m.get(k).and_then(|x| x.as_f64()).filter(|x| x.is_finite());
    let old = num("old").ok_or("old(바꾸기 전 값)가 숫자가 아닙니다")?;
    let new = num("new").ok_or("new(바꾼 값)가 숫자가 아닙니다")?;
    let range = pair(m.get("range")).ok_or("range(물리적으로 가능한 [최소, 최대])가 없습니다")?;
    Ok(json!({
        "param": cut_chars(param, 100), "file": cut_chars(m.get("file").and_then(|x| x.as_str()).unwrap_or(""), 300),
        "old": old, "new": new, "range": [range.0, range.1], "why": cut_chars(m.get("why").and_then(|x| x.as_str()).unwrap_or(""), 500),
    }))
}

/// What to do with a checked calibration.
#[derive(Debug, PartialEq)]
pub(crate) enum Calib {
    Accept,
    /// Not taken (the reason): at or outside its range.
    Refuse(String),
    /// A person decides (the reason): the jump is large.
    Ask(String),
}

pub(crate) fn judge_calibration(c: &Value) -> Calib {
    let (old, new) = (c["old"].as_f64().unwrap_or(0.0), c["new"].as_f64().unwrap_or(0.0));
    let (lo, hi) = (c["range"][0].as_f64().unwrap_or(0.0), c["range"][1].as_f64().unwrap_or(0.0));
    let eps = (hi - lo) * 1e-9;
    if new <= lo + eps || new >= hi - eps {
        return Calib::Refuse(format!("새 값 {}이 범위 [{}, {}]의 경계에 닿았거나 밖입니다", plain(new), plain(lo), plain(hi)));
    }
    if (new - old).abs() > JUMP_SHARE * (hi - lo) {
        return Calib::Ask(format!("변화 {} → {}가 범위 폭의 {}%를 넘습니다", plain(old), plain(new), (JUMP_SHARE * 100.0) as u32));
    }
    Calib::Accept
}

/// True when two setpoint maps name the same condition.
pub(crate) fn same_point(a: &Value, b: &Value) -> bool {
    match (a.as_object(), b.as_object()) {
        (Some(x), Some(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).and_then(|w| w.as_f64()) == v.as_f64()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROP: &str = r#"{"model":"Fake PSU 1","connection":"TCP 127.0.0.1:5025","manual":"fake.md","probe_cmd":"node labdesk-instrument/probe.js",
      "measure_cmd":"node labdesk-instrument/measure.js {voltage}","off_cmd":"node labdesk-instrument/off.js",
      "params":[{"name":"voltage","unit":"V","kind":"voltage","manual":[0,30],"rating":[0,12],"source":"p.3"}],
      "readings":[{"name":"current","unit":"A","kind":"current","manual":[0,3],"source":"p.3"}],
      "accuracy":0.01,"risk":"low","comm_loss":"output off after 5 s","comm_loss_source":"p.7","budget":10}"#;

    #[test]
    fn t_values_two_sided_95() {
        assert!((goalstats::t_upper(0.025, 2) - 4.303).abs() < 0.001);
        assert!((goalstats::t_upper(0.025, 4) - 2.776).abs() < 0.001);
    }

    #[test]
    fn safe_ranges() {
        assert_eq!(safe_range((0.0, 30.0), Some((0.0, 12.0))), Some((0.0, 9.6)));
        assert_eq!(safe_range((0.0, 3.0), None), Some((0.0, 2.4)));
        assert_eq!(safe_range((-10.0, 10.0), None), Some((-8.0, 8.0)));
        assert_eq!(safe_range((-10.0, -2.0), None), Some((-8.0, -2.0)));
        assert_eq!(safe_range((0.0, 5.0), Some((6.0, 9.0))), None);
        assert_eq!(safe_range((10.0, 11.0), None), None, "0.8 × 11 is below 10");
    }

    #[test]
    fn proposal_rules() {
        let p = check_proposal(PROP).unwrap();
        assert_eq!(p["params"][0]["safe"], json!([0.0, 9.6]));
        assert_eq!(p["floor"], json!(0.02));
        assert_eq!(unattended(&p), (true, String::new()));
        let high = PROP.replace("\"manual\":[0,30],\"rating\":[0,12]", "\"manual\":[0,100]");
        assert!(!unattended(&check_proposal(&high).unwrap()).0, "80 V > 42 V");
        assert!(!unattended(&check_proposal(&PROP.replace("\"unit\":\"V\"", "\"unit\":\"kV\"")).unwrap()).0, "kV is not V");
        assert!(!unattended(&check_proposal(&PROP.replace("\"kind\":\"current\"", "\"kind\":\"other\"")).unwrap()).0, "other is attended");
        let no_src = PROP.replace("\"comm_loss_source\":\"p.7\"", "\"comm_loss_source\":\"\"");
        assert!(!unattended(&check_proposal(&no_src).unwrap()).0);
        assert!(check_proposal(&PROP.replace("{voltage}", "5")).is_err(), "setpoint must go through labdesk");
        assert!(check_proposal(&PROP.replace("{voltage}", "{voltage} {gain}")).is_err(), "unknown slot");
        assert!(check_proposal(&PROP.replace("\"source\":\"p.3\"", "\"source\":\"\"")).is_err());
        assert!(check_proposal(&PROP.replace("\"low\"", "\"meh\"")).is_err());
        assert!(check_proposal(&PROP.replace("off.js", "off.js {voltage}")).is_err());
        let loose = check_proposal(&PROP.replace("\"accuracy\":0.01", "\"accuracy\":{\"value\":0.01}").replace("\"comm_loss\":\"output off after 5 s\"", "\"comm_loss\":true")).unwrap();
        assert_eq!((loose["accuracy"].as_f64(), loose["commLoss"].as_str()), (Some(0.01), Some("설명서에 있음")));
        assert_eq!(check_proposal(&PROP.replace("\"accuracy\":0.01", "\"accuracy\":\"0.02\"")).unwrap()["accuracy"], json!(0.02));
        let keyed = PROP.replace(
            r#""params":[{"name":"voltage","unit":"V","kind":"voltage","manual":[0,30],"rating":[0,12],"source":"p.3"}]"#,
            r#""params":{"voltage":{"name":"Output voltage","unit":"V","kind":"voltage","manual":[0,30],"rating":[0,12],"source":"p.3"}}"#,
        );
        assert_eq!(check_proposal(&keyed).unwrap()["params"][0]["name"], json!("voltage"), "an object keyed by the name works too");
    }

    #[test]
    fn setpoints_and_readings() {
        let p = check_proposal(PROP).unwrap();
        let lim = p["params"].as_array().unwrap().clone();
        let ok = json!({"voltage": 5.5});
        let v = check_params(ok.as_object().unwrap(), &lim).unwrap();
        assert_eq!(fill("node m.js {voltage}", &v), "node m.js 5.5");
        assert!(check_params(json!({"voltage": 9.7}).as_object().unwrap(), &lim).is_err(), "over 80% of the rating");
        assert!(check_params(json!({"voltage": -0.1}).as_object().unwrap(), &lim).is_err());
        assert!(check_params(json!({"voltage": "5; del x"}).as_object().unwrap(), &lim).is_err());
        assert!(check_params(json!({}).as_object().unwrap(), &lim).is_err());
        assert!(check_params(json!({"voltage": 1, "gain": 2}).as_object().unwrap(), &lim).is_err());
        assert_eq!(plain(1e-7), "0.0000001");
        let reads = p["readings"].as_array().unwrap().clone();
        let (val, got) = parse_run("setting\nread.current=0.5\nvalue=3.21\n", &reads).unwrap();
        assert_eq!((val, got[0].1), (3.21, 0.5));
        assert!(parse_run("value=3", &reads).is_err(), "a missing reading fails");
        assert!(over_limit(&[("current".into(), 2.5)], &reads).is_some(), "2.5 A > 2.4 A");
        assert!(over_limit(&[("current".into(), 2.3)], &reads).is_none());
    }

    #[test]
    fn verdicts() {
        // Small noise, prediction close: agree.
        let v = verdict(10.0, &[10.05], Some((0.05, 4)), 0.0, 0.0);
        assert_eq!(v.kind, Kind::Agree, "{v:?}");
        // 20% off: disagree.
        assert_eq!(verdict(12.0, &[10.0], Some((0.05, 4)), 0.0, 0.0).kind, Kind::Disagree);
        // Noise as large as the tolerance: undecided.
        assert_eq!(verdict(10.3, &[10.0], Some((0.4, 2)), 0.0, 0.0).kind, Kind::Undecided);
        // No noise estimate yet: undecided.
        assert_eq!(verdict(10.0, &[10.0], None, 0.0, 0.0).kind, Kind::Undecided);
        // Near zero: the floor 2 × accuracy keeps τ open.
        let z = verdict(0.001, &[0.0], Some((0.0001, 4)), 0.01, 0.0);
        assert!((z.tau - 0.02).abs() < 1e-12 && z.kind == Kind::Agree, "{z:?}");
        assert_eq!(pooled(&[vec![1.0, 1.2, 0.8], vec![5.0]]).map(|p| p.1), Some(2));
        assert_eq!(outliers(&[1.0, 1.01, 1.5], 0.01), vec![2]);
    }

    #[test]
    fn calibration_rules() {
        let c = |old: f64, new: f64| check_calibration(&format!(r#"{{"param":"loss","old":{old},"new":{new},"range":[0,1]}}"#)).unwrap();
        assert_eq!(judge_calibration(&c(0.2, 0.3)), Calib::Accept);
        assert!(matches!(judge_calibration(&c(0.2, 1.0)), Calib::Refuse(_)));
        assert!(matches!(judge_calibration(&c(0.2, 0.0)), Calib::Refuse(_)));
        assert!(matches!(judge_calibration(&c(0.2, 0.6)), Calib::Ask(_)));
        assert!(check_calibration(r#"{"param":"x","old":1,"new":2}"#).is_err());
        assert!(same_point(&json!({"v":1.0}), &json!({"v":1})));
        assert!(!same_point(&json!({"v":1.0}), &json!({"v":2})));
        let r = check_request(r#"{"points":[{"params":{"voltage":5},"prediction":3.2}],"purpose":"final"}"#).unwrap();
        assert_eq!(r["final"], json!(true));
        assert!(check_request(r#"{"points":[]}"#).is_err());
        assert_eq!(placeholders("a {x} {y} {x}"), vec!["x", "y"]);
        assert!(is_night(23) && is_night(3) && !is_night(7) && !is_night(21));
    }
}
