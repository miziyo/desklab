//! Item 54: stalls (a child of goal.rs).
//!
//! Two concluded rounds in a row with nothing kept make a stall. At a stall the review model
//! (the same as the cause review's) reads the whole journal and proposes three untried
//! directions; the next rounds take two of their three candidates from them and one freely. A
//! second stall brings a second proposal. A stall after the second proposal brings the problem
//! review: the model checks the objective, the evaluation, the data and the journal against each
//! other and leaves one card ("제안대로 목표 고치기", "끝"). The loop does not wait for it (the
//! user may be asleep): it goes on with the same objective, and the stall cycle starts again. The
//! objective change can be clicked later; the next round message built after it carries the new
//! text. An adoption resets everything. Not used with an instrument (calibration rounds).
//!
//! Item 4-43: the problem review's issues go into the next round messages and proposals, and the
//! proposals see the evaluation. Rounds where every candidate scored within the minimum meaningful
//! difference of the best (the evaluation did not move in any way that counts) bring the problem
//! review first. The real-model test of 2026-11-28 showed that exact equality never happens when
//! candidates change the model: values differed in the fourth digit. When the review finds no way
//! left to improve with this evaluation, the loop ends with "성과 없음" (the user's decision of 2026-11-27,
//! which replaced "never end early on stalls"). Otherwise the caps end it, and the end card says
//! how long it stalled and how many proposals it got.

use super::*;

/// Rounds in a row with nothing kept that make a stall.
pub(super) const STALL: u64 = 2;
/// Proposals before the problem review.
const PROPOSALS: u64 = 2;
/// The start of each other text file shown to the problem review.
const HEAD_LINES: usize = 40;
const HEAD_FILES: usize = 6;
const HEAD_EXTS: &[&str] = &["csv", "tsv", "txt", "json", "dat", "js", "mjs", "py", "m", "yaml", "yml", "toml", "md", "r", "jl"];

/// True when every measured candidate is within the minimum meaningful difference of the best
/// (within rounding when there is none). No measured value is not flat.
pub(super) fn flat_round(vals: &[f64], best: f64, min_diff: f64) -> bool {
    let tol = (1e-12 * best.abs().max(1.0)).max(if min_diff.is_finite() { min_diff } else { 0.0 });
    !vals.is_empty() && vals.iter().all(|v| v.is_finite() && (v - best).abs() <= tol)
}

/// Count a concluded round. `flat`: see `flat_round`.
pub(super) fn count(g: &mut Goal, keep: bool, flat: bool) {
    if inst_approved(g) {
        return;
    }
    if keep {
        g.stall = 0;
        g.flat = 0;
        g.proposals = 0;
        g.proposal = None;
    } else {
        g.stall += 1;
        g.flat = if flat { g.flat + 1 } else { 0 };
    }
}

/// Before the next round: a stall brings a proposal, or the problem review after two. False when
/// the loop now waits for a person.
pub(super) async fn check(state: &Arc<AppState>, s: &Arc<Session>) -> bool {
    let Some(g) = load(s) else { return false };
    if inst_approved(&g) || g.stall < STALL {
        return true;
    }
    // Item 4-43: a flat evaluation is a problem for the review, not for new directions.
    if g.proposals < PROPOSALS && g.flat < STALL {
        propose(state, s, &g).await;
        return true;
    }
    review_problem(state, s, &g).await
}

/// Item 4-51: through review_ask (the automatic other-company reviewer falls back when it fails).
/// The model passed is the one the record shows; after a fallback the next question uses the new one.
async fn ask(state: &Arc<AppState>, s: &Arc<Session>, kind: &'static str, _model: Option<&str>, prompt: &str) -> Result<String, String> {
    super::review_ask(state, s, kind, prompt).await.map(|(text, _)| text)
}

