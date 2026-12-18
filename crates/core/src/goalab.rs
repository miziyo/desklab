//! Goal loop result check (46번, changed by 4-41). The draft's `show_cmd` makes results
//! (pictures, videos, text or tables). Item 4-41 (user decision 2026-11-27): no person picks any
//! more. When a draft passes its check, Opus 5.5 looks at up to 10 pairs of example results and
//! picks the better side; labdesk compares the picks with the evaluation's scores.
//! - 3 or more mismatches out of 10 (30% of the counted pairs): the agent drafts again, at most
//!   twice; after that the loop starts with one warning line. "same" picks and tied scores are
//!   not counted. Nothing is asked during the loop.
//! - The model sees the files under neutral names and never the scores.
//! - Results: at most 50 MB per round; only pictures, videos, text and tables are kept.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{ConnectInfo, Path as UrlPath, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::Value;

use super::AppState;

pub(crate) const PAIRS_PER_SET: usize = 10;
/// About one repeated pair per set of ten.
pub(crate) const REPEATS_PER_SET: usize = 1;
pub(crate) const MISMATCH_SHARE: f64 = 0.3;
/// Item 4-41: the model that judges the pairs (user decision: Opus 5.5, never Fable).
pub(crate) const JUDGE_MODEL: &str = "anthropic/claude-opus-5-5";
/// New drafts asked because of the model's judgement, before the loop starts anyway.
pub(crate) const JUDGE_REDRAFTS: u64 = 2;
/// Marks a judge prompt (the fake agent answers it in tests).
pub(crate) const JUDGE_MARK: &str = "<<LABDESK-GOAL-PAIRS>>";
pub(crate) const ART_MAX_BYTES: u64 = 50 << 20;
const ART_EXTS: [&str; 10] = ["png", "jpg", "jpeg", "gif", "webp", "svg", "mp4", "md", "txt", "csv"];

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Item {
    pub key: String,
    pub score: f64,
}

fn tied(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-12 * a.abs().max(b.abs()).max(1.0)
}

fn same_pair(p: &(String, String), q: &(String, String)) -> bool {
    (p.0 == q.0 && p.1 == q.1) || (p.0 == q.1 && p.1 == q.0)
}

/// Stable left/right order of a pair, so the better-scored side is not always on one side.
fn ordered(a: &str, b: &str) -> (String, String) {
    let mut h: u64 = 0xcbf29ce484222325;
    for byte in a.bytes().chain([0]).chain(b.bytes()) {
        h ^= byte as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    let (x, y) = if a <= b { (a, b) } else { (b, a) };
    if h & 1 == 0 { (x.to_owned(), y.to_owned()) } else { (y.to_owned(), x.to_owned()) }
}

/// New pairs among `items` (closest scores first, ties left out, pairs asked before left out),
/// plus up to `REPEATS_PER_SET` earlier pairs when `repeat` is on. At most `max` pairs.
/// Pairs closer than `min_gap` are not asked: the evaluation itself calls them the same.
pub(crate) fn pick_pairs(items: &[Item], asked: &[(String, String)], max: usize, repeat: bool, min_gap: f64) -> Vec<(String, String)> {
    let mut cands: Vec<(f64, (String, String))> = Vec::new();
    for i in 0..items.len() {
        for j in i + 1..items.len() {
            let (a, b) = (&items[i], &items[j]);
            if tied(a.score, b.score) || (a.score - b.score).abs() < min_gap {
                continue;
            }
            let pair = ordered(&a.key, &b.key);
            if asked.iter().any(|q| same_pair(q, &pair)) {
                continue;
            }
            cands.push(((a.score - b.score).abs(), pair));
        }
    }
    cands.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal).then_with(|| x.1.cmp(&y.1)));
    let repeats: Vec<(String, String)> = if repeat {
        // The earliest pairs first: they are the ones furthest back in memory.
        let mut seen: Vec<(String, String)> = Vec::new();
        for q in asked {
            if !seen.iter().any(|s| same_pair(s, q)) && items.iter().any(|i| i.key == q.0) && items.iter().any(|i| i.key == q.1) {
                seen.push(q.clone());
            }
        }
        seen.into_iter().take(REPEATS_PER_SET).collect()
    } else {
        Vec::new()
    };
    let room = max.saturating_sub(repeats.len());
    let mut out: Vec<(String, String)> = cands.into_iter().take(room).map(|c| c.1).collect();
    // A repeat goes in the middle, not at the end where it would stand out.
    for (k, r) in repeats.into_iter().enumerate() {
        let at = (out.len() / 2 + k).min(out.len());
        // Swap sides on a repeat, so it is not recognised by position.
        out.insert(at, (r.1, r.0));
    }
    out
}

