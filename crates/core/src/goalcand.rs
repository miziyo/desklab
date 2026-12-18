//! Item 51: three candidates per round (a child of goal.rs).
//!
//! Three workers each work in their own copy of the goal folder (`labdesk-candidates/c1..c3`).
//! The main agent starts its own subagents or chooses hypotheses for labdesk's workers.
//! labdesk puts each candidate into the goal folder, measures it there and puts the
//! best state back. Then it reviews the gains best first (item 49): a gain is confirmed with
//! fresh runs, and the first one that passes is kept. A candidate that gained but was not
//! reviewed (another was kept) is moved to `labdesk-candidates/r<round>-<name>` and named in the
//! next round message; the agent decides whether to add it.
//!
//! The goal folder itself is still what is evaluated, snapshotted and reverted, so evaluation
//! commands, locks, file history and the cause review work as before. Edits the main agent makes
//! to the goal folder itself become one more candidate ("main").

use std::collections::{BTreeMap, BTreeSet};

use super::*;

pub(super) const DIR: &str = "labdesk-candidates";
const NAMES: [&str; 3] = ["c1", "c2", "c3"];
/// Files bigger than this are not copied into the candidate folders, and a candidate's new file
/// bigger than this is not taken (file history skips such files, so they could not be reverted).
const COPY_MAX: u64 = 5 << 20;
/// The files copied into one candidate folder may add up to this; a bigger goal folder runs its
/// rounds with one candidate (three copies would fill the disk).
const COPY_TOTAL_MAX: u64 = 200 << 20;
const SKIP_DIRS: &[&str] = &[".git", DIR, "node_modules", ".venv", "venv", "__pycache__", ".ipynb_checkpoints", ".omp", "labdesk-films", "labdesk-instrument"];
const SKIP_FILES: &[&str] = &["labdesk-journal.md"];

/// The candidates of the open round while they are reviewed (saved in `Goal::cands`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Cands {
    round: u64,
    /// Measured candidates, best value first.
    ends: Vec<RoundEnd>,
    /// Indexes of `ends` still to review: the gains, best first.
    queue: Vec<usize>,
    /// The index in the goal folder or under investigation now.
    current: Option<usize>,
    /// Candidates not measured: a journal block without changes, or a changed locked file.
    rows: Vec<Value>,
    request: Option<Value>,
    request_error: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// The candidate folder is moved out of the goal folder while labdesk evaluates

/// Item 4-43 (fourth real-model test, 2026-11-29): an evaluation that scanned the whole goal folder
/// for embedded measurements found the bad example inside the candidates' copies and scored every
/// candidate as a failure. So while labdesk runs the evaluation, `labdesk-candidates` waits next
/// to the goal folder (`<goal folder name>.labdesk-candidates-aside`) and comes back afterwards,
/// also when the run is cut off (the guard puts it back when dropped). A folder left aside by a
/// crash comes back before the next run or round. Overlapping runs in one folder share one move.
/// When the move is not possible (no parent folder, a file in use) the evaluation runs as before.
static ASIDE: std::sync::Mutex<BTreeMap<PathBuf, (usize, bool)>> = std::sync::Mutex::new(BTreeMap::new());

fn aside_path(dir: &Path) -> Option<PathBuf> {
    let name = dir.file_name()?.to_string_lossy().into_owned();
    Some(dir.parent()?.join(format!("{name}.{DIR}-aside")))
}

/// Put back a candidate folder left aside (only when the goal folder has none of its own).
pub(super) fn restore_aside(dir: &Path) {
    if ASIDE.lock().unwrap().get(dir).is_some_and(|e| e.0 > 0) {
        return;
    }
    if let Some(to) = aside_path(dir) {
        let from = dir.join(DIR);
        if to.is_dir() && !from.exists() {
            let _ = std::fs::rename(&to, &from);
        }
    }
}

pub(super) struct AsideGuard(PathBuf);

/// Move the candidate folder aside for one evaluation run.
pub(super) fn set_aside(dir: &Path) -> AsideGuard {
    let mut m = ASIDE.lock().unwrap();
    let e = m.entry(dir.to_path_buf()).or_insert((0, false));
    if e.0 == 0 {
        let from = dir.join(DIR);
        e.1 = match aside_path(dir) {
            Some(to) => {
                if to.is_dir() && !from.exists() {
                    let _ = std::fs::rename(&to, &from);
                }
                from.is_dir() && !to.exists() && std::fs::rename(&from, &to).is_ok()
            }
            None => false,
        };
    }
    e.0 += 1;
    AsideGuard(dir.to_path_buf())
}

impl Drop for AsideGuard {
    fn drop(&mut self) {
        let mut m = ASIDE.lock().unwrap();
        let Some(e) = m.get_mut(&self.0) else { return };
        e.0 = e.0.saturating_sub(1);
        if e.0 > 0 {
            return;
        }
        let moved = e.1;
        m.remove(&self.0);
        if moved && let Some(to) = aside_path(&self.0) {
            let from = self.0.join(DIR);
            if to.is_dir() && !from.exists() {
                let _ = std::fs::rename(&to, &from);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Files

/// Files under `root` (relative, with '/') and their sizes, without tool and labdesk folders.
pub(crate) fn walk(root: &Path) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(root.join(&rel)) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(ft) = e.file_type() else { continue };
            let r = rel.join(&name);
            if ft.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push(r);
                }
            } else if ft.is_file() && !SKIP_FILES.contains(&name.as_str()) && !name.ends_with(".pyc") {
                let len = e.metadata().map(|m| m.len()).unwrap_or(0);
                out.push((r.to_string_lossy().replace('\\', "/"), len));
            }
        }
    }
    out.sort();
    out
}

/// Locked files relative to the goal folder, lower case.
pub(super) fn lock_rels(g: &Goal) -> Vec<String> {
    g.locks.keys().map(|k| shown_path(k, &g.dir).replace('\\', "/").to_lowercase()).collect()
}

fn is_lock(locks: &[String], p: &str) -> bool {
    locks.iter().any(|l| *l == p.to_lowercase())
}

/// The goal folder's files a candidate folder holds: small ones and the locked ones.
fn copied(goal: &Path, locks: &[String]) -> BTreeMap<String, u64> {
    walk(goal).into_iter().filter(|(p, l)| *l <= COPY_MAX || is_lock(locks, p)).collect()
}

/// Copy the goal folder into `dst` (emptied first). Returns the files not copied (too big).
pub(super) fn copy_tree(goal: &Path, dst: &Path, locks: &[String]) -> Result<Vec<String>, String> {
    if dst.exists() {
        std::fs::remove_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    }
    std::fs::create_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    let mut big = Vec::new();
    for (p, len) in walk(goal) {
        if len > COPY_MAX && !is_lock(locks, &p) {
            big.push(p);
            continue;
        }
        let to = dst.join(&p);
        if let Some(par) = to.parent() {
            std::fs::create_dir_all(par).map_err(|e| format!("{}: {e}", par.display()))?;
        }
        std::fs::copy(goal.join(&p), &to).map_err(|e| format!("{p}: {e}"))?;
    }
    Ok(big)
}

/// What a candidate folder changed against the goal folder: changed or new files, and deleted
/// files. A new file bigger than `COPY_MAX` is left out.
fn diff_tree(goal: &Path, cand: &Path, locks: &[String]) -> (Vec<String>, Vec<String>) {
    let gfiles = copied(goal, locks);
    let cfiles = walk(cand);
    let mut changed = Vec::new();
    for (p, len) in &cfiles {
        if *len > COPY_MAX && !gfiles.contains_key(p) {
            continue;
        }
        let same = gfiles.contains_key(p) && std::fs::read(goal.join(p)).ok() == std::fs::read(cand.join(p)).ok();
        if !same {
            changed.push(p.clone());
        }
    }
    let have: BTreeSet<&String> = cfiles.iter().map(|(p, _)| p).collect();
    let deleted = gfiles.keys().filter(|p| !have.contains(p)).cloned().collect();
    (changed, deleted)
}