async fn propose(state: &Arc<AppState>, s: &Arc<Session>, g: &Goal) {
    let model = review_model(state, s).await;
    let (dir, locks, eval) = (g.dir.clone(), g.locks.clone(), g.eval.clone());
    let evals = tokio::task::spawn_blocking(move || gate_files(&dir, &locks, &eval)).await.unwrap_or_default();
    let prompt = gr::propose_prompt(&g.objective, &g.metric, g.direction(), &g.unit, g.baseline, g.best, g.best_round, g.round, &journal_section(g, ""), &g.proposal_log, &evals, &issues(g));
    let mut last = String::from("제안 답의 형식이 틀렸습니다");
    for _ in 0..2 {
        match ask(state, s, "goal_propose", model.as_deref(), &prompt).await {
            Ok(text) => {
                if let Some(items) = gr::parse_proposals(&text) {
                    let n = g.proposal_log.len() as u64 + 1;
                    let p = json!({ "n": n, "round": g.round, "items": items, "model": model });
                    // A pause or an end during the question wins: the stall stays and a resume asks again.
                    let mut applied = false;
                    modify(state, s, |g| {
                        if g.status != "running" {
                            return;
                        }
                        applied = true;
                        g.stall = 0;
                        g.proposals += 1;
                        g.proposal = Some(p.clone());
                        g.proposal_log.push(p.clone());
                    })
                    .await;
                    if !applied {
                        return;
                    }
                    let hyps: Vec<String> = items.iter().enumerate().map(|(i, x)| format!("{}. {}", i + 1, x["hypothesis"].as_str().unwrap_or(""))).collect();
                    journal_extra(state, s, g.round, format!("정체 뒤 {n}차 방향 제안 ({}): {}", model.as_deref().unwrap_or("기본 모델"), hyps.join(" / "))).await;
                    card(state, s, "proposal", json!({ "round": g.round, "n": n, "items": items, "model": model })).await;
                    return;
                }
                last = format!("제안 답의 형식이 틀렸습니다: {}", cut_chars(text.trim(), 200));
            }
            Err(e) => last = e,
        }
    }
    // No proposal: the loop goes on and asks again after the next stall.
    if !load(s).is_some_and(|g| g.status == "running") {
        return;
    }
    modify(state, s, |g| g.stall = 0).await;
    journal_extra(state, s, g.round, format!("방향 제안을 받지 못함: {}", cut_chars(&last, 300))).await;
}

/// The issues of the last problem review ("" none).
fn issues(g: &Goal) -> Vec<String> {
    g.redefine.as_ref().and_then(|r| r["issues"].as_array()).into_iter().flatten().filter_map(|x| x.as_str()).map(str::to_owned).collect()
}

/// The evaluation files (locked ones and the files they use, as for the draft gate), the folder's
/// files and the start of the other text files.
fn problem_files(g: &Goal) -> (Vec<(String, String)>, Vec<(String, u64)>, Vec<(String, String)>) {
    let dir = PathBuf::from(&g.dir);
    let evals = gate_files(&g.dir, &g.locks, &g.eval);
    let locks: Vec<String> = evals.iter().map(|(n, _)| n.clone()).collect();
    let files = cand::walk(&dir);
    let heads: Vec<(String, String)> = files
        .iter()
        .filter(|(name, len)| {
            let ext = Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            *len <= 2 << 20 && HEAD_EXTS.contains(&ext.as_str()) && !locks.contains(name)
        })
        .take(HEAD_FILES)
        .filter_map(|(name, _)| {
            let b = std::fs::read(dir.join(name)).ok()?;
            let text = String::from_utf8_lossy(&b);
            let mut head: Vec<&str> = text.lines().take(HEAD_LINES).collect();
            let more = text.lines().count().saturating_sub(HEAD_LINES);
            let tail = format!("(그 밖에 {more}줄)");
            if more > 0 {
                head.push(&tail);
            }
            Some((name.clone(), head.join("\n")))
        })
        .collect();
    (evals, files, heads)
}