/// The side the evaluation prefers: "a", "b" or None for a tie.
pub(crate) fn eval_pick(score_a: f64, score_b: f64, maximize: bool) -> Option<&'static str> {
    if tied(score_a, score_b) {
        return None;
    }
    Some(if (score_a > score_b) == maximize { "a" } else { "b" })
}

/// (counted pairs, indices of mismatches) for a set of answered pairs. Each pair is
/// (score a, score b, choice: "a" | "b" | "same").
pub(crate) fn agreement(pairs: &[(f64, f64, String)], maximize: bool) -> (usize, Vec<usize>) {
    let mut counted = 0;
    let mut bad = Vec::new();
    for (i, (sa, sb, choice)) in pairs.iter().enumerate() {
        let Some(better) = eval_pick(*sa, *sb, maximize) else { continue };
        if choice != "a" && choice != "b" {
            continue;
        }
        counted += 1;
        if choice != better {
            bad.push(i);
        }
    }
    (counted, bad)
}

/// Mismatches at or above this many pause the loop (3 of 10).
pub(crate) fn mismatch_limit(counted: usize) -> usize {
    ((counted as f64 * MISMATCH_SHARE).ceil() as usize).max(1)
}

/// Files the model can look at (a video it cannot).
pub(crate) fn viewable(name: &str) -> bool {
    ext_of(name) != "mp4"
}

/// The judge's question. `pairs` holds, per pair, the absolute paths of side A's and side B's
/// files (neutral names). No score is given, so the picks do not follow the numbers.
pub(crate) fn judge_prompt(objective: &str, metric: &str, maximize: bool, unit: &str, pairs: &[(Vec<String>, Vec<String>)]) -> String {
    let mut t = format!(
        "{JUDGE_MARK}\n너는 연구 결과를 비교하는 검토자다. 사람 대신 결과물을 보고 더 나은 쪽을 고른다.\n\
         목표: {}\n평가 지표: {}{} ({}). 점수는 알려 주지 않는다. 결과물만 보고 판단한다.\n\n\
         쌍마다 A와 B의 파일을 읽기 도구로 직접 열어 본다 (그림은 그림으로, 글과 표는 내용으로). \
         목표에 비추어 어느 쪽 결과가 더 나은지 고른다. 정말 차이를 판단할 수 없으면 same이라고 한다. \
         파일을 고치거나 명령을 돌리지 않는다.\n\n",
        objective.trim(),
        metric,
        if unit.is_empty() { String::new() } else { format!(" [{unit}]") },
        if maximize { "클수록 좋음" } else { "작을수록 좋음" },
    );
    for (i, (a, b)) in pairs.iter().enumerate() {
        t.push_str(&format!("{}번 쌍\n- A: {}\n- B: {}\n", i + 1, a.join(", "), b.join(", ")));
    }
    t.push_str(&format!(
        "\n답 끝에 JSON 객체 하나만 둔다: {{\"picks\":[{{\"pair\":1,\"better\":\"A\",\"why\":\"한 줄\"}}]}}. \
         better는 \"A\", \"B\", \"same\" 중 하나다. {}개 쌍 모두 답한다.",
        pairs.len()
    ));
    t
}