/// Remove the folders of the last round's candidates, and kept candidates older than the
/// previous round.
fn clear_round_dirs(root: &Path, round: u64) {
    for n in NAMES.iter().chain(std::iter::once(&"main")) {
        let _ = std::fs::remove_dir_all(root.join(n));
    }
    let Ok(rd) = std::fs::read_dir(root) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let n = name.strip_prefix('r').and_then(|r| r.split('-').next()).and_then(|n| n.parse::<u64>().ok());
        if n.is_some_and(|n| n + 1 < round) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| Err(e.to_string()))
}

/// Make the goal folder hold what candidate folder `src` holds. Returns how many files changed.
fn write_in(goal: &Path, src: &Path, locks: &[String]) -> Result<usize, String> {
    let (changed, deleted) = diff_tree(goal, src, locks);
    for p in &changed {
        let to = goal.join(p);
        if let Some(par) = to.parent() {
            std::fs::create_dir_all(par).map_err(|e| format!("{}: {e}", par.display()))?;
        }
        // Written, not copied: a Windows copy keeps the source's time, and git then may not
        // notice a same-size file whose time it has seen before (file history would miss it).
        let bytes = std::fs::read(src.join(p)).map_err(|e| format!("후보 파일 {p}를 읽지 못했습니다: {e}"))?;
        std::fs::write(&to, bytes).map_err(|e| format!("후보 파일 {p}를 옮기지 못했습니다: {e}"))?;
    }
    for p in &deleted {
        let file = goal.join(p);
        if std::fs::remove_file(&file).is_ok() {
            labdesk_history::remove_empty_parents(goal, &file);
        }
    }
    Ok(changed.len() + deleted.len())
}

/// Put candidate `name` into the goal folder (from the best state) and snapshot it. Returns the
/// snapshot and the files that differ from the best.
async fn put_in(state: &AppState, g: &Goal, name: &str) -> Result<(String, Vec<String>), String> {
    let history = state.history.clone().ok_or("파일 기록이 꺼져 있습니다")?;
    let dir = PathBuf::from(&g.dir);
    let (d, src, locks) = (dir.clone(), dir.join(DIR).join(name), lock_rels(g));
    let touched = blocking(move || {
        restore_aside(&d);
        write_in(&d, &src, &locks)
    })
    .await?;
    let after = snapshot(state, g, &format!("goal round {} {name}", g.round)).await?;
    let files: Vec<String> = history.changes(&dir, &g.best_commit, &after).await.map_err(|e| format!("{e:#}"))?.into_iter().map(|c| c.path).collect();
    if touched > 0 && files.is_empty() {
        return Err("파일 기록이 후보의 변경을 보지 못했습니다".into());
    }
    Ok((after, files))
}