async fn review_problem(state: &Arc<AppState>, s: &Arc<Session>, g: &Goal) -> bool {
    let model = review_model(state, s).await;
    let g2 = g.clone();
    let (evals, files, heads) = tokio::task::spawn_blocking(move || problem_files(&g2)).await.unwrap_or_default();
    let prompt = gr::redefine_prompt(
        &g.objective,
        &g.eval,
        &g.metric,
        g.direction(),
        &g.unit,
        g.target,
        g.baseline,
        g.best,
        g.best_round,
        g.round,
        &evals,
        &files,
        &heads,
        &journal_section(g, ""),
        &g.proposal_log,
    );
    let mut last = String::from("재검토 답의 형식이 틀렸습니다");
    for _ in 0..2 {
        match ask(state, s, "goal_redefine", model.as_deref(), &prompt).await {
            Ok(text) => {
                if let Some(mut r) = gr::parse_redefine(&text) {
                    let round = g.round;
                    r["round"] = json!(round);
                    r["model"] = json!(model);
                    r["current"] = json!(g.objective);
                    let same = r["objective"].as_str().unwrap_or("").trim().is_empty() || r["objective"].as_str().unwrap_or("").trim() == g.objective.trim();
                    r["sameObjective"] = json!(same);
                    let n = r["issues"].as_array().map_or(0, Vec::len);
                    r["auto"] = json!(true);
                    let stop = r["improvable"] == false;
                    // A pause or an end during the question wins: the stall stays and a resume asks again.
                    let mut applied = false;
                    modify(state, s, |g| {
                        if g.status != "running" {
                            return;
                        }
                        applied = true;
                        // The loop goes on with the same objective; the card stays for later.
                        g.redefine = Some(r.clone());
                        g.redefines += 1;
                        g.stall = 0;
                        g.flat = 0;
                        g.proposals = 0;
                    })
                    .await;
                    if !applied {
                        return false;
                    }
                    journal_extra(
                        state,
                        s,
                        round,
                        format!(
                            "문제 재검토 ({}): 문제 {n}개{}. {}",
                            model.as_deref().unwrap_or("기본 모델"),
                            if same { ", 목표 글 고칠 것 없음" } else { ", 목표 글 고침 제안" },
                            if stop { "지금 평가로는 더 나아질 길이 없다고 판단해 끝냄" } else { "목표 글을 그대로 두고 이어 감" }
                        ),
                    )
                    .await;
                    let why = r["stopWhy"].as_str().unwrap_or("").trim().to_owned();
                    if stop {
                        // The goal ends right after this card: no buttons on it.
                        r["ended"] = json!(true);
                    }
                    card(state, s, "redefine", r).await;
                    if stop {
                        // Item 4-43: no way left with this evaluation: "성과 없음" instead of using up the rounds.
                        let reason = if why.is_empty() { "성과 없음: 문제 재검토가 지금 평가로는 더 나아질 길이 없다고 판단했습니다".to_owned() } else { format!("성과 없음: 문제 재검토가 지금 평가로는 더 나아질 길이 없다고 판단했습니다. {}", cut_chars(&why, 400)) };
                        finish(state, s, "done", &reason).await;
                        return false;
                    }
                    return true;
                }
                last = format!("재검토 답의 형식이 틀렸습니다: {}", cut_chars(text.trim(), 200));
            }
            Err(e) => last = e,
        }
    }
    if !load(s).is_some_and(|g| g.status == "running") {
        return false;
    }
    modify(state, s, |g| g.stall = 0).await;
    journal_extra(state, s, g.round, format!("문제 재검토를 받지 못함: {}", cut_chars(&last, 300))).await;
    true
}

/// The card's review, while the goal is active. `waiting_only`: a goal saved while it waited on
/// the card (before the loop went on by itself).
fn pending(g: &Goal, round: Option<u64>, waiting_only: bool) -> Result<Value, String> {
    let ok = if waiting_only { g.status == "waiting" } else { g.active() };
    let r = g.redefine.clone().filter(|_| ok).ok_or("이 문제 재검토는 이미 처리했거나, 목표가 끝났습니다")?;
    if round.is_some() && r["round"].as_u64() != round {
        return Err("이 카드는 지난 문제 재검토의 것입니다. 가장 새 재검토 카드를 쓰세요.".into());
    }
    Ok(r)
}