/// The judge's picks per pair ("a", "b", "same", or "" when the pair has no readable pick).
/// None when the answer has no `picks` object at all.
pub(crate) fn parse_judge(text: &str, n: usize) -> Option<Vec<String>> {
    let starts: Vec<usize> = text.match_indices('{').map(|(i, _)| i).collect();
    let v = starts.iter().rev().find_map(|&i| {
        let v: Value = serde_json::Deserializer::from_str(&text[i..]).into_iter::<Value>().next()?.ok()?;
        v.get("picks").and_then(|p| p.as_array()).is_some().then_some(v)
    })?;
    let mut out = vec![String::new(); n];
    for p in v["picks"].as_array().into_iter().flatten() {
        let Some(k) = p["pair"].as_u64().map(|k| k as usize).filter(|k| (1..=n).contains(k)) else { continue };
        let pick = match p["better"].as_str().map(|s| s.trim().to_lowercase()).as_deref() {
            Some("a") => "a",
            Some("b") => "b",
            Some("same") => "same",
            _ => continue,
        };
        if out[k - 1].is_empty() {
            out[k - 1] = pick.to_owned();
        }
    }
    Some(out)
}

// --- Results on disk -------------------------------------------------------------------------

pub(crate) fn art_dir(state: &AppState, session: &str, goal: &str, key: &str) -> PathBuf {
    state.data_dir.join("goal-artifacts").join(session).join(goal).join(key)
}

pub(crate) fn valid_segment(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub(crate) fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 200 && !s.starts_with('.') && !s.contains(['/', '\\', ':', '\0']) && !s.contains("..")
}