/// Put the goal folder back to the best snapshot.
async fn back_to_best(state: &AppState, g: &Goal) -> Result<(), String> {
    let history = state.history.clone().ok_or("파일 기록이 꺼져 있습니다")?;
    let dir = PathBuf::from(&g.dir);
    let now = snapshot(state, g, "goal candidate back to best").await?;
    let changed: Vec<String> = history.changes(&dir, &g.best_commit, &now).await.map_err(|e| format!("{e:#}"))?.into_iter().map(|c| c.path).collect();
    if !changed.is_empty() {
        history
            .restore(&dir, &g.best_commit, &now, &changed, SNAPSHOT_TIMEOUT)
            .await
            .map_err(|e| format!("목표 폴더를 최고값 상태로 되돌리지 못했습니다: {e:#}"))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// The round message

/// Items 4-51, 4-52 and 4-60: labdesk starts workers for pi, agy, Codex and Claude sessions,
/// for Codex or Claude Code roster picks, and when the session's catalog lacks the roster model.
pub(super) async fn labdesk_workers(state: &AppState, s: &Session) -> bool {
    if s.agent.starts_candidate_workers() {
        return true;
    }
    let Some(m) = state.roster_worker() else { return false };
    if state.codex_runs(&m) || state.claude_runs(&m) {
        return true;
    }
    // An unknown list: as before item 4-51 (the session's own subagents).
    !state.models_for(s.agent).await.is_none_or(|l| l.iter().any(|o| o["value"] == m.as_str()))
}

/// The roster's worker, else the session's model on agy/Codex/Claude or one family below on pi/OMP.
async fn cand_model(state: &AppState, s: &Session) -> Option<String> {
    if let Some(m) = state.roster_worker() {
        return Some(m);
    }
    if s.agent == crate::AgentKind::Claude {
        return session_worker_model(state, s).await;
    }
    if matches!(s.agent, crate::AgentKind::Agy | crate::AgentKind::Codex) {
        let session = state.store.get_session(&s.id).await.ok().flatten().and_then(|r| r.model);
        let codex = s.agent == crate::AgentKind::Codex;
        let known = |m: &String| if codex { state.codex_runs(m) } else { state.is_agy_model(m) };
        // A Codex fallback must be one Codex lists, or the workers would quietly go to pi.
        return session.filter(known).or_else(|| state.default_model_for(s.agent.name()).filter(|m| !codex || known(m)));
    }
    // An OMP setting that no labdesk worker runs (OMP's subagents take it with per-call models).
    if let Some(m) = state.read_setting("goalCandModel").and_then(|v| v.as_str().map(str::to_owned)).filter(|m| !m.is_empty() && m != "auto") {
        return Some(m);
    }
    let session = state.store.get_session(&s.id).await.ok().flatten().and_then(|r| r.model).or_else(|| state.default_model());
    let models = state.models_for(s.agent).await.unwrap_or_default();
    let mut newest = super::super::newest_by_family(&models);
    retry::without_blocked(load(s).as_ref(), &mut newest);
    let family = session.as_deref().and_then(super::super::model_family).map(|f| f.0);
    gr::pick_below(family, session.as_deref(), &newest)
}

/// Make the three candidate folders for the round about to be sent. On failure the round goes
/// with one candidate and the message says why.
pub(super) async fn prepare_round(state: &Arc<AppState>, s: &Arc<Session>) {
    let Some(g) = load(s) else { return };
    let (dir, locks, round) = (PathBuf::from(&g.dir), lock_rels(&g), g.round);
    let made = blocking(move || {
        restore_aside(&dir);
        let root = dir.join(DIR);
        clear_round_dirs(&root, round);
        let total: u64 = copied(&dir, &locks).values().sum();
        if total > COPY_TOTAL_MAX {
            return Err(format!("복사할 파일이 모두 {} MB라 후보 폴더 3개를 만들기에 너무 큽니다", total >> 20));
        }
        let mut big = Vec::new();
        for n in NAMES {
            big = copy_tree(&dir, &root.join(n), &locks)?;
        }
        Ok(big)
    })
    .await;
    // Without per-call models OMP drops the field: the subagents use the default subagent model.
    // labdesk's own workers always take the candidate model.
    let model = if state.model_roles().per_call || labdesk_workers(state, s).await { cand_model(state, s).await.unwrap_or_default() } else { String::new() };
    match made {
        Ok(big) => {
            modify(state, s, |g| {
                g.cand_round = g.round;
                g.cand_model = model;
                g.cand_big = big;
            })
            .await;
        }
        Err(e) => {
            modify(state, s, |g| g.note.push_str(&format!("\n후보 폴더를 만들지 못해 이번 회차는 개선안 하나로 한다: {e}"))).await;
        }
    }
}

/// The candidate rules of a round message.
pub(super) fn rules(g: &Goal) -> String {
    if g.workers {
        return plan_rules(g);
    }
    let root = Path::new(&g.dir).join(DIR);
    let p = |n: &str| root.join(n).to_string_lossy().into_owned();
    let model = if g.cand_model.is_empty() {
        String::new()
    } else {
        format!("\n   task 호출의 model 값은 \"{}\"이다. 이 모델이 거부되면 model 없이 다시 띄운다.", g.cand_model)
    };
    let big = if g.cand_big.is_empty() {
        String::new()
    } else {
        let names: Vec<&str> = g.cand_big.iter().take(10).map(String::as_str).collect();
        format!("   - 큰 파일(5MB 초과)은 복사하지 않았다: {}. 필요하면 목표 폴더의 것을 읽기만 한다.\n", names.join(", "))
    };
    format!(
        "\n후보 규칙 (이번 회차는 후보 3개):\n\
         1. 일지와 \"여러 번 버린 방향\"을 읽는다. 그다음 서로 다른 가설 3개를 정한다.\n   \
         - 가설마다 작동 원리나 바꾸는 변수가 달라야 한다.\n   \
         - 같은 변수의 값만 바꾼 후보 셋은 안 된다.\n   \
         - 물리적으로 틀려서 버린 방향은 피한다.\n\
         2. task 도구로 하위 에이전트 3개를 한 번에 띄운다.{model}\n   \
         하위 에이전트마다 후보 폴더 하나와 가설 하나를 맡긴다:\n   \
         - 후보 1: {}\n   - 후보 2: {}\n   - 후보 3: {}\n\
         3. 각 폴더는 목표 폴더의 복사본이다.\n   \
         - 하위 에이전트는 자기 폴더의 파일만 고친다.\n   \
         - 목표 폴더와 다른 후보 폴더는 고치지 않는다.\n   \
         - 확인용으로 자기 폴더에서 평가 명령을 돌려 봐도 된다. 평가가 끝까지 돌고 지표 숫자를 출력하는지 확인한다 (평가가 실패한 후보는 버린다).\n   \
         - 하위 에이전트는 명령을 bash 대신 eval 도구로 돌린다. 하위 에이전트는 bash 승인을 사람에게 받을 수 없기 때문이다.\n{big}\
         4. 너는 목표 폴더({})를 직접 고치지 않는다. 평가와 채택은 labdesk가 한다.\n   \
         - labdesk는 후보마다 평가한다.\n   \
         - 점수가 오른 후보를 모두 원인 검토한다.\n   \
         - 점수가 좋은 순서로 보고, 처음 통과한 후보를 채택한다.\n\
         5. 답 끝에 후보마다 journal 블록을 하나씩 둔다 (모두 3개).\n   \
         - 블록마다 \"candidate\": \"c1\"처럼 후보 폴더 이름을 넣는다.\n   \
         - result_note는 첫 블록에만 쓴다.\n\
         하위 에이전트를 쓸 수 없으면 후보를 차례로 직접 만든다. 폴더 규칙은 같다.\n",
        p("c1"),
        p("c2"),
        p("c3"),
        g.dir
    )
}

// ---------------------------------------------------------------------------------------------
// Item 4-46 stage 7: labdesk's candidate workers

/// The candidate rules when labdesk starts workers: the main turn only chooses
/// three hypotheses; labdesk then starts one worker per candidate folder.
fn plan_rules(g: &Goal) -> String {
    let root = Path::new(&g.dir).join(DIR);
    let p = |n: &str| root.join(n).to_string_lossy().into_owned();
    format!(
        "\n후보 규칙 (이번 회차는 후보 3개, 일꾼 3개):\n\
         1. 일지와 \"여러 번 버린 방향\"을 읽는다. 그다음 서로 다른 가설 3개를 정한다.\n   \
         - 가설마다 작동 원리나 바꾸는 변수가 달라야 한다.\n   \
         - 같은 변수의 값만 바꾼 후보 셋은 안 된다.\n   \
         - 물리적으로 틀려서 버린 방향은 피한다.\n\
         2. 너는 파일을 고치지 않는다 (목표 폴더도, 후보 폴더도). 턴이 끝나면 labdesk가 후보마다 일꾼을 하나씩 띄운다. 일꾼은 자기 후보 폴더에서 가설 하나를 맡아 고치고 journal 블록을 쓴다.\n   \
         - 후보 1: {}\n   - 후보 2: {}\n   - 후보 3: {}\n\
         3. 답 끝에 candidates 코드 블록 하나를 둔다. 내용은 JSON 목록이다. 항목마다 name(c1, c2, c3)과 hypothesis(일꾼이 할 일: 무엇을 왜 어떻게 바꾸는지, 일꾼이 이 글만 보고 일할 수 있게)를 쓴다. 예:\n\
         ```candidates\n[{{\"name\": \"c1\", \"hypothesis\": \"...\"}}, {{\"name\": \"c2\", \"hypothesis\": \"...\"}}, {{\"name\": \"c3\", \"hypothesis\": \"...\"}}]\n```\n\
         4. 너는 journal 블록을 쓰지 않는다 (일꾼이 쓴다). 평가와 채택은 labdesk가 한다.\n",
        p("c1"),
        p("c2"),
        p("c3"),
    )
}

/// The hypotheses the main turn chose: a `candidates` block holding a JSON list of
/// `{"name": "c1", "hypothesis": "..."}` (or an object with such a `candidates` list).
fn plans(answer: &str) -> Vec<(String, String)> {
    let Some(Ok(block)) = fenced_block(answer, "candidates") else { return Vec::new() };
    let Ok(v) = serde_json::from_str::<Value>(block.trim()) else { return Vec::new() };
    let list = v.as_array().cloned().or_else(|| v.get("candidates").and_then(|c| c.as_array()).cloned()).unwrap_or_default();
    let mut out: Vec<(String, String)> = Vec::new();
    for item in list {
        let name = item.get("name").and_then(|n| n.as_str()).unwrap_or("").trim().to_lowercase();
        let hypothesis = item.get("hypothesis").and_then(|h| h.as_str()).unwrap_or("").trim().to_owned();
        if NAMES.contains(&name.as_str()) && !hypothesis.is_empty() && !out.iter().any(|(n, _)| *n == name) {
            out.push((name, cut_chars(&hypothesis, 4000)));
        }
    }
    out
}

/// What one worker is told: the goal, its folder and hypothesis, and the journal rules.
fn worker_prompt(g: &Goal, name: &str, hypothesis: &str) -> String {
    let dir = Path::new(&g.dir).join(DIR).join(name);
    let u = if g.unit.is_empty() { String::new() } else { format!(" {}", g.unit) };
    let locks = if g.locks.is_empty() { "평가 명령이 쓰는 파일".to_owned() } else { g.lock_names().join(", ") };
    let big = if g.cand_big.is_empty() {
        String::new()
    } else {
        let names: Vec<&str> = g.cand_big.iter().take(10).map(String::as_str).collect();
        format!("7. 큰 파일(5MB 초과)은 복사하지 않았다: {}. 필요하면 목표 폴더의 것을 읽기만 한다.\n", names.join(", "))
    };
    let note = if name == "c1" { "" } else { " result_note는 비워 둔다 (c1이 쓴다)." };
    format!(
        "🎯 목표 순환 {}/{}회차 · 후보 {name}\n\
         너는 이 후보 하나를 맡은 일꾼이다. labdesk가 후보 3개를 일꾼 3명에게 동시에 맡겼다.\n\
         목표: {}\n평가: {} (목표 폴더 {}) · 지표 {} {}\n지금 최고값: {}{u} ({}회차) · 기준값 {}{u}\n\n\
         가설 (주 세션이 정함): {hypothesis}\n\n\
         규칙:\n\
         1. 네 작업 폴더 {}는 목표 폴더의 복사본이다. 이 폴더의 파일만 고친다.\n\
         2. 목표 폴더와 다른 후보 폴더는 고치지 않는다. 평가 파일({locks})도 고치지 않는다.\n\
         3. 확인용으로 이 폴더에서 평가 명령을 돌려 봐도 된다. 평가가 끝까지 돌고 지표 숫자를 출력하는지 확인한다.\n\
         4. 폴더를 통째로 지우는 것 같은 위험한 명령은 거절된다.\n\
         5. 평가와 채택은 labdesk가 한다.\n\
         6. 답 끝에 아래 일지 규칙대로 journal 블록 하나를 둔다. 블록에 \"candidate\": \"{name}\"을 넣는다.{note}\n{big}",
        g.round,
        g.max_rounds,
        g.objective,
        g.eval,
        g.dir,
        g.metric,
        g.direction(),
        opt_num(g.best),
        g.best_round,
        opt_num(g.baseline),
        dir.to_string_lossy(),
    ) + &gj::message(&g.journal, g.round, &journal_file(g), g.journal_prior)
}

async fn session_worker_model(state: &AppState, s: &Session) -> Option<String> {
    let model = state.store.get_session(&s.id).await.ok().flatten().and_then(|r| r.model);
    if s.agent == crate::AgentKind::Claude {
        // Item 4-60: an automatic Claude Code worker uses a listed model or the CLI's own default.
        let known = |m: &String| state.claude_runs(m);
        return model.filter(known).or_else(|| state.claude_chat_pick().filter(known));
    }
    model.or_else(|| state.default_model_for(s.agent.name()))
}

/// The models a worker tries: the candidate model, then the session's (item 4-39: a limit or a
/// provider error on one model is tried once more on the next).
async fn worker_models(state: &AppState, s: &Session, g: &Goal) -> Vec<String> {
    let session = session_worker_model(state, s).await;
    let mut out: Vec<String> = Vec::new();
    for m in [Some(g.cand_model.clone()), session].into_iter().flatten() {
        if !m.is_empty() && !out.contains(&m) {
            out.push(m);
        }
    }
    out
}

/// One candidate: its worker, once per model until one finishes. A candidate whose workers all
/// failed is put back to the best state, so it is not measured.
async fn work(state: &Arc<AppState>, s: &Arc<Session>, g: &Goal, name: &str, hypothesis: &str, models: &[String]) -> Result<String, String> {
    let goal_dir = PathBuf::from(&g.dir);
    let dir = goal_dir.join(DIR).join(name);
    let prompt = worker_prompt(g, name, hypothesis);
    let tries: Vec<Option<&str>> = if models.is_empty() { vec![None] } else { models.iter().map(|m| Some(m.as_str())).collect() };
    let mut err = String::from("일꾼을 띄우지 못했습니다");
    for (i, model) in tries.into_iter().enumerate() {
        if *s.goal_cancel.borrow() {
            return Err("목표 순환이 멈췄습니다".into());
        }
        if i > 0 {
            // The next model starts from a clean copy.
            let (g2, d2, locks) = (goal_dir.clone(), dir.clone(), lock_rels(g));
            blocking(move || copy_tree(&g2, &d2, &locks).map(|_| ())).await?;
        }
        match crate::goal_worker(state, s, &dir, model, &prompt).await {
            Ok(text) => return Ok(text),
            Err(e) => {
                tracing::warn!("goal worker {name} ({}): {e:#}", model.unwrap_or("default model"));
                err = format!("{e:#}");
            }
        }
    }
    let (g2, d2, locks) = (goal_dir, dir, lock_rels(g));
    let _ = blocking(move || copy_tree(&g2, &d2, &locks).map(|_| ())).await;
    Err(err)
}

/// After the main turn: start one worker per hypothesis, all at once, and return
/// the answer to measure (the main answer and each worker's answer with its journal block).
/// Without a hypotheses block the main answer goes on as it is (an ordinary one-candidate round).
pub(super) async fn run_workers(state: &Arc<AppState>, s: &Arc<Session>, answer: &str) -> String {
    let Some(g) = load(s) else { return answer.to_owned() };
    let plans = plans(answer);
    if plans.is_empty() {
        info(state, s, "답에 candidates 블록이 없어 일꾼을 띄우지 않았습니다. 이번 회차는 주 세션이 고친 것만 봅니다.").await;
        return answer.to_owned();
    }
    let models = worker_models(state, s, &g).await;
    modify(state, s, |g| g.workers_open = true).await;
    let shown = models.first().map(|m| m.rsplit('/').next().unwrap_or(m)).unwrap_or("기본 모델");
    info(state, s, &format!("후보 {}개를 일꾼 {}명이 동시에 만듭니다 ({shown}).", plans.len(), plans.len())).await;
    let results = futures_util::future::join_all(plans.iter().map(|(name, h)| work(state, s, &g, name, h, &models))).await;
    let mut out = answer.to_owned();
    let mut done = Vec::new();
    for ((name, _), r) in plans.iter().zip(results) {
        match r {
            Ok(text) => {
                out.push_str(&format!("\n\n--- 일꾼 {name} ---\n{text}"));
                done.push(format!("{name} 끝"));
            }
            Err(e) => done.push(format!("{name} 실패 ({})", cut_chars(&e, 160))),
        }
    }
    // A pause or stop during the workers leaves the flag on: round_done puts the folders back.
    if !*s.goal_cancel.borrow() {
        modify(state, s, |g| g.workers_open = false).await;
    }
    info(state, s, &format!("일꾼: {}", done.join(" · "))).await;
    out
}

/// Workers that were cut off (pause, emergency stop, restart) left half-done folders: put every
/// candidate folder back to the goal folder's (best) state, so none of it is measured.
async fn reset_cut_workers(state: &Arc<AppState>, s: &Arc<Session>, g: &Goal) -> Result<(), String> {
    if !g.workers_open {
        return Ok(());
    }
    let (dir, locks) = (PathBuf::from(&g.dir), lock_rels(g));
    blocking(move || {
        for n in NAMES {
            copy_tree(&dir, &dir.join(DIR).join(n), &locks)?;
        }
        Ok(())
    })
    .await?;
    modify(state, s, |g| g.workers_open = false).await;
    info(state, s, "일꾼이 중간에 멈춰 후보 폴더를 최고값 상태로 되돌렸습니다. 이번 회차는 평가할 후보가 없습니다.").await;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// After the turn

fn cands_of(g: &Goal) -> Option<Cands> {
    g.cands.as_ref().and_then(|v| serde_json::from_value(v.clone()).ok())
}

async fn save(state: &AppState, s: &Session, c: &Cands) {
    let v = serde_json::to_value(c).ok();
    modify(state, s, |g| g.cands = v).await;
}

/// The journal block for candidate `name`: the one that names it, else (when the candidate
/// changed something) the first block that names none.
fn take_block(blocks: &mut Vec<(Option<String>, Value)>, name: &str, unnamed_ok: bool) -> Option<Value> {
    if let Some(i) = blocks.iter().position(|(n, _)| n.as_deref() == Some(name)) {
        return Some(blocks.remove(i).1);
    }
    if unnamed_ok {
        if let Some(i) = blocks.iter().position(|(n, _)| n.is_none()) {
            return Some(blocks.remove(i).1);
        }
    }
    None
}

fn better(g: &Goal, v: f64, than: f64) -> bool {
    if g.maximize { v > than } else { v < than }
}

/// The turn of a candidate round ended (or a paused one is measured): measure every candidate,
/// then review the gains. True when the loop may go on.
pub(super) async fn round_done(state: &Arc<AppState>, s: &Arc<Session>, answer: Option<String>) -> bool {
    let Some(g) = load(s) else { return false };
    let round = g.round;
    let changed = changed_locks(&g.locks).await;
    if !changed.is_empty() {
        let names: Vec<String> = changed.iter().map(|p| shown_path(p, &g.dir)).collect();
        modify(state, s, |g| g.eval_changed = true).await;
        card(state, s, "eval_changed", json!({ "round": round, "files": names })).await;
        pause(state, s, "평가 파일이 바뀌었습니다 (사람이 확인할 일)", true).await;
        return false;
    }
    if g.best_runs.is_empty() {
        fail(state, s, "새 판정 규칙에 필요한 기준값 측정이 없습니다. '/goal 계속'을 누르면 다시 잽니다.", true).await;
        return false;
    }
    let Some(history) = state.history.clone() else {
        fail(state, s, "파일 기록이 꺼져 있습니다", true).await;
        return false;
    };
    let dir = PathBuf::from(&g.dir);
    let root = dir.join(DIR);
    // A candidate folder left aside by a run that was cut off comes back before it is read.
    restore_aside(&dir);
    // Item 4-46 stage 7: half-done workers are not measured.
    if let Err(e) = reset_cut_workers(state, s, &g).await {
        fail(state, s, &format!("멈춘 일꾼의 후보 폴더를 되돌리지 못했습니다: {e}"), true).await;
        return false;
    }
    // A measurement that stopped with a candidate in the goal folder (an app restart): the best
    // state comes back first, so the candidate is not taken for an edit of the goal folder.
    if g.cand_swapped {
        if let Err(e) = back_to_best(state, &g).await {
            fail(state, s, &e, true).await;
            return false;
        }
        modify(state, s, |g| g.cand_swapped = false).await;
    }
    // Edits of the goal folder itself become the candidate "main", and the goal folder goes back
    // to the best state.
    let now = match snapshot(state, &g, &format!("goal round {round} direct")).await {
        Ok(c) => c,
        Err(e) => {
            fail(state, s, &format!("파일 기록을 남기지 못했습니다: {e}"), true).await;
            return false;
        }
    };
    let direct: Vec<String> = history.changes(&dir, &g.best_commit, &now).await.map(|c| c.into_iter().map(|c| c.path).collect()).unwrap_or_default();
    if !direct.is_empty() {
        let (d, r, locks) = (dir.clone(), root.join("main"), lock_rels(&g));
        if let Err(e) = blocking(move || copy_tree(&d, &r, &locks)).await {
            fail(state, s, &format!("목표 폴더에서 직접 고친 내용을 후보로 옮기지 못했습니다: {e}"), true).await;
            return false;
        }
        if let Err(e) = history.restore(&dir, &g.best_commit, &now, &direct, SNAPSHOT_TIMEOUT).await {
            fail(state, s, &format!("목표 폴더를 최고값 상태로 되돌리지 못했습니다: {e:#}"), true).await;
            return false;
        }
    }
    // No candidate folder differs from the best state (the agent changed the goal folder itself,
    // or nothing): the goal folder gets its own edits back and the round is an ordinary
    // one-candidate round, measured as before.
    let (d, r, l) = (dir.clone(), root.clone(), lock_rels(&g));
    let used = blocking(move || {
        Ok(NAMES.iter().any(|n| {
            let (ch, del) = diff_tree(&d, &r.join(n), &l);
            !ch.is_empty() || !del.is_empty()
        }))
    })
    .await
    .unwrap_or(false);
    if !used {
        let (d, r, l) = (dir.clone(), root.clone(), lock_rels(&g));
        let back = blocking(move || {
            if r.join("main").is_dir() {
                write_in(&d, &r.join("main"), &l)?;
            }
            clear_round_dirs(&r, round + 1);
            Ok(())
        })
        .await;
        if let Err(e) = back {
            fail(state, s, &format!("목표 폴더에서 직접 고친 내용을 다시 넣지 못했습니다: {e}"), true).await;
            return false;
        }
        return evaluate_round(state, s, answer).await;
    }
    let answer_text = match &answer {
        Some(a) => a.clone(),
        None => final_answer(state, s, &g.sent_id).await,
    };
    let (request, request_error) = match experiment_request(&answer_text) {
        Some(Ok(r)) => (Some(r), None),
        Some(Err(e)) => (None, Some(e)),
        None => (None, None),
    };
    let mut blocks = gj::parse_cands(&answer_text);
    let names: Vec<String> = NAMES.iter().map(|n| (*n).to_owned()).chain(std::iter::once("main".to_owned())).filter(|n| root.join(n).is_dir()).collect();
    let locks = lock_rels(&g);
    let (d, r, ns, l) = (dir.clone(), root.clone(), names.clone(), locks.clone());
    let diffs = blocking(move || Ok(ns.iter().map(|n| diff_tree(&d, &r.join(n), &l)).collect::<Vec<_>>())).await.unwrap_or_default();
    let mut ends: Vec<RoundEnd> = Vec::new();
    let mut rows: Vec<Value> = Vec::new();
    modify(state, s, |g| g.cand_swapped = true).await;
    for (name, (ch, del)) in names.iter().zip(diffs) {
        let touched: Vec<String> = ch.iter().chain(del.iter()).cloned().collect();
        let row0 = take_block(&mut blocks, name, !touched.is_empty());
        let base = |mut r: Value, files: &[String]| {
            r["round"] = json!(round);
            r["cand"] = json!(name);
            r["files"] = json!(files.iter().take(10).collect::<Vec<_>>());
            r["fileCount"] = json!(files.len());
            r["noChange"] = json!(files.is_empty());
            if !r["extra"].is_array() {
                r["extra"] = json!([]);
            }
            r
        };
        if touched.is_empty() {
            // A folder left as it was: recorded only when its block says why.
            if let Some(r) = row0 {
                let mut r = base(r, &[]);
                r["verdict"] = json!("nodiff");
                rows.push(r);
            }
            continue;
        }
        let mut row = base(row0.unwrap_or_else(|| gj::parse("")), &touched);
        if touched.iter().any(|p| is_lock(&locks, p)) {
            row["verdict"] = json!("badlock");
            rows.push(row);
            continue;
        }
        // Measure it in the goal folder, then put the best back.
        let put = put_in(state, &g, name).await;
        let judged = match &put {
            Ok(_) => Some(judge_current(s, &g).await),
            Err(_) => None,
        };
        if let Err(e) = back_to_best(state, &g).await {
            fail(state, s, &e, true).await;
            return false;
        }
        let (after, files) = match put {
            Ok(x) => x,
            Err(e) => {
                fail(state, s, &format!("후보 {name}을 목표 폴더에 넣지 못했습니다: {e}"), true).await;
                return false;
            }
        };
        let Judged { runs, step, stats, why, identical } = match judged {
            Some(Ok(j)) => j,
            Some(Err(Bad::Eval(e))) if load(s).is_some_and(|g| g.status == "running") => {
                // Item 56: this candidate broke the evaluation; the others are still measured.
                let mut r = base(row, &files);
                eval_fail_row(&mut r, &e, g.best.unwrap_or(0.0));
                rows.push(r);
                continue;
            }
            Some(Err(e)) => {
                fail(state, s, &format!("후보 {name}: {}", e.msg()), true).await;
                return false;
            }
            None => {
                fail(state, s, &format!("후보 {name}: 평가를 돌리지 못했습니다"), true).await;
                return false;
            }
        };
        let verdict = match step {
            Step::Keep => "keep",
            Step::NoGain => "nodiff",
            _ => "unsure",
        };
        let mut row = base(row, &files);
        row["verdict"] = json!(verdict);
        row["value"] = json!(stats.cand);
        row["before"] = json!(stats.best);
        row["gain"] = json!(stats.gain);
        row["resultBasis"] = json!(gj::eval_basis(runs.len()));
        super::sim::row_facts(s, &g, &mut row);
        ends.push(RoundEnd {
            round,
            keep: step == Step::Keep,
            verdict: verdict.into(),
            why,
            runs,
            cand: stats.cand,
            best: stats.best,
            gain: stats.gain,
            lo: stats.lo,
            hi: stats.hi,
            sigma: stats.sigma,
            df: stats.df,
            identical,
            files,
            after,
            row,
            ..Default::default()
        });
    }
    modify(state, s, |g| g.cand_swapped = false).await;
    if ends.is_empty() && rows.is_empty() {
        // No candidate changed anything: an ordinary round without changes.
        let r = root.clone();
        let _ = blocking(move || {
            clear_round_dirs(&r, round + 2);
            Ok(())
        })
        .await;
        return evaluate_round(state, s, Some(answer_text)).await;
    }
    ends.sort_by(|a, b| if g.maximize { b.cand.total_cmp(&a.cand) } else { a.cand.total_cmp(&b.cand) });
    let queue: Vec<usize> = (0..ends.len()).filter(|i| ends[*i].keep).collect();
    let c = Cands { round, ends, queue, current: None, rows, request, request_error };
    save(state, s, &c).await;
    next(state, s).await
}

/// Every gain still in the queue gets its review (all gains are reviewed, user decision
/// 2026-11-23). False when the loop stopped (no readable review).
async fn review_all(state: &Arc<AppState>, s: &Arc<Session>) -> bool {
    let Some(g) = load(s) else { return false };
    let Some(mut c) = cands_of(&g) else { return true };
    for i in c.queue.clone() {
        if c.ends[i].row["review"].is_object() {
            continue;
        }
        match cause_review(state, s, &g, &c.ends[i], None).await {
            Ok(r) => {
                c.ends[i].row["review"] = r;
                save(state, s, &c).await;
            }
            Err(e) => {
                // Item 55: asked again later; after the retries this candidate is not kept.
                let name = c.ends[i].row["cand"].as_str().unwrap_or("").to_owned();
                if retry::schedule(state, s, "review", &format!("r{}-{name}", c.round), &e).await {
                    return false;
                }
                c.ends[i].row["review"] = json!({ "verdict": "noreview", "why": cut_chars(&e, 300) });
                save(state, s, &c).await;
            }
        }
    }
    // Every review is in: a waiting review retry is over.
    retry::done(state, s, "review").await;
    true
}

/// Take the gains best first: a pass is confirmed with fresh runs and kept; "no cause yet" is
/// confirmed and gets one investigation turn; "unphysical" goes to the next. True when the loop
/// may go on.
pub(super) async fn next(state: &Arc<AppState>, s: &Arc<Session>) -> bool {
    if !review_all(state, s).await {
        return false;
    }
    loop {
        let Some(g) = load(s) else { return false };
        let Some(mut c) = cands_of(&g) else { return true };
        if c.queue.is_empty() {
            return conclude_none(state, s, c).await;
        }
        let i = c.queue.remove(0);
        let mut end = c.ends[i].clone();
        let review = end.row["review"].clone();
        let verdict = review["verdict"].as_str().unwrap_or("").to_owned();
        if verdict != "pass" && verdict != "no_cause" {
            // Physically wrong: not put in, the next candidate.
            reject_gain(&mut end, review);
            c.ends[i] = end;
            save(state, s, &c).await;
            continue;
        }
        c.current = Some(i);
        save(state, s, &c).await;
        let name = end.row["cand"].as_str().unwrap_or("").to_owned();
        let undo = |c: &mut Cands| {
            c.queue.insert(0, i);
            c.current = None;
        };
        match put_in(state, &g, &name).await {
            Ok((after, files)) => {
                end.after = after;
                end.files = files;
            }
            Err(e) => {
                let _ = back_to_best(state, &g).await;
                undo(&mut c);
                save(state, s, &c).await;
                fail(state, s, &format!("후보 {name}을 목표 폴더에 넣지 못했습니다: {e}"), false).await;
                return false;
            }
        }
        // Three candidates make a lucky best more likely: confirm with fresh runs.
        let n = if end.identical && goalstats::all_same(&end.runs) { 1 } else { goalstats::REMEASURE };
        let mut fresh = Vec::new();
        while fresh.len() < n {
            match measure(s, &g).await {
                Ok(v) => fresh.push(v),
                Err(e) if load(s).is_some_and(|g| g.status == "running") => {
                    // Item 56: the evaluation failed on the candidate: it is not kept.
                    end.keep = false;
                    end.verdict = EVAL_FAIL.into();
                    end.why = format!("다시 재다가 평가 실패: {}", cut_chars(&e, 300));
                    let best = end.best;
                    eval_fail_row(&mut end.row, &e, best);
                    c.ends[i] = end.clone();
                    c.current = None;
                    save(state, s, &c).await;
                    break;
                }
                Err(e) => {
                    let _ = back_to_best(state, &g).await;
                    undo(&mut c);
                    save(state, s, &c).await;
                    fail(state, s, &format!("후보 {name}을 다시 재지 못했습니다: {e}"), false).await;
                    return false;
                }
            }
        }
        if end.verdict == EVAL_FAIL {
            if let Err(e) = back_to_best(state, &g).await {
                fail(state, s, &e, false).await;
                return false;
            }
            continue;
        }
        let m = goalstats::mean(&fresh);
        if !better(&g, m, g.best.unwrap_or(end.best)) {
            end.keep = false;
            end.verdict = "unconfirmed".into();
            end.why = format!("다시 잰 평균 {}이 최고값 {}보다 좋지 않음 → 채택하지 않음", fmt_num(m), opt_num(g.best));
            end.row["verdict"] = json!("unconfirmed");
            if let Some(a) = end.row["extra"].as_array_mut() {
                a.push(json!(format!("다시 잰 값: {}", fresh.iter().map(|v| fmt_num(*v)).collect::<Vec<_>>().join(", "))));
            }
            c.ends[i] = end;
            c.current = None;
            save(state, s, &c).await;
            if let Err(e) = back_to_best(state, &g).await {
                fail(state, s, &e, false).await;
                return false;
            }
            continue;
        }
        // Thread 2026-12-17: design limits and the physics gate, with the candidate in the goal
        // folder. A rejected candidate is put aside, not lost.
        if let Some(r) = super::sim::judge_gain(state, s, &g, &mut end.row).await {
            if let Some(f) = retry::put_aside(&g, c.round, &format!("{name}-check")).await {
                end.row["putAside"] = json!(f);
            }
            reject_gain(&mut end, r);
            c.ends[i] = end;
            c.current = None;
            save(state, s, &c).await;
            if let Err(e) = back_to_best(state, &g).await {
                fail(state, s, &e, false).await;
                return false;
            }
            continue;
        }
        end.fresh = fresh;
        c.ends[i] = end.clone();
        save(state, s, &c).await;
        if verdict == "pass" {
            return adopt(state, s, end).await;
        }
        start_cause(state, s, end, review).await;
        return false;
    }
}

/// The candidate in the goal folder is not kept (after its investigation): record that and put
/// the best back. False when the loop stopped.
pub(super) async fn drop_current(state: &Arc<AppState>, s: &Arc<Session>, end: RoundEnd) -> bool {
    let Some(g) = load(s) else { return false };
    if let Some(mut c) = cands_of(&g) {
        if let Some(i) = c.current.take() {
            c.ends[i] = end;
        }
        save(state, s, &c).await;
    }
    if let Err(e) = back_to_best(state, &g).await {
        fail(state, s, &e, false).await;
        return false;
    }
    true
}

/// '/goal 계속' with candidates under review: the best state back, then the next candidate.
pub(super) async fn resume(state: &Arc<AppState>, s: &Arc<Session>) -> bool {
    let Some(g) = load(s) else { return false };
    let Some(mut c) = cands_of(&g) else { return true };
    if let Err(e) = back_to_best(state, &g).await {
        fail(state, s, &e, false).await;
        return false;
    }
    if let Some(i) = c.current.take() {
        if c.ends[i].keep {
            c.queue.insert(0, i);
        }
    }
    save(state, s, &c).await;
    next(state, s).await
}

/// The rows of the other candidates. Gains left in the queue (another was kept) get their
/// review's verdict: passed, not investigated, or physically wrong. Returns the rows and the
/// passed ones (named in the next round message).
fn others(c: &Cands, except: Option<&str>) -> (Vec<Value>, Vec<Value>) {
    let mut out = Vec::new();
    let mut passed = Vec::new();
    for (k, e) in c.ends.iter().enumerate() {
        if except.is_some_and(|x| e.row["cand"] == x) {
            continue;
        }
        let mut r = e.row.clone();
        if c.queue.contains(&k) {
            let v = match r["review"]["verdict"].as_str() {
                Some("pass") => "passed",
                Some("no_cause") => "uninvestigated",
                Some("unphysical") => "unphysical",
                Some("score_only") => "scoreonly",
                _ => "notreviewed",
            };
            r["verdict"] = json!(v);
            if v == "passed" {
                passed.push(r.clone());
            }
        }
        out.push(r);
    }
    out.extend(c.rows.iter().cloned());
    (out, passed)
}

/// A candidate passed: keep it (it is in the goal folder) and end the round. Other candidates
/// that passed are moved to `r<round>-<name>` and named in the next round message.
pub(super) async fn adopt(state: &Arc<AppState>, s: &Arc<Session>, mut end: RoundEnd) -> bool {
    let Some(g) = load(s) else { return false };
    let Some(c) = cands_of(&g) else { return conclude_round(state, s, end).await };
    let me = end.row["cand"].as_str().unwrap_or("").to_owned();
    let (rows, waiting) = others(&c, Some(&me));
    end.others = rows;
    end.request = c.request.clone();
    end.request_error = c.request_error.clone();
    if !g.show_cmd.is_empty() {
        end.art_note = render(state, s, &g.id, &g.show_cmd, &g.dir, g.eval_minutes, &format!("r{}", end.round), None, end.cand).await.err();
    }
    let root = PathBuf::from(&g.dir).join(DIR);
    let round = end.round;
    let unreviewed: Vec<Value> = end.others.iter().filter(|r| r["verdict"] == "noreview").cloned().collect();
    let analysis = keep_analysis(&g, c.request.as_ref(), false).await;
    end.exempt = analysis.clone();
    let moves: Vec<String> = waiting.iter().chain(unreviewed.iter()).filter_map(|r| r["cand"].as_str().map(str::to_owned)).collect();
    let r2 = root.clone();
    let kept: Vec<(String, String)> = blocking(move || {
        let mut out = Vec::new();
        for n in moves {
            let to = r2.join(format!("r{round}-{n}"));
            let _ = std::fs::remove_dir_all(&to);
            if std::fs::rename(r2.join(&n), &to).is_ok() {
                out.push((n, to.to_string_lossy().into_owned()));
            }
        }
        clear_round_dirs(&r2, round + 1);
        Ok(out)
    })
    .await
    .unwrap_or_default();
    modify(state, s, |g| g.cands = None).await;
    let mut go_on = conclude_round(state, s, end).await;
    if !analysis.is_empty() {
        // The kept state now holds the analysis files too, so later reverts keep them.
        if let Some(g) = load(s) {
            match snapshot(state, &g, "goal best with analysis files").await {
                Ok(c) => {
                    modify(state, s, |g| {
                        g.best_commit = c;
                        g.note.push_str(&format!(" 실험 분석 파일({})은 남겼습니다.", analysis.join(", ")));
                    })
                    .await;
                }
                Err(e) => {
                    fail(state, s, &format!("파일 기록을 남기지 못했습니다: {e}"), false).await;
                    go_on = false;
                }
            }
        }
    }
    if !waiting.is_empty() {
        let mut t = format!("\n지난 {round}회차에 원인 검토를 통과했지만 채택하지 않은 후보가 있다. 점수가 더 좋은 후보를 채택했다.");
        for r in &waiting {
            let n = r["cand"].as_str().unwrap_or("");
            let path = kept.iter().find(|(k, _)| k == n).map(|(_, p)| format!(", 파일: {p}")).unwrap_or_default();
            let param = r["param"].as_str().unwrap_or("");
            t.push_str(&format!(
                "\n- {}{}{} ({}{}{path})",
                gj::cand_label(r),
                if param.is_empty() { String::new() } else { format!("[{param}] ") },
                cut_chars(r["hypothesis"].as_str().unwrap_or(""), 60),
                if r["gain"].as_f64().unwrap_or(0.0) >= 0.0 { "+" } else { "" },
                fmt_num(r["gain"].as_f64().unwrap_or(0.0))
            ));
        }
        t.push_str("\n이 후보를 지금 상태에 더할지는 네가 판단한다. 더하면 그 결과도 평가와 원인 검토를 받는다.");
        modify(state, s, |g| g.note.push_str(&t)).await;
    }
    unreviewed_note(state, s, round, &unreviewed, &kept).await;
    go_on
}

/// Item 56: the files an experiment request's analysis needs, copied from the candidate folders
/// ("main" first) into the goal folder before the folders go, so the analysis can run when the
/// result comes. `overwrite`: the goal folder is at the plain best state (no candidate kept), so
/// a candidate's newer version wins; otherwise the kept candidate's version stays. Returns the
/// copied paths (relative to the goal folder).
async fn keep_analysis(g: &Goal, request: Option<&Value>, overwrite: bool) -> Vec<String> {
    let Some(cmd) = request.and_then(|r| r["analysis"].as_str()) else { return Vec::new() };
    let dir = PathBuf::from(&g.dir);
    // The files are named as `command_files` reads them, but need not be in the goal folder yet.
    let rels: Vec<String> = split_args(cmd)
        .into_iter()
        .filter(|t| !t.contains("{file}") && !t.starts_with('-') && t.contains('.'))
        .map(|t| shown_path(&resolve(&dir, &t).to_string_lossy(), &g.dir))
        .filter(|p| !p.contains(':') && !p.starts_with('/') && !p.starts_with(DIR) && !p.starts_with(".."))
        .collect();
    let locks = lock_rels(g);
    let root = dir.join(DIR);
    blocking(move || {
        let mut out = Vec::new();
        for rel in rels {
            if is_lock(&locks, &rel) {
                continue;
            }
            let target = dir.join(&rel);
            if target.exists() && !overwrite {
                continue;
            }
            for n in std::iter::once("main").chain(NAMES) {
                let src = root.join(n).join(&rel);
                if !src.is_file() {
                    continue;
                }
                if std::fs::read(&src).ok() != std::fs::read(&target).ok() {
                    if let Some(parent) = target.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    std::fs::copy(&src, &target).map_err(|e| e.to_string())?;
                    out.push(rel.clone());
                }
                break;
            }
        }
        Ok(out)
    })
    .await
    .unwrap_or_default()
}

/// Item 55: candidates whose gain got no review were put aside; the next round message says so.
async fn unreviewed_note(state: &Arc<AppState>, s: &Arc<Session>, round: u64, rows: &[Value], kept: &[(String, String)]) {
    let mut t = String::new();
    for r in rows {
        let n = r["cand"].as_str().unwrap_or("");
        let folder = kept.iter().find(|(k, _)| k == n).map(|(_, p)| p.as_str());
        t.push_str(&retry::aside_note(round, &gj::cand_label(r), r, folder, r["review"]["why"].as_str().unwrap_or("")));
    }
    if !t.is_empty() {
        modify(state, s, |g| g.note.push_str(&t)).await;
    }
}

/// No candidate was kept: the round ends reverted, with every candidate recorded.
async fn conclude_none(state: &Arc<AppState>, s: &Arc<Session>, c: Cands) -> bool {
    let Some(g) = load(s) else { return false };
    let mut end = if let Some(first) = c.ends.iter().find(|e| e.verdict != EVAL_FAIL).or(c.ends.first()) {
        let mut e = first.clone();
        let (rows, _) = others(&c, e.row["cand"].as_str());
        e.others = rows;
        e
    } else {
        // Nothing measured: the best state is measured once for the card.
        let j = match judge_current(s, &g).await {
            Ok(j) => j,
            Err(Bad::Eval(e)) => {
                // Item 56: the best state fails too: the environment. Tried again later.
                let msg = format!("최고값 상태에서도 평가를 돌리지 못했습니다: {e}");
                if retry::schedule(state, s, "eval", &format!("r{}", c.round), &msg).await {
                    return false;
                }
                fail(state, s, &msg, false).await;
                return false;
            }
            Err(e) => {
                fail(state, s, e.msg(), false).await;
                return false;
            }
        };
        let mut rows = c.rows.clone();
        let row = if rows.is_empty() { gj::parse("") } else { rows.remove(0) };
        RoundEnd {
            round: c.round,
            verdict: row["verdict"].as_str().unwrap_or("nodiff").to_owned(),
            why: if c.rows.iter().any(|r| r["verdict"] == EVAL_FAIL) {
                "후보의 평가가 실패했거나, 후보가 파일을 바꾸지 않았거나 평가 파일을 고쳤습니다".into()
            } else {
                "후보가 파일을 바꾸지 않았거나 평가 파일을 고쳤습니다".into()
            },
            runs: j.runs,
            cand: j.stats.cand,
            best: j.stats.best,
            sigma: j.stats.sigma,
            df: j.stats.df,
            identical: j.identical,
            after: g.best_commit.clone(),
            row,
            others: rows,
            ..Default::default()
        }
    };
    end.keep = false;
    // Every candidate was put back already.
    end.at_best = true;
    end.request = c.request.clone();
    end.request_error = c.request_error.clone();
    let (root, round) = (PathBuf::from(&g.dir).join(DIR), c.round);
    let mut all = end.others.clone();
    all.push(end.row.clone());
    let unreviewed: Vec<Value> = all.into_iter().filter(|r| r["verdict"] == "noreview").collect();
    // The revert leaves these alone and the best state takes them (as in a one-candidate round).
    end.exempt = keep_analysis(&g, c.request.as_ref(), true).await;
    let moves: Vec<String> = unreviewed.iter().filter_map(|r| r["cand"].as_str().map(str::to_owned)).collect();
    let kept: Vec<(String, String)> = blocking(move || {
        let mut out = Vec::new();
        for n in moves {
            let to = root.join(format!("r{round}-{n}"));
            let _ = std::fs::remove_dir_all(&to);
            if std::fs::rename(root.join(&n), &to).is_ok() {
                out.push((n, to.to_string_lossy().into_owned()));
            }
        }
        clear_round_dirs(&root, round + 1);
        Ok(out)
    })
    .await
    .unwrap_or_default();
    modify(state, s, |g| g.cands = None).await;
    let go_on = conclude_round(state, s, end).await;
    unreviewed_note(state, s, round, &unreviewed, &kept).await;
    go_on
}

/// The goal ends: no candidate stays in the goal folder, and the candidate folders go.
pub(super) async fn at_finish(state: &Arc<AppState>, s: &Arc<Session>) {
    let Some(g) = load(s) else { return };
    if g.cands.is_some() || g.cand_swapped {
        if let Err(e) = back_to_best(state, &g).await {
            tracing::warn!("goal candidates at finish: {e}");
        }
        modify(state, s, |g| {
            g.cands = None;
            g.cand_swapped = false;
        })
        .await;
    }
    let root = PathBuf::from(&g.dir).join(DIR);
    let _ = blocking(move || {
        if root.exists() {
            std::fs::remove_dir_all(&root).map_err(|e| e.to_string())?;
        }
        Ok(())
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_wait_outside_while_evaluating() {
        let base = std::env::temp_dir().join(format!("labdesk-aside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("fit");
        std::fs::create_dir_all(dir.join(DIR).join("c1")).unwrap();
        std::fs::write(dir.join(DIR).join("c1").join("bad.js"), "x").unwrap();
        let away = base.join(format!("fit.{DIR}-aside"));
        {
            let _a = set_aside(&dir);
            assert!(!dir.join(DIR).exists() && away.join("c1").join("bad.js").is_file());
            // an overlapping run in the same folder shares the move
            {
                let _b = set_aside(&dir);
                assert!(!dir.join(DIR).exists());
            }
            assert!(!dir.join(DIR).exists(), "the outer run still evaluates");
            restore_aside(&dir);
            assert!(!dir.join(DIR).exists(), "no restore while a run is open");
        }
        assert!(dir.join(DIR).join("c1").join("bad.js").is_file() && !away.exists());
        // a folder left aside by a crash comes back
        std::fs::rename(dir.join(DIR), &away).unwrap();
        restore_aside(&dir);
        assert!(dir.join(DIR).join("c1").is_dir() && !away.exists());
        // no candidate folder: nothing moves, nothing breaks
        std::fs::remove_dir_all(dir.join(DIR)).unwrap();
        drop(set_aside(&dir));
        assert!(!dir.join(DIR).exists() && !away.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn copies_and_diffs() {
        let t = std::env::temp_dir().join(format!("labdesk-cand-{}", random_token()));
        let goal = t.join("goal");
        std::fs::create_dir_all(goal.join("sub")).unwrap();
        std::fs::write(goal.join("a.txt"), "1").unwrap();
        std::fs::write(goal.join("sub/b.txt"), "2").unwrap();
        std::fs::write(goal.join("labdesk-journal.md"), "j").unwrap();
        std::fs::create_dir_all(goal.join(DIR).join("c9")).unwrap();
        let c1 = goal.join(DIR).join("c1");
        let big = copy_tree(&goal, &c1, &[]).unwrap();
        assert!(big.is_empty());
        assert!(c1.join("a.txt").exists() && c1.join("sub/b.txt").exists());
        assert!(!c1.join("labdesk-journal.md").exists() && !c1.join(DIR).exists(), "no journal, no nested candidates");
        assert_eq!(diff_tree(&goal, &c1, &[]), (vec![], vec![]));
        std::fs::write(c1.join("a.txt"), "5").unwrap();
        std::fs::write(c1.join("new.txt"), "n").unwrap();
        std::fs::remove_file(c1.join("sub/b.txt")).unwrap();
        let (ch, del) = diff_tree(&goal, &c1, &[]);
        assert_eq!(ch, vec!["a.txt".to_string(), "new.txt".to_string()]);
        assert_eq!(del, vec!["sub/b.txt".to_string()]);
        // Putting the candidate in deletes sub/b.txt; the folder it leaves empty goes too.
        assert_eq!(write_in(&goal, &c1, &[]).unwrap(), 3);
        assert!(!goal.join("sub").exists(), "no empty folder left behind");
        assert_eq!(std::fs::read_to_string(goal.join("a.txt")).unwrap(), "5");
        // kept folders of older rounds go, the previous round's stay
        std::fs::create_dir_all(goal.join(DIR).join("r3-c2")).unwrap();
        std::fs::create_dir_all(goal.join(DIR).join("r4-c1")).unwrap();
        clear_round_dirs(&goal.join(DIR), 5);
        assert!(!goal.join(DIR).join("r3-c2").exists() && goal.join(DIR).join("r4-c1").exists() && !c1.exists());
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn locks_compare_relative_lower_case() {
        let g = Goal { dir: "C:\\g".into(), locks: [("C:\\g\\Eval.js".to_string(), "h".to_string())].into_iter().collect(), ..Default::default() };
        let l = lock_rels(&g);
        assert!(is_lock(&l, "eval.js") && is_lock(&l, "EVAL.js") && !is_lock(&l, "sim.js"));
    }

    #[test]
    fn subagent_model_one_family_below() {
        let newest: BTreeMap<String, String> = [("claude-haiku", "h"), ("claude-sonnet", "s"), ("claude-opus", "o"), ("claude-fable", "f")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        let pick = |f: Option<&str>| gr::pick_below(f, Some("sess"), &newest);
        assert_eq!(pick(Some("claude-fable")).as_deref(), Some("o"));
        assert_eq!(pick(Some("claude-opus")).as_deref(), Some("s"));
        assert_eq!(pick(Some("claude-sonnet")).as_deref(), Some("h"));
        assert_eq!(pick(Some("claude-haiku")).as_deref(), Some("h"));
        assert_eq!(pick(Some("gpt-sol")).as_deref(), Some("sess"));
        assert_eq!(pick(None).as_deref(), Some("sess"));
        let no_opus: BTreeMap<String, String> = newest.iter().filter(|(k, _)| *k != "claude-opus").map(|(k, v)| (k.clone(), v.clone())).collect();
        assert_eq!(gr::pick_below(Some("claude-fable"), None, &no_opus).as_deref(), Some("s"));
    }
}