/// "제안대로 목표 고치기": only the objective text changes. The journal and the budget go on. The
/// loop may be running: the next round message built after this carries the new text.
pub(super) async fn apply(state: &Arc<AppState>, s: &Arc<Session>, round: Option<u64>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    let r = pending(&g, round, false)?;
    if r["sameObjective"] == true {
        return Err("제안된 목표 글이 지금 글과 같습니다. 바꿀 것이 없습니다.".into());
    }
    let new = cut_chars(r["objective"].as_str().unwrap_or("").trim(), OBJECTIVE_MAX);
    let old = g.objective.clone();
    let was_waiting = g.status == "waiting";
    modify(state, s, |g| {
        g.objective = new.clone();
        g.redefine = None;
        g.stall = 0;
        g.flat = 0;
        g.proposals = 0;
        g.proposal = None;
        if was_waiting {
            run_again(g);
        }
        g.next_note = format!("문제 재검토 뒤 사람이 목표 글을 바꿨습니다. 위의 목표가 새 글입니다. 이전 글: {}", cut_chars(&old, 300));
    })
    .await;
    journal_extra(state, s, r["round"].as_u64().unwrap_or(g.round), format!("사람이 목표 글을 바꿈: {}", cut_chars(&new, 200))).await;
    info(state, s, "🎯 목표 글을 바꿨습니다. 다음에 보내는 회차 메시지부터 새 글을 씁니다.").await;
    if was_waiting {
        finish_or_next(state, s).await;
    }
    Ok(())
}

/// "그대로 계속": the objective stays; the stall count starts again.
/// Kept for a goal saved while it waited on the card (older versions).
pub(super) async fn keep(state: &Arc<AppState>, s: &Arc<Session>, round: Option<u64>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    let r = pending(&g, round, true)?;
    modify(state, s, |g| {
        g.redefine = None;
        g.stall = 0;
        g.flat = 0;
        g.proposals = 0;
        run_again(g);
    })
    .await;
    journal_extra(state, s, r["round"].as_u64().unwrap_or(g.round), "사람이 목표 글을 그대로 두고 계속함".to_owned()).await;
    info(state, s, "🎯 목표 글을 그대로 두고 목표 순환을 이어갑니다.").await;
    finish_or_next(state, s).await;
    Ok(())
}

/// The proposal part of a round message ("" without a proposal or a problem review in force).
pub(super) fn rules(g: &Goal) -> String {
    if inst_approved(g) {
        return String::new();
    }
    // Item 4-43: the last problem review's issues stay in the round messages until the next review
    // or an objective change (the card keeps the review for its button).
    let mut found = String::new();
    let iss = issues(g);
    if !iss.is_empty() {
        let after = g.redefine.as_ref().and_then(|r| r["round"].as_u64()).unwrap_or(0);
        found = format!("\n문제 재검토 ({after}회차 뒤)가 찾은 문제 (이번 개선안은 이 문제를 피하거나 풀어 간다):\n");
        for i in &iss {
            found.push_str(&format!("- {}\n", cut_chars(i, 600)));
        }
    }
    let Some(p) = g.proposal.as_ref() else { return found };
    let n = p["n"].as_u64().unwrap_or(1);
    let after = p["round"].as_u64().unwrap_or(0);
    let mut t = found;
    t.push_str(&format!("\n방향 제안 ({n}차):\n개선 없는 회차가 {STALL}번 이어졌다. 그래서 {after}회차 뒤에 검토 모델이 일지 전체를 읽었다. 아래는 아직 해 보지 않은 방향이다.\n"));
    for (i, item) in p["items"].as_array().into_iter().flatten().enumerate() {
        t.push_str(&format!("{}\n", gr::proposal_line(i, item)));
    }
    let cands = g.cand_round == g.round;
    if cands {
        t.push_str(
            "제안 규칙:\n\
             1. 후보 3개 가운데 2개는 위 제안에서 고른다. 두 후보는 서로 다른 제안을 따른다.\n\
             2. 나머지 1개는 자유롭게 정한다.\n\
             3. 각 후보의 journal 블록에 proposal 키를 넣는다. 값은 따른 제안 번호(\"1\", \"2\", \"3\")나 \"자유\"다.\n",
        );
    } else {
        t.push_str(
            "제안 규칙:\n\
             1. 이번 개선안은 위 제안 하나에서 고른다.\n\
             2. journal 블록에 proposal 키를 넣는다. 값은 따른 제안 번호(\"1\", \"2\", \"3\")다.\n",
        );
    }
    // The last round under this proposal followed it too little.
    let prev = g.round.saturating_sub(1);
    if prev > after {
        let rows: Vec<&Value> = g.journal.iter().filter(|x| x["round"].as_u64() == Some(prev)).collect();
        let followed = rows.iter().filter(|x| matches!(x["proposal"].as_str(), Some("1" | "2" | "3"))).count();
        let was_cands = rows.iter().any(|x| x["cand"].is_string());
        let need = if was_cands { 2 } else { 1 };
        if !rows.is_empty() && followed < need {
            t.push_str(&format!(
                "지난 {prev}회차에는 제안을 따른 {} {followed}개였다. 이번에는 위 규칙대로 제안을 따른다.\n",
                if was_cands { "후보가" } else { "개선안이" }
            ));
        }
    }
    t
}