fn ext_of(name: &str) -> String {
    Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Keep the result files a show command wrote: allowed kinds only, top level only, 50 MB in
/// name order. Others are deleted. Returns the kept names.
pub(crate) fn keep_results(dir: &Path) -> Vec<String> {
    let mut files: Vec<(String, u64)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let ok = path.is_file() && valid_name(&name) && ART_EXTS.contains(&ext_of(&name).as_str());
            if ok {
                files.push((name, e.metadata().map(|m| m.len()).unwrap_or(u64::MAX)));
            } else if path.is_dir() {
                let _ = std::fs::remove_dir_all(&path);
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    files.sort();
    let mut total = 0u64;
    let mut kept = Vec::new();
    for (name, size) in files {
        if total.saturating_add(size) <= ART_MAX_BYTES && kept.len() < 20 {
            total += size;
            kept.push(name);
        } else {
            let _ = std::fs::remove_file(dir.join(&name));
        }
    }
    kept
}

/// GET /goalart/{session}/{goal}/{key}/{name}: a result file of the goal loop.
pub(crate) async fn artifact_file(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    UrlPath((session, goal, key, name)): UrlPath<(String, String, String, String)>,
    headers: HeaderMap,
) -> Response {
    if !super::known_host(&headers) || !super::authorized(&state, peer, &headers, None) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !valid_segment(&session) || !valid_segment(&goal) || !valid_segment(&key) || !valid_name(&name) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = art_dir(&state, &session, &goal, &key).join(&name);
    let ext = ext_of(&name);
    if ext == "mp4" {
        return crate::film::serve_file(&path, super::header_str(&headers, "range")).await;
    }
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "md" | "txt" | "csv" => "text/plain; charset=utf-8",
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let Ok(meta) = tokio::fs::metadata(&path).await else { return StatusCode::NOT_FOUND.into_response() };
    if meta.len() > ART_MAX_BYTES {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(bytes) = tokio::fs::read(&path).await else { return StatusCode::NOT_FOUND.into_response() };
    let mut resp = bytes.into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    // Agent-made files: no scripts, even in an SVG opened on its own.
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("sandbox; default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=3600"));
    resp
}

/// Items for pair picking from scored result keys.
pub(crate) fn items(scores: &BTreeMap<String, f64>, have: &BTreeMap<String, Vec<String>>) -> Vec<Item> {
    scores
        .iter()
        .filter(|(k, v)| v.is_finite() && have.get(*k).is_some_and(|f| !f.is_empty()))
        .map(|(k, v)| Item { key: k.clone(), score: *v })
        .collect()
}

/// True when `text` shows the score `v` as a number of its own, written with a decimal point
/// and 3 or more significant digits (whole numbers are too common in data to tell). Result
/// files must not show the score, or the picks follow the number.
pub(crate) fn score_shown(text: &str, v: f64, min_digits: usize) -> bool {
    if !v.is_finite() {
        return false;
    }
    let mut forms: Vec<String> = Vec::new();
    for d in 1..=6 {
        let f = format!("{v:.d$}");
        let f = f.trim_end_matches('0');
        if f.ends_with('.') {
            continue;
        }
        let digits = f.trim_start_matches(['-', '0', '.']).chars().filter(|c| c.is_ascii_digit()).count();
        if digits >= min_digits && !forms.iter().any(|x| x == f) {
            forms.push(f.to_owned());
        }
    }
    let b = text.as_bytes();
    let digit = |i: usize| b.get(i).is_some_and(|c| c.is_ascii_digit());
    forms.iter().any(|f| {
        text.match_indices(f.as_str()).any(|(i, m)| {
            let j = i + m.len();
            // A digit or point just before, or a digit (or point and digit) just after: another number.
            let before = i > 0 && (digit(i - 1) || b[i - 1] == b'.');
            let after = digit(j) || (b.get(j) == Some(&b'.') && digit(j + 1));
            !before && !after
        })
    })
}

/// The text result files of a key, read for the score check: (svg, md and txt; csv tables).
/// Tables hold many data numbers, so they are checked with more digits.
pub(crate) fn text_results(dir: &Path) -> (String, String) {
    let (mut prose, mut tables) = (String::new(), String::new());
    let mut names: Vec<String> = std::fs::read_dir(dir).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    names.sort();
    for name in names {
        let lower = name.to_ascii_lowercase();
        let into = if lower.ends_with(".csv") {
            &mut tables
        } else if [".svg", ".md", ".txt"].iter().any(|e| lower.ends_with(e)) {
            &mut prose
        } else {
            continue;
        };
        if let Ok(t) = std::fs::read_to_string(dir.join(&name)) {
            into.push_str(&t);
            into.push('\n');
        }
    }
    (prose, tables)
}

/// True when the result files show the score.
pub(crate) fn results_show_score(texts: &(String, String), v: f64) -> bool {
    score_shown(&texts.0, v, 3) || score_shown(&texts.1, v, 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_in_results() {
        assert!(score_shown("RMSE: 0.4236", 0.4236, 3));
        assert!(score_shown("<text>RMSE 0.424</text>", 0.4236, 3));
        assert!(score_shown("score=13.56 mm", 13.563, 3));
        assert!(score_shown("오차 -0.4236", -0.4236, 3));
        assert!(score_shown("값 12.5.", 12.5, 3), "a full stop after the number");
        assert!(!score_shown("x,y\n-4,-9.2432\n", 0.4236, 3));
        assert!(!score_shown("10.42361", 0.4236, 3), "part of another number");
        assert!(!score_shown("0.42369", 0.4236, 3), "part of a longer number");
        assert!(!score_shown("n = 123", 123.0, 3), "whole numbers are not checked");
        assert!(!score_shown("value 7.5", 7.5, 3), "too few digits to tell");
        // Tables: a data cell like 13.6 is not taken for the score 13.563; 13.56 or more digits is.
        let t = (String::new(), "x,y\n1,13.6\n".to_owned());
        assert!(!results_show_score(&t, 13.563));
        let t = (String::new(), "x,y,rmse\n1,2,13.563\n".to_owned());
        assert!(results_show_score(&t, 13.563));
    }

    fn it(k: &str, s: f64) -> Item {
        Item { key: k.into(), score: s }
    }

    #[test]
    fn pairs_closest_first_without_ties_or_repeats() {
        let items = vec![it("a", 1.0), it("b", 1.1), it("c", 5.0), it("d", 1.1)];
        let p = pick_pairs(&items, &[], 10, false, 0.0);
        // b-d tie is left out: 5 pairs remain; the closest (a-b or a-d, 0.1 apart) come first.
        assert_eq!(p.len(), 5);
        let first: Vec<&str> = vec![p[0].0.as_str(), p[0].1.as_str()];
        assert!(first.contains(&"a"));
        assert!(!p.iter().any(|q| same_pair(q, &("b".into(), "d".into()))));
        // Asked pairs are not asked as new ones; one repeat comes back with sides swapped.
        let asked = vec![("a".to_owned(), "b".to_owned())];
        let p2 = pick_pairs(&items, &asked, 10, true, 0.0);
        assert_eq!(p2.iter().filter(|q| same_pair(q, &asked[0])).count(), 1);
        assert!(p2.contains(&("b".to_owned(), "a".to_owned())));
        assert!(pick_pairs(&items, &[], 3, false, 0.0).len() == 3);
        // Four items give at most six pairs.
        let four = vec![it("w", 1.0), it("x", 2.0), it("y", 3.0), it("z", 4.0)];
        assert_eq!(pick_pairs(&four, &[], 10, false, 0.0).len(), 6);
        // Pairs closer than the minimum difference are not asked.
        let close = vec![it("a", 1.0), it("b", 1.05), it("c", 2.0)];
        let p3 = pick_pairs(&close, &[], 10, false, 0.1);
        assert_eq!(p3.len(), 2);
        assert!(p3.iter().all(|(x, y)| x == "c" || y == "c"), "a-b (gap 0.05) is skipped: {p3:?}");
    }

    #[test]
    fn agreement_and_limits() {
        let pairs = vec![(2.0, 1.0, "a".to_owned()), (2.0, 1.0, "b".to_owned()), (1.0, 1.0, "a".to_owned()), (3.0, 4.0, "same".to_owned()), (3.0, 4.0, "b".to_owned())];
        let (counted, bad) = agreement(&pairs, true);
        assert_eq!((counted, bad), (3, vec![1]));
        let (counted_min, bad_min) = agreement(&pairs, false);
        assert_eq!((counted_min, bad_min.len()), (3, 2));
        assert_eq!(mismatch_limit(10), 3);
        assert_eq!(mismatch_limit(6), 2);
        assert_eq!(mismatch_limit(1), 1);
        assert_eq!(eval_pick(1.0, 1.0, true), None);
    }

    #[test]
    fn judge_prompt_and_answer() {
        let p = judge_prompt("저항을 낮춘다", "ohm", false, "Ω", &[(vec!["/r/pair1/A/1.png".into()], vec!["/r/pair1/B/1.png".into()])]);
        assert!(p.starts_with(JUDGE_MARK) && p.contains("작을수록 좋음") && p.contains("/r/pair1/B/1.png") && p.contains("1개 쌍"));
        let ans = "봤다.\n{\"picks\":[{\"pair\":2,\"better\":\"b\"},{\"pair\":1,\"better\":\"A\",\"why\":\"x\"},{\"pair\":1,\"better\":\"B\"},{\"pair\":9,\"better\":\"A\"},{\"pair\":3,\"better\":\"maybe\"}]}";
        assert_eq!(parse_judge(ans, 3), Some(vec!["a".to_owned(), "b".to_owned(), String::new()]));
        assert_eq!(parse_judge("{\"picks\":[{\"pair\":1,\"better\":\"same\"}]} 끝", 1), Some(vec!["same".to_owned()]));
        assert_eq!(parse_judge("모르겠다 {\"x\":1}", 1), None);
        assert!(viewable("a.png") && viewable("t.md") && !viewable("v.mp4"));
    }

    #[test]
    fn names_and_results() {
        assert!(valid_segment("ex-0") && valid_segment("r12") && !valid_segment("../x") && !valid_segment(""));
        assert!(valid_name("plot 1.png") && valid_name("결과.md") && !valid_name("../a.png") && !valid_name(".env") && !valid_name("a/b.png"));
        let dir = std::env::temp_dir().join(format!("labdesk-goalab-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.png"), b"x").unwrap();
        std::fs::write(dir.join("b.md"), b"# t").unwrap();
        std::fs::write(dir.join("c.exe"), b"x").unwrap();
        let kept = keep_results(&dir);
        assert_eq!(kept, vec!["a.png".to_owned(), "b.md".to_owned()]);
        assert!(!dir.join("c.exe").exists() && !dir.join("sub").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