/// "마지막 개선 뒤 정체 N회차, 방향 제안 M번" for the end card and the journal file.
pub(super) fn summary(g: &Goal) -> Option<Value> {
    if inst_approved(g) || g.evaluated_round == 0 {
        return None;
    }
    Some(json!({ "stalled": g.evaluated_round.saturating_sub(g.best_round), "proposals": g.proposal_log.len(), "redefines": g.redefines }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goal() -> Goal {
        Goal { round: 5, max_rounds: 10, dir: "D:/g".into(), metric: "rmse".into(), ..Default::default() }
    }

    #[test]
    fn near_best_rounds_are_flat() {
        // The real test: best 0.2789, minimum difference 0.5, candidates in the fourth digit.
        assert!(flat_round(&[0.2788, 0.2807, 0.2835], 0.2789, 0.5));
        // One candidate a meaningful step away: the evaluation moved.
        assert!(!flat_round(&[1.1333, 0.281, 0.3545], 0.2789, 0.5));
        // No minimum difference: only the same value counts.
        assert!(flat_round(&[3.0, 3.0], 3.0, 0.0));
        assert!(!flat_round(&[3.0, 3.0001], 3.0, 0.0));
        assert!(!flat_round(&[], 3.0, 0.5));
        assert!(!flat_round(&[f64::NAN], 3.0, 0.5));
    }

    #[test]
    fn counts_reset_on_adoption() {
        let mut g = goal();
        count(&mut g, false, true);
        count(&mut g, false, true);
        assert_eq!((g.stall, g.flat), (2, 2));
        count(&mut g, false, false);
        assert_eq!((g.stall, g.flat), (3, 0));
        g.proposals = 1;
        g.proposal = Some(json!({ "n": 1 }));
        count(&mut g, true, false);
        assert_eq!((g.stall, g.flat, g.proposals, g.proposal.is_none()), (0, 0, 0, true));
    }

    #[test]
    fn rules_follow_the_proposal_and_note_too_few() {
        let mut g = goal();
        assert_eq!(rules(&g), "");
        g.proposal = Some(json!({ "n": 2, "round": 3, "items": [{ "hypothesis": "온도 계수를 넣는다", "param": "alpha" }, { "hypothesis": "접촉 저항" }, { "hypothesis": "표피 효과" }] }));
        g.cand_round = 5;
        g.journal = vec![
            json!({ "round": 4, "cand": "c1", "proposal": "1" }),
            json!({ "round": 4, "cand": "c2", "proposal": "자유" }),
            json!({ "round": 4, "cand": "c3", "proposal": "" }),
        ];
        let t = rules(&g);
        assert!(t.contains("방향 제안 (2차)") && t.contains("1. 온도 계수를 넣는다 · 바꿀 것: alpha") && t.contains("후보 3개 가운데 2개"), "{t}");
        assert!(t.contains("지난 4회차에는 제안을 따른 후보가 1개였다"), "{t}");
        g.journal[1]["proposal"] = json!("2");
        assert!(!rules(&g).contains("지난 4회차"));
        // one-candidate round
        g.cand_round = 0;
        assert!(rules(&g).contains("이번 개선안은 위 제안 하나에서 고른다"));
        // the round right after the proposal has no previous round under it
        g.proposal = Some(json!({ "n": 1, "round": 4, "items": [] }));
        g.journal[1]["proposal"] = json!("");
        assert!(!rules(&g).contains("지난 4회차"));
    }

    #[test]
    fn summary_counts() {
        let mut g = goal();
        g.evaluated_round = 7;
        g.best_round = 3;
        g.proposal_log = vec![json!({}), json!({})];
        let s = summary(&g).unwrap();
        assert_eq!((s["stalled"].as_u64(), s["proposals"].as_u64()), (Some(4), Some(2)));
    }
}
