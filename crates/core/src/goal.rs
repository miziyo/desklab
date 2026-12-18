//! Goal loop (목표 순환): the user sets a goal and a fixed evaluation command with `/goal`, and
//! labdesk drives rounds by itself:
//!
//! 1. Measure the baseline and snapshot the goal folder (file history).
//! 2. Send a round message; the agent changes files in one turn.
//! 3. After the turn labdesk runs the evaluation itself. A better value is measured a second
//!    time and kept only when both runs beat the best; otherwise the folder goes back to the best
//!    snapshot, and the evaluation is run again to prove it.
//! 4. Repeat until the target, the round cap or the time cap.
//!
//! People decide only three things: a changed evaluation (the locked files changed), a real
//! (physical) experiment the agent asks for, and publishing (not part of the loop). Simulations
//! and computation need no approval.
//!
//! Hard rules, not prompt rules: the loop pauses on a failed or stopped turn, a broken
//! evaluation, a changed locked file, a revert that does not reproduce the best value, the stop
//! button, the emergency stop and an app restart. The goal lives in the session options
//! (`goal`), so it survives restarts, but a restarted goal comes back paused.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::goalab;
use super::goaljournal as gj;
use super::goalreview as gr;
use super::goalmeasure::{self as gm, Calib, Kind};
use super::goalstats::{self, Step};
use super::{AppState, NotifyKind, Queued, Session, cut_chars, enqueue_message, notify, now_ms_u64, random_token};

#[path = "goalcand.rs"]
mod cand;
#[path = "goalstall.rs"]
mod stall;
#[path = "goalretry.rs"]
pub(super) mod retry;
#[path = "goalchat.rs"]
pub(crate) mod chat;
#[path = "goalsim.rs"]
pub(crate) mod sim;

/// Client ids of round messages: `goal-<goal id>-<round>`.
pub(crate) const GOAL_PREFIX: &str = "goal-";
/// Control-queue ids of goal jobs (start, resume, approvals): run by the dispatcher, never sent to the agent.
const JOB_PREFIX: &str = "ctl-goal-";
const DEFAULT_ROUNDS: u64 = 5;
const MAX_ROUNDS: u64 = 50;
const DEFAULT_MINUTES: u64 = 120;
const MAX_MINUTES: u64 = 24 * 60;
const DEFAULT_EVAL_MINUTES: u64 = 10;
const MAX_EVAL_MINUTES: u64 = 120;
const MAX_LOCKS: usize = 20;
/// Item 4-43: locked files at most with the draft turn's files, and the largest such file.
const DRAFT_LOCKS: usize = 40;
const DRAFT_LOCK_MAX_BYTES: u64 = 20 * 1024 * 1024;
const LOCK_MAX_BYTES: u64 = 50 << 20;
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(60);
const OBJECTIVE_MAX: usize = 2000;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Goal {
    pub id: String,
    pub objective: String,
    /// Evaluation command, run in `dir` by labdesk (never by the agent's turn).
    pub eval: String,
    /// The goal folder: the evaluation runs here and it is snapshotted and reverted.
    pub dir: String,
    pub metric: String,
    pub maximize: bool,
    pub target: Option<f64>,
    pub max_rounds: u64,
    pub max_minutes: u64,
    pub eval_minutes: u64,
    /// Locked files (absolute path -> SHA-256). A change pauses the loop.
    pub locks: BTreeMap<String, String>,
    /// running | paused | waiting (a person decides) | done | stopped
    pub status: String,
    pub reason: String,
    /// The last round sent to the agent.
    pub round: u64,
    pub started: u64,
    /// When the goal stopped running (paused or waiting), 0 while it runs. Time spent stopped
    /// does not count toward the time cap.
    pub paused_at: u64,
    /// The last round whose result was measured (kept or reverted).
    pub evaluated_round: u64,
    /// Client id of the last round message sent, and its round. A round sent again gets a new
    /// id: the store drops a message whose id it already has.
    pub sent_id: String,
    pub sent_round: u64,
    pub baseline: Option<f64>,
    /// Mean of `best_runs`.
    pub best: Option<f64>,
    /// Fresh runs of the best state (never the runs that won it).
    pub best_runs: Vec<f64>,
    /// Noise pooled from closed groups of runs: sum of squared deviations and degrees of freedom.
    pub noise_ss: f64,
    pub noise_df: u64,
    /// The smallest gain that matters, in the metric's unit (0 = any gain).
    pub min_diff: f64,
    pub unit: String,
    /// Seconds one evaluation took (last calibration).
    pub eval_secs: f64,
    /// (round, candidate mean, best after the round), for the trend graph.
    pub trend: Vec<(u64, f64, f64)>,
    pub best_round: u64,
    pub best_commit: String,
    /// Paused before the round's result was measured: resuming measures it first.
    pub pending_eval: bool,
    /// Paused because a locked file changed.
    pub eval_changed: bool,
    /// Told to the agent in the next round message.
    pub note: String,
    /// A real-experiment request: {round, request, state: asked|approved, locks}.
    pub experiment: Option<Value>,
    /// "draft" while the agent drafts the evaluation; "loop" (or empty, older goals) after.
    pub phase: String,
    /// The current evaluation draft: {attempt, proposal, dir, state: asked|checked|failed, check}.
    pub draft: Option<Value>,
    pub draft_attempt: u64,
    /// Item 4-43: when the first draft request of this goal was sent (ms). Files created in the
    /// folder after it are locked with the evaluation (not the check's own outputs).
    pub draft_sent: u64,
    /// Item 4-43: the locked files that came from the draft turn (not from a command line).
    /// Approving a changed evaluation unlocks those of them that changed (a model file).
    pub draft_locks: Vec<String>,
    /// Command that writes result files (pictures, videos, text, tables) for the result check
    /// (item 4-41: Opus judges pairs of them): `{out}` is the folder, `{example}` an example name (empty: the current files).
    pub show_cmd: String,
    /// Result files per key (`d<attempt>e<i>` draft examples, `b<round>` baselines, `r<round>` candidates)
    /// and the score of each key.
    pub artifacts: BTreeMap<String, Vec<String>>,
    pub art_scores: BTreeMap<String, f64>,
    /// Before item 4-41: the open (or last) set of pairs a person answered. Kept for old goals.
    pub ab: Option<Value>,
    pub ab_seq: u64,
    /// Every answer: (key a, key b, winner key or "same"), and every pair asked.
    pub ab_log: Vec<(String, String, String)>,
    pub ab_asked: Vec<(String, String)>,
    /// The PC-connected instrument (item 47): {state: pending|drafting|asked|probed|approved|changed,
    /// attempt, request, proposal, check, folderHash, armed (first state change approved), tripped}.
    pub instrument: Option<Value>,
    pub inst_attempt: u64,
    /// Real measurements allowed and used (every physical run counts, failed ones too).
    pub meas_budget: u64,
    pub meas_used: u64,
    /// {points: [...], calibrations, calibratedBatch, confirmLeft, structureBad, final, calibPending}
    pub meas: Value,
    /// A batch waiting for a click or for the morning: {batch, round, request}.
    pub meas_wait: Option<Value>,
    pub meas_seq: u64,
    /// The measure command may have left an output on: set before each run, cleared by the safe-off.
    pub output_on: bool,
    /// Round journal (item 48): one row per improvement round, see goaljournal.rs.
    pub journal: Vec<Value>,
    /// The goal folder already had a journal file (earlier goals) when this goal started.
    pub journal_prior: bool,
    /// A gain waiting for its cause investigation (item 49): {end: RoundEnd, review}.
    pub cause: Option<Value>,
    /// Item 51: the round whose message asked for three candidates (folders made for it).
    pub cand_round: u64,
    /// The model the candidates' subagents were asked to use, and the big files not copied.
    pub cand_model: String,
    pub cand_big: Vec<String>,
    /// Item 4-46 stage 7: when labdesk starts the workers, the main turn only chooses
    /// the hypotheses; labdesk starts one worker per candidate. Set when a round is sent.
    pub workers: bool,
    /// The workers of this round started and have not all finished: a pause, the emergency stop
    /// or a restart cut them off. Their half-done folders go back before anything is measured.
    pub workers_open: bool,
    /// The candidates of the open round while they are reviewed one by one (cand::Cands).
    pub cands: Option<Value>,
    /// A candidate is in the goal folder while the candidates are measured: a restart then puts
    /// the best state back before anything else.
    pub cand_swapped: bool,
    /// Item 54: rounds in a row with nothing kept, since the last adoption or proposal.
    pub stall: u64,
    /// Proposals since the last adoption (after the second, a stall brings the problem review).
    pub proposals: u64,
    /// The proposal in force: {n, round, items, model}. Every proposal of the goal is also in
    /// `proposal_log`.
    pub proposal: Option<Value>,
    pub proposal_log: Vec<Value>,
    /// The problem review waiting for a decision: {round, issues, objective, evalNote, model}.
    pub redefine: Option<Value>,
    /// Problem reviews made, and the objective texts changed by them.
    pub redefines: u64,
    /// Told in the next round message like `note`, but a round's conclusion (which replaces
    /// `note`) does not drop it: the objective changed while a round ran.
    pub next_note: String,
    /// Item 55: a failed turn or review waiting to be tried again:
    /// {kind: round|cause|review, key, attempt, at (ms), why, limit, token}.
    pub retry: Option<Value>,
    /// Paused by an app restart: it goes on by itself a minute later.
    pub auto_resume: bool,
    /// Item 4-39: the loop moved to another model: {at, round, from, to, limit, why}.
    pub switches: Vec<Value>,
    /// Item 4-51: the automatic other-company reviewer failed; this loop reviews with the
    /// one-family-up Claude model.
    #[serde(default)]
    pub review_fallback: bool,
    /// Item 4-41: new drafts asked because the model's picks did not match the scores.
    pub pair_redrafts: u64,
    /// Item 4-41: the last result check: {attempt, state: ok|mismatch|skipped, counted, agree, model, why}.
    pub pair_check: Option<Value>,
    /// Item 4-43: concluded rounds in a row where every measured candidate scored exactly the
    /// best (the evaluation did not move).
    pub flat: u64,
    /// Item 4-43: the last draft gate: {attempt, state: ok|redraft|warn|skipped, kind, shortcuts, movable, why, fix, model}.
    pub gate: Option<Value>,
    /// Simulation harness (goalsim.rs): {logs, versionCmd, version, kpis, checks, gate}.
    pub sim: Value,
}

/// What a measured round needs to be concluded: kept or reverted, recorded and shown. Saved in
/// the goal while the agent investigates the cause of a gain (item 49).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RoundEnd {
    round: u64,
    keep: bool,
    verdict: String,
    why: String,
    runs: Vec<f64>,
    cand: f64,
    best: f64,
    gain: f64,
    lo: f64,
    hi: f64,
    sigma: f64,
    df: u64,
    identical: bool,
    files: Vec<String>,
    after: String,
    exempt: Vec<String>,
    request: Option<Value>,
    request_error: Option<String>,
    /// {"ok": request} or {"err": why}.
    measure_req: Option<Value>,
    art_note: Option<String>,
    row: Value,
    /// Item 51: fresh runs already taken to confirm a candidate (used as the new best's runs).
    fresh: Vec<f64>,
    /// Item 51: the rows of the round's other candidates, recorded with this one.
    others: Vec<Value>,
    /// Item 51: the goal folder is already at the best state (no candidate kept): the revert
    /// only proves it.
    at_best: bool,
}

/// The measured result of the folder as it is now (see `judge_current`).
struct Judged {
    runs: Vec<f64>,
    step: Step,
    stats: goalstats::Stats,
    why: String,
    identical: bool,
}

/// Why a measurement stopped (item 56): the evaluation failed (the command ended with an error,
/// printed no number, or ran past its time) or something else (no time left).
#[derive(Debug)]
pub(super) enum Bad {
    Eval(String),
    Other(String),
}

impl Bad {
    pub(super) fn msg(&self) -> &str {
        match self {
            Bad::Eval(m) | Bad::Other(m) => m,
        }
    }
}

/// Why a revert could not be proven (item 56): files did not come back (often a file another
/// program holds open), the evaluation failed at the best state (the environment), or the value
/// does not agree with the best even over three runs (a person has to look).
#[derive(Debug)]
pub(super) enum RevertErr {
    Files(String),
    Eval(String),
    Other(String),
}

impl std::fmt::Display for RevertErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RevertErr::Files(m) | RevertErr::Eval(m) | RevertErr::Other(m) => f.write_str(m),
        }
    }
}

impl From<RevertErr> for String {
    fn from(e: RevertErr) -> String {
        e.to_string()
    }
}

/// The verdict of a round (or candidate) whose evaluation failed after the agent's changes.
pub(super) const EVAL_FAIL: &str = "evalfail";

impl Goal {
    fn drafting(&self) -> bool {
        self.phase == "draft"
    }
    pub(crate) fn active(&self) -> bool {
        matches!(self.status.as_str(), "running" | "paused" | "waiting")
    }
    fn target_reached(&self) -> bool {
        match (self.target, self.best) {
            (Some(t), Some(b)) => if self.maximize { b >= t } else { b <= t },
            _ => false,
        }
    }
    fn direction(&self) -> &'static str {
        if self.maximize { "클수록 좋음" } else { "작을수록 좋음" }
    }
    fn lock_names(&self) -> Vec<String> {
        self.locks.keys().map(|p| shown_path(p, &self.dir)).collect()
    }
}

impl Goal {
    /// Pooled noise including the best's live group.
    fn sigma_df(&self, extra: &[f64]) -> (f64, u64) {
        let ss = self.noise_ss + goalstats::sum_sq(&self.best_runs) + goalstats::sum_sq(extra);
        let df = self.noise_df + (self.best_runs.len().saturating_sub(1) + extra.len().saturating_sub(1)) as u64;
        (if df > 0 { (ss / df as f64).sqrt() } else { 0.0 }, df)
    }
    /// No run so far has differed from another of the same state.
    fn identical(&self) -> bool {
        self.noise_ss <= 0.0 && goalstats::all_same(&self.best_runs)
    }
    fn over_time(&self) -> bool {
        now_ms_u64().saturating_sub(self.started) >= self.max_minutes * 60_000
    }
    fn with_unit(&self, v: f64) -> String {
        if self.unit.is_empty() { fmt_num(v) } else { format!("{} {}", fmt_num(v), self.unit) }
    }
}

fn mark_paused(g: &mut Goal) {
    if g.paused_at == 0 {
        g.paused_at = now_ms_u64();
    }
}

/// Back to running. Time spent paused or waiting moves the start forward.
fn run_again(g: &mut Goal) {
    if g.paused_at > 0 {
        g.started += now_ms_u64().saturating_sub(g.paused_at);
        g.paused_at = 0;
    }
    g.status = "running".into();
    g.reason.clear();
    g.auto_resume = false;
}

/// `p` relative to `dir` when inside it, else as is.
fn shown_path(p: &str, dir: &str) -> String {
    let (pn, dn) = (p.replace('\\', "/"), dir.replace('\\', "/"));
    let dn = dn.trim_end_matches('/');
    match pn.strip_prefix(dn) {
        Some(rest) if rest.starts_with('/') => rest[1..].to_owned(),
        _ => p.to_owned(),
    }
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

fn opt_num(v: Option<f64>) -> String {
    v.map(fmt_num).unwrap_or_else(|| "—".into())
}

pub(crate) fn is_goal_id(client_id: &str) -> bool {
    client_id.starts_with(GOAL_PREFIX)
}

pub(crate) fn is_job_id(client_id: &str) -> bool {
    client_id.starts_with(JOB_PREFIX)
}

/// True for a message that is a `/goal` command (it must never reach the agent).
pub(crate) fn is_goal_command(text: &str) -> bool {
    let t = text.trim_start();
    t.strip_prefix("/goal").is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
}

// ---------------------------------------------------------------------------------------------
// Parsing

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Spec {
    pub objective: String,
    pub eval: String,
    pub dir: Option<String>,
    pub metric: Option<String>,
    pub maximize: Option<bool>,
    pub target: Option<f64>,
    pub rounds: Option<u64>,
    pub minutes: Option<u64>,
    pub eval_minutes: Option<u64>,
    pub locks: Vec<String>,
    pub min_diff: Option<f64>,
    pub unit: Option<String>,
    /// Instrument to connect (model name or serial), and the real-measurement budget.
    pub instrument: Option<String>,
    pub meas_budget: Option<u64>,
    /// Thread 2026-12-17: log files, solver version command, KPIs and physics checks.
    pub sim: Value,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Cmd {
    Status,
    Pause,
    Resume,
    End,
    /// Approve a changed evaluation (the round the card was for).
    AcceptEval(Option<u64>),
    /// Put the changed evaluation and the round's changes back to the best state, then go on.
    RestoreEval(Option<u64>),
    ApproveExperiment(Option<u64>),
    RejectExperiment(Option<u64>),
    /// Item 54: the problem review's card: change the objective text as proposed, or keep it.
    ApplyRedefine(Option<u64>),
    /// Item 55: a waiting retry's timer (its token).
    Retry(String),
    KeepGoal(Option<u64>),
    /// Run the draft's commands (when the project does not allow commands without asking).
    DraftCheck(Option<u64>),
    /// Approve draft `attempt`, optionally with the smallest gain that matters.
    DraftApprove(Option<u64>, Option<f64>),
    /// Ask for a new draft with the user's note.
    DraftFix(Option<u64>, String),
    Result(String),
    /// A real experiment's measured value typed in by hand.
    ResultValue(f64),
    /// Connect an instrument (model name or serial): the agent drafts the scripts and limits.
    Instrument(String),
    InstrumentCheck(Option<u64>),
    InstrumentApprove(Option<u64>),
    InstrumentFix(Option<u64>, String),
    /// Run (or refuse) the measurement batch that waits for a click.
    MeasureGo(Option<u64>),
    MeasureSkip(Option<u64>),
    /// After a trip: a person checked the instrument.
    TripClear,
    /// The safe-off failed and a person checked by hand that the output is off.
    OutputChecked,
    CalibApprove(Option<u64>),
    CalibRevert(Option<u64>),
    Start(Spec),
}

fn key_of(line: &str) -> Option<(&'static str, &str)> {
    let i = line.find([':', '：'])?;
    let key = line[..i].trim().to_lowercase();
    let value = line[i..].trim_start_matches([':', '：']).trim();
    let k = match key.as_str() {
        "평가" | "eval" => "eval",
        "폴더" | "dir" | "folder" => "dir",
        "지표" | "metric" => "metric",
        "목표값" | "target" => "target",
        "예산" | "budget" => "budget",
        "잠금" | "lock" | "locks" => "lock",
        "시간제한" | "timeout" => "timeout",
        "최소차이" | "min_diff" | "mindiff" => "min_diff",
        "단위" | "unit" => "unit",
        "기구" | "instrument" => "instrument",
        "로그" | "logs" | "log" => "logs",
        "버전" | "version" => "version",
        "kpi" | "kpis" => "kpis",
        "검사" | "checks" | "check" => "checks",
        "망가진 사례" | "망가진사례" | "mutants" => "mutants",
        "정답 사례" | "정답사례" | "refs" => "refs",
        _ => return None,
    };
    Some((k, value))
}

/// Minutes from "2시간", "30분", "1h", "45m", "90min" or a bare number (minutes).
fn minutes_of(tok: &str) -> Option<u64> {
    let t = tok.trim().to_lowercase();
    let num = |s: &str| s.trim().parse::<f64>().ok().filter(|n| *n > 0.0);
    if let Some(n) = t.strip_suffix("시간").or_else(|| t.strip_suffix('h')).and_then(num) {
        return Some((n * 60.0).round() as u64);
    }
    if let Some(n) = t.strip_suffix("분").or_else(|| t.strip_suffix("min")).or_else(|| t.strip_suffix('m')).and_then(num) {
        return Some(n.round() as u64);
    }
    num(&t).map(|n| n.round() as u64)
}

pub(crate) fn parse_spec(body: &str) -> Result<Spec, String> {
    let mut spec = Spec::default();
    let mut objective: Vec<&str> = Vec::new();
    for line in body.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let Some((key, value)) = key_of(t) else {
            objective.push(t);
            continue;
        };
        match key {
            "eval" => spec.eval = value.to_owned(),
            "dir" => spec.dir = Some(value.trim_matches('"').to_owned()).filter(|d| !d.is_empty()),
            "metric" => {
                for tok in value.split_whitespace() {
                    match tok.to_lowercase().as_str() {
                        "최대" | "max" | "높을수록" | "클수록" => spec.maximize = Some(true),
                        "최소" | "min" | "낮을수록" | "작을수록" => spec.maximize = Some(false),
                        _ if spec.metric.is_none() => spec.metric = Some(tok.to_owned()),
                        _ => {}
                    }
                }
            }
            "target" => spec.target = Some(value.parse::<f64>().map_err(|_| format!("목표값이 숫자가 아닙니다: {value}"))?),
            "budget" => {
                let toks: Vec<&str> = value.split([' ', ',']).filter(|t| !t.is_empty()).collect();
                let mut i = 0;
                while i < toks.len() {
                    let tok = toks[i];
                    i += 1;
                    // "실측 10회" or "실측10회": the real-measurement budget.
                    if let Some(rest) = tok.strip_prefix("실측") {
                        let t = if rest.is_empty() {
                            i += 1;
                            toks.get(i - 1).copied().unwrap_or("")
                        } else {
                            rest
                        };
                        let n = t.trim_end_matches('회').parse::<u64>().ok().filter(|n| (1..=gm::MAX_BUDGET).contains(n));
                        spec.meas_budget = Some(n.ok_or_else(|| format!("실측 예산을 읽지 못했습니다: {t} (예: 실측 10회)"))?);
                        continue;
                    }
                    if let Some(n) = tok.strip_suffix('회').and_then(|n| n.trim().parse::<u64>().ok()) {
                        spec.rounds = Some(n);
                    } else if let Ok(n) = tok.parse::<u64>() {
                        spec.rounds = Some(n);
                    } else if let Some(m) = minutes_of(tok) {
                        spec.minutes = Some(m);
                    } else {
                        return Err(format!("예산을 읽지 못했습니다: {tok} (예: 예산: 5회 2시간)"));
                    }
                }
            }
            "lock" => spec.locks.extend(value.split(',').map(|p| p.trim().trim_matches('"').to_owned()).filter(|p| !p.is_empty())),
            "timeout" => spec.eval_minutes = Some(minutes_of(value).ok_or_else(|| format!("시간제한을 읽지 못했습니다: {value}"))?),
            "min_diff" => {
                let v = value.parse::<f64>().map_err(|_| format!("최소차이가 숫자가 아닙니다: {value}"))?;
                if !(v >= 0.0 && v.is_finite()) {
                    return Err("최소차이는 0 이상이어야 합니다".into());
                }
                spec.min_diff = Some(v);
            }
            "unit" => spec.unit = Some(cut_chars(value, 20)).filter(|u| !u.is_empty()),
            "instrument" => spec.instrument = Some(cut_chars(value, 200)).filter(|u| !u.is_empty()),
            "logs" => spec.sim["logs"] = json!(value.split(',').map(|p| p.trim().trim_matches('"')).filter(|p| !p.is_empty()).take(8).collect::<Vec<_>>()),
            "version" => spec.sim["versionCmd"] = json!(cut_chars(value, 300)),
            "kpis" => spec.sim["kpis"] = json!(sim::parse_kpi_line(value)?),
            "checks" => spec.sim["checks"]["cmd"] = json!(cut_chars(value, 500)),
            "mutants" => spec.sim["checks"]["mutants"] = json!(sim::parse_case_line(value)?),
            "refs" => spec.sim["checks"]["refs"] = json!(sim::parse_case_line(value)?),
            _ => {}
        }
    }
    spec.objective = objective.join("\n");
    if spec.sim["checks"].is_object() && spec.sim["checks"]["cmd"].as_str().unwrap_or("").is_empty() {
        return Err("망가진 사례와 정답 사례는 검사 명령(검사: ...)과 함께 씁니다".into());
    }
    if spec.objective.is_empty() {
        return Err("목표를 적으세요. 예: /goal 분류 정확도를 0.9 이상으로".into());
    }
    if spec.objective.chars().count() > OBJECTIVE_MAX {
        return Err(format!("목표 글이 너무 깁니다 ({OBJECTIVE_MAX}자까지)"));
    }
    if spec.rounds == Some(0) || spec.minutes == Some(0) || spec.eval_minutes == Some(0) {
        return Err("예산과 시간제한은 0보다 커야 합니다".into());
    }
    Ok(spec)
}

pub(crate) fn parse_command(text: &str) -> Result<Cmd, String> {
    if !is_goal_command(text) {
        return Err("/goal 명령이 아닙니다".into());
    }
    let rest = text.trim_start()["/goal".len()..].trim();
    if rest.is_empty() {
        return Ok(Cmd::Status);
    }
    let first = rest.lines().next().unwrap_or("").trim();
    let single = !rest.contains('\n');
    let words: Vec<&str> = first.split_whitespace().collect();
    // A decision may name the round of the card it came from: `/goal 실험승인 3`.
    let round = words.get(1).and_then(|w| w.parse::<u64>().ok());
    let decision = single && words.len() <= 2 && (words.len() == 1 || round.is_some());
    let bare = single && words.len() == 1;
    Ok(match words.first().copied().unwrap_or("") {
        "멈춤" | "pause" if bare => Cmd::Pause,
        "계속" | "resume" if bare => Cmd::Resume,
        "끝" | "end" | "stop" if bare => Cmd::End,
        "평가승인" if decision => Cmd::AcceptEval(round),
        "평가되돌림" if decision => Cmd::RestoreEval(round),
        "실험승인" if decision => Cmd::ApproveExperiment(round),
        "실험거절" if decision => Cmd::RejectExperiment(round),
        "목표고치기" if decision => Cmd::ApplyRedefine(round),
        "재시도" if single && words.len() == 2 => Cmd::Retry(words[1].to_owned()),
        "그대로계속" if decision => Cmd::KeepGoal(round),
        "초안확인" if decision => Cmd::DraftCheck(round),
        "초안승인" if single && words.len() <= 3 && (words.len() == 1 || round.is_some()) => {
            let min = match words.get(2) {
                Some(w) => Some(w.parse::<f64>().ok().filter(|v| *v >= 0.0 && v.is_finite()).ok_or("최소 의미 차이는 0 이상의 숫자여야 합니다")?),
                None => None,
            };
            Cmd::DraftApprove(round, min)
        }
        "기구확인" if decision => Cmd::InstrumentCheck(round),
        "기구승인" if decision => Cmd::InstrumentApprove(round),
        "기구수정" if single && round.is_some() && words.len() >= 3 => {
            let note = first.splitn(3, char::is_whitespace).nth(2).unwrap_or("").trim().to_owned();
            Cmd::InstrumentFix(round, cut_chars(&note, 1000))
        }
        "기구" if single && words.len() >= 2 => Cmd::Instrument(cut_chars(first.split_once(char::is_whitespace).map(|x| x.1).unwrap_or("").trim(), 200)),
        "실측승인" if decision => Cmd::MeasureGo(round),
        "실측거절" if decision => Cmd::MeasureSkip(round),
        "트립해제" if bare => Cmd::TripClear,
        "출력확인" if bare => Cmd::OutputChecked,
        "보정승인" if decision => Cmd::CalibApprove(round),
        "보정되돌림" if decision => Cmd::CalibRevert(round),
        "결과값" if single && words.len() == 2 => {
            Cmd::ResultValue(words[1].parse::<f64>().ok().filter(|v| v.is_finite()).ok_or("결과값은 숫자여야 합니다")?)
        }
        "초안수정" if single && round.is_some() && words.len() >= 3 => {
            let note = first.splitn(3, char::is_whitespace).nth(2).unwrap_or("").trim().to_owned();
            Cmd::DraftFix(round, cut_chars(&note, 1000))
        }
        _ => match first.strip_prefix("결과").filter(|r| single && r.starts_with(char::is_whitespace)) {
            Some(path) => Cmd::Result(path.trim().trim_matches('"').to_owned()),
            None => Cmd::Start(parse_spec(rest)?),
        },
    })
}

/// The metric from an evaluation's output, read from the end: a JSON line with the key, a
/// `name=value` or `name: value` line, or a last line that is just a number.
pub(crate) fn parse_metric(out: &str, names: &[&str]) -> Option<f64> {
    parse_named_metric(out, names).or_else(|| {
        let last = out.lines().rev().map(str::trim).find(|l| !l.is_empty())?;
        last.parse::<f64>().ok()
    }).filter(|x| x.is_finite())
}

/// Item 4-61: a judgment must find the requested name in the output.
pub(crate) fn parse_named_metric(out: &str, names: &[&str]) -> Option<f64> {
    let num = |v: &Value| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()));
    for line in out.lines().rev() {
        let t = line.trim();
        if t.starts_with('{') {
            if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(t) {
                if let Some(v) = names.iter().find_map(|n| m.get(*n).and_then(num)) {
                    return Some(v);
                }
            }
            continue;
        }
        let lower = t.to_lowercase();
        for n in names {
            if let Some(rest) = lower.strip_prefix(&n.to_lowercase()) {
                let rest = rest.trim_start();
                if let Some(v) = rest.strip_prefix(['=', ':']) {
                    let v = v.trim().split_whitespace().next().unwrap_or("");
                    if let Ok(x) = v.trim_end_matches([',', ';']).parse::<f64>() {
                        return Some(x);
                    }
                }
            }
        }
    }
    None
}

/// The body of the first fenced block whose info string is exactly `info`. None when there is
/// no such block.
fn fenced_block(answer: &str, info: &str) -> Option<Result<String, String>> {
    let open = format!("```{info}");
    let mut inside = false;
    let mut found = false;
    let mut body = String::new();
    for line in answer.lines() {
        let t = line.trim();
        if !inside {
            if t.strip_prefix(open.as_str()).is_some_and(|r| r.trim().is_empty()) {
                inside = true;
                found = true;
            }
        } else if t.starts_with("```") {
            inside = false;
            break;
        } else {
            body.push_str(line);
            body.push('\n');
        }
    }
    if !found {
        return None;
    }
    if inside {
        return Some(Err("코드 블록이 닫히지 않았습니다".into()));
    }
    Some(Ok(body))
}

/// A real-experiment request in the agent's final answer: a fenced block whose info string is
/// `experiment-request`, holding one JSON object. None when there is no such block.
pub(crate) fn experiment_request(answer: &str) -> Option<Result<Value, String>> {
    fenced_block(answer, "experiment-request").map(|r| r.and_then(|b| check_request(&b)))
}

/// An evaluation draft in the agent's final answer (`eval-proposal` block), checked.
pub(crate) fn eval_proposal(answer: &str) -> Option<Result<Value, String>> {
    fenced_block(answer, "eval-proposal").map(|r| r.and_then(|b| check_proposal(&b)))
}

fn check_proposal(body: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_str(body.trim()).map_err(|e| format!("JSON이 아닙니다: {e}"))?;
    let m = v.as_object().ok_or("JSON 객체가 아닙니다")?;
    let text = |k: &str| m.get(k).and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let explain: Vec<String> = m
        .get("explain")
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|l| l.as_str()).map(|l| cut_chars(l.trim(), 300)).filter(|l| !l.is_empty()).take(8).collect())
        .unwrap_or_default();
    if explain.is_empty() {
        return Err("explain(쉬운 설명 문장 배열)이 없습니다".into());
    }
    let metric = text("metric").ok_or("metric이 없습니다")?;
    if metric.len() > 40 || !metric.chars().all(|c| c.is_alphanumeric() || "_.-".contains(c)) {
        return Err("metric 이름은 영문, 숫자, _ . - 만 씁니다".into());
    }
    let direction = text("direction").unwrap_or_else(|| "max".into());
    if direction != "max" && direction != "min" {
        return Err("direction은 \"max\" 또는 \"min\"입니다".into());
    }
    let eval = text("eval").ok_or("eval(평가 명령)이 없습니다")?;
    let examples_cmd = text("examples_cmd").ok_or("examples_cmd(예 확인 명령)가 없습니다")?;
    let show_cmd = text("show_cmd").ok_or("show_cmd(결과물 만들기 명령)가 없습니다")?;
    if !show_cmd.contains("{out}") {
        return Err("show_cmd에 결과물 폴더 자리 {out}이 없습니다".into());
    }
    let mut examples = Vec::new();
    for e in m.get("examples").and_then(|x| x.as_array()).ok_or("examples(좋은 예와 나쁜 예)가 없습니다")?.iter().take(12) {
        let name = e.get("name").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()).ok_or("예에 name이 없습니다")?;
        let kind = e.get("kind").and_then(|x| x.as_str()).unwrap_or("");
        if kind != "good" && kind != "bad" {
            return Err(format!("예 '{name}'의 kind는 \"good\" 또는 \"bad\"입니다"));
        }
        let source = e.get("source").and_then(|x| x.as_str()).map(str::trim).unwrap_or("");
        examples.push(json!({ "name": cut_chars(name, 80), "kind": kind, "source": cut_chars(source, 40) }));
    }
    let kinds = |k: &str| examples.iter().filter(|e| e["kind"] == k).count();
    if kinds("good") == 0 || kinds("bad") == 0 {
        return Err("좋은 예와 나쁜 예가 각각 하나 이상 있어야 합니다".into());
    }
    let min_diff = m.get("min_diff").and_then(|x| x.as_f64()).filter(|v| *v >= 0.0 && v.is_finite()).unwrap_or(0.0);
    let sim = sim::parse_proposal(m)?;
    let mut out = json!({
        "explain": explain,
        "metric": metric,
        "unit": text("unit").map(|u| cut_chars(&u, 20)).unwrap_or_default(),
        "direction": direction,
        "eval": cut_chars(&eval, 500),
        "examplesCmd": cut_chars(&examples_cmd, 500),
        "showCmd": cut_chars(&show_cmd, 500),
        "examples": examples,
        "minDiff": min_diff,
        "meaning": text("meaning").map(|t| cut_chars(&t, 300)),
        "dir": text("dir"),
    });
    if !sim.is_null() {
        out["sim"] = sim;
    }
    Ok(out)
}

/// Example scores from the check command: JSON lines `{"name", "value"}`, or one JSON array or
/// `{"examples": [...]}` object.
pub(crate) fn parse_example_scores(out: &str) -> BTreeMap<String, f64> {
    fn take(map: &mut BTreeMap<String, f64>, v: &Value) {
        if let (Some(n), Some(x)) = (v.get("name").and_then(|n| n.as_str()), v.get("value").and_then(|x| x.as_f64())) {
            if x.is_finite() {
                map.insert(n.trim().to_owned(), x);
            }
        }
    }
    let mut map = BTreeMap::new();
    for line in out.lines() {
        if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
            take(&mut map, &v);
        }
    }
    if map.is_empty() {
        if let Ok(v) = serde_json::from_str::<Value>(out.trim()) {
            let list = v.as_array().cloned().or_else(|| v.get("examples").and_then(|e| e.as_array()).cloned()).unwrap_or_default();
            for e in &list {
                take(&mut map, e);
            }
        }
    }
    map
}

fn check_request(body: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_str(body.trim()).map_err(|e| format!("JSON이 아닙니다: {e}"))?;
    let m = v.as_object().ok_or("JSON 객체가 아닙니다")?;
    let text = |k: &str| m.get(k).and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let decision = text("decision").ok_or("decision(정할 것)이 없습니다")?;
    let measure = text("measure").ok_or("measure(측정 방법)가 없습니다")?;
    let analysis = text("analysis").ok_or("analysis(분석 명령)가 없습니다")?;
    if !analysis.contains("{file}") {
        return Err("analysis 명령에 결과 파일 자리 {file}이 없습니다".into());
    }
    let prediction = m.get("prediction").and_then(|x| x.as_f64()).ok_or("prediction(예상 값)이 숫자가 아닙니다")?;
    let interval = match m.get("interval") {
        None | Some(Value::Null) => None,
        Some(x) => {
            let a = x.as_array().filter(|a| a.len() == 2).ok_or("interval은 [낮음, 높음] 두 숫자여야 합니다")?;
            let (lo, hi) = (a[0].as_f64(), a[1].as_f64());
            match (lo, hi) {
                (Some(lo), Some(hi)) if lo <= hi => Some(json!([lo, hi])),
                _ => return Err("interval은 [낮음, 높음] 두 숫자여야 합니다".into()),
            }
        }
    };
    let cost = m.get("cost_krw").and_then(|x| x.as_f64()).filter(|c| *c >= 0.0);
    Ok(json!({
        "decision": cut_chars(&decision, 500),
        "prediction": prediction,
        "interval": interval,
        "design": text("design").map(|d| cut_chars(&d, 1500)),
        "measure": cut_chars(&measure, 1000),
        "costKrw": cost,
        "analysis": cut_chars(&analysis, 500),
    }))
}

// ---------------------------------------------------------------------------------------------
// Files, hashes and commands

fn split_args(line: &str) -> Vec<String> {
    super::split_args(line)
}

fn resolve(base: &Path, p: &str) -> PathBuf {
    let pb = PathBuf::from(p);
    if pb.is_absolute() { pb } else { base.join(pb) }
}

fn canonical(p: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(p).ok().map(super::strip_verbatim)
}

/// Files named in a command line that exist (relative to `dir`), skipping the `{file}` slot.
fn command_files(cmdline: &str, dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for tok in split_args(cmdline) {
        if tok.contains("{file}") || tok.starts_with('-') || !tok.contains('.') {
            continue;
        }
        let p = resolve(dir, &tok);
        if p.is_file() {
            if let Some(c) = canonical(&p) {
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        }
    }
    out
}

/// Item 4-43: files in the draft's folder created since the first draft request (`since_ms`),
/// not already in `have`: code first, then the smaller ones, up to `DRAFT_LOCKS` with `have`.
fn draft_created(dir: &str, since_ms: u64, have: &[PathBuf]) -> Vec<PathBuf> {
    if since_ms == 0 {
        return Vec::new();
    }
    // Two seconds of slack for coarse file times.
    let since = std::time::UNIX_EPOCH + Duration::from_millis(since_ms.saturating_sub(2000));
    let root = PathBuf::from(dir);
    let mut found: Vec<(bool, u64, PathBuf)> = Vec::new();
    for (rel, len) in cand::walk(&root) {
        if len > DRAFT_LOCK_MAX_BYTES || rel.split('/').any(|part| part.starts_with("labdesk-")) || looks_like_output(&rel) {
            continue;
        }
        let p = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        let Ok(created) = std::fs::metadata(&p).and_then(|m| m.created()) else { continue };
        if created < since {
            continue;
        }
        let Some(c) = canonical(&p) else { continue };
        if !have.contains(&c) {
            found.push((!is_code_file(&rel), len, c));
        }
    }
    found.sort();
    found.into_iter().take(DRAFT_LOCKS.saturating_sub(have.len())).map(|(_, _, p)| p).collect()
}

/// A cache, log or result file by its name or folder: an evaluation may write it again later
/// (when the model changes), so it is not locked.
fn looks_like_output(rel: &str) -> bool {
    const EXT: &[&str] = &["log", "tmp", "pkl", "pickle", "cache", "lock", "pid"];
    const DIRS: &[&str] = &["cache", ".cache", "out", "output", "outputs", "results", "tmp", "temp", "logs"];
    let lower = rel.to_ascii_lowercase();
    let mut parts: Vec<&str> = lower.split('/').collect();
    let name = parts.pop().unwrap_or("");
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    EXT.contains(&ext) || parts.iter().any(|d| DIRS.contains(d))
}

/// The hashes of the draft turn's files that the check's commands did not write (`start`: before
/// the commands ran). A file that cannot be read is left out.
async fn draft_locks(created: Vec<PathBuf>, start: std::time::SystemTime) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for p in created {
        let Ok(m) = tokio::fs::metadata(&p).await else { continue };
        if m.modified().is_ok_and(|t| t >= start) {
            continue;
        }
        if let Ok(h) = hash_file(&p).await {
            out.insert(p.to_string_lossy().into_owned(), h);
        }
    }
    out
}

async fn hash_file(p: &Path) -> Result<String, String> {
    let meta = tokio::fs::metadata(p).await.map_err(|e| format!("{}: {e}", p.display()))?;
    if meta.len() > LOCK_MAX_BYTES {
        return Err(format!("잠그기엔 너무 큰 파일입니다 (50MB 초과): {}", p.display()));
    }
    let bytes = tokio::fs::read(p).await.map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(format!("{:x}", Sha256::digest(&bytes)))
}

async fn hash_all(files: &[PathBuf]) -> Result<BTreeMap<String, String>, String> {
    if files.len() > MAX_LOCKS {
        return Err(format!("잠금 파일이 너무 많습니다 ({MAX_LOCKS}개까지)"));
    }
    hash_files(files).await
}

/// The hashes of files already locked (item 4-43: with the draft turn's files a goal can hold
/// more than `MAX_LOCKS`).
async fn hash_files(files: &[PathBuf]) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for f in files {
        map.insert(f.to_string_lossy().into_owned(), hash_file(f).await?);
    }
    Ok(map)
}

/// Locked files whose content is no longer what was locked (a missing file counts).
async fn changed_locks(locks: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    for (path, hash) in locks {
        if hash_file(Path::new(path)).await.ok().as_deref() != Some(hash.as_str()) {
            out.push(path.clone());
        }
    }
    out
}

fn quote_arg(p: &str) -> String {
    if cfg!(windows) { format!("\"{p}\"") } else { format!("'{}'", p.replace('\'', "'\\''")) }
}

/// Put `value`, quoted, where `{key}` stands in a command line. A slot the command already
/// quotes (`"{out}"`, `'{out}'`) takes the value without a second pair of quotes: `""` would
/// otherwise reach the program (an empty value became a lone `"` on Windows).
pub(crate) fn fill_slot(cmdline: &str, key: &str, value: &str) -> String {
    let q = quote_arg(value);
    let slot = format!("{{{key}}}");
    cmdline.replace(&format!("\"{slot}\""), &q).replace(&format!("'{slot}'"), &q).replace(&slot, &q)
}

/// Run a command line through the shell in `dir`. The stop button, `/goal 멈춤` and the
/// emergency stop end it (with its child processes).
async fn run_command(s: &Session, cmdline: &str, dir: &Path, minutes: u64) -> Result<String, String> {
    // Agents often write `cd {dir} && ...`; the command already runs in the folder.
    let cmdline = &fill_slot(cmdline, "dir", &dir.to_string_lossy());
    let cancel = s.goal_cancel.subscribe();
    if *cancel.borrow() {
        return Err("중지했습니다".into());
    }
    #[cfg(windows)]
    let mut cmd = {
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/d", "/s", "/c"]).raw_arg(format!("\"{cmdline}\""));
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(cmdline);
        c
    };
    cmd.current_dir(dir).env("PYTHONIOENCODING", "utf-8").env("PYTHONUTF8", "1");
    crate::film::run(cmd, Duration::from_secs(minutes * 60), cancel, |_| {}).await.map_err(|e| format!("{e:#}"))
}

/// Like `run_command`, but a failed command still returns what it printed.
async fn run_capture(s: &Session, cmdline: &str, dir: &Path, minutes: u64) -> Result<crate::film::Captured, String> {
    let cmdline = &fill_slot(cmdline, "dir", &dir.to_string_lossy());
    let cancel = s.goal_cancel.subscribe();
    if *cancel.borrow() {
        return Err("중지했습니다".into());
    }
    #[cfg(windows)]
    let mut cmd = {
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/d", "/s", "/c"]).raw_arg(format!("\"{cmdline}\""));
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(cmdline);
        c
    };
    cmd.current_dir(dir).env("PYTHONIOENCODING", "utf-8").env("PYTHONUTF8", "1");
    crate::film::run_capture(cmd, Duration::from_secs(minutes * 60), cancel, |_| {}).await.map_err(|e| format!("{e:#}"))
}

async fn push_run(s: &Session, g: &Goal, runs: &mut Vec<f64>) -> Result<(), String> {
    runs.push(measure(s, g).await?);
    Ok(())
}

async fn measure(s: &Session, g: &Goal) -> Result<f64, String> {
    measure_timed(s, g).await.map(|r| r.0)
}

async fn measure_timed(s: &Session, g: &Goal) -> Result<(f64, f64), String> {
    let t0 = std::time::Instant::now();
    let started = std::time::SystemTime::now();
    let aside = cand::set_aside(Path::new(&g.dir));
    let cap = run_capture(s, &g.eval, Path::new(&g.dir), g.eval_minutes).await;
    drop(aside);
    let cap = cap?;
    let secs = t0.elapsed().as_secs_f64();
    // Thread 2026-12-17: a solver's cause is in its log files, not in the exit code. The agent
    // gets the error-keyword lines and the last lines, never the whole log.
    let sources = || {
        let (dir, pats) = (PathBuf::from(&g.dir), sim_logs(g));
        let mut v = sim::read_logs(&dir, &pats, started);
        v.push(("stderr".to_owned(), cap.err.clone()));
        v.push(("stdout".to_owned(), cap.out.clone()));
        v
    };
    if let Some(why) = &cap.failed {
        if why == "중지했습니다" {
            return Err(why.clone());
        }
        return Err(format!("{why}{}{}", sim::LOG_MARK, sim::digest(&sources())));
    }
    let v = parse_metric(&cap.out, &[g.metric.as_str()]).ok_or_else(|| {
        let last = cap.out.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("(출력 없음)");
        format!("평가 출력에서 지표 '{}' 값을 찾지 못했습니다. 마지막 줄: {}{}{}", g.metric, cut_chars(last, 200), sim::LOG_MARK, sim::digest(&sources()))
    })?;
    let warn = if sim_logs(g).is_empty() { String::new() } else { sim::warn_digest(&sources()) };
    if let Ok(mut l) = s.goal_eval.lock() {
        *l = sim::EvalLast { out: cap.out, secs, warn };
    }
    Ok((v, secs))
}

fn sim_logs(g: &Goal) -> Vec<String> {
    g.sim["logs"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(str::to_owned).collect()
}

// ---------------------------------------------------------------------------------------------
// State in the session options

pub(crate) fn load(s: &Session) -> Option<Goal> {
    s.options.lock().unwrap().get("goal").and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// Change the goal under the options lock, store it and tell the pages. None without a goal.
async fn modify(state: &AppState, s: &Session, f: impl FnOnce(&mut Goal)) -> Option<Goal> {
    let (goal, merged) = {
        let mut o = s.options.lock().unwrap();
        let mut g: Goal = o.get("goal").and_then(|v| serde_json::from_value(v.clone()).ok())?;
        f(&mut g);
        o["goal"] = serde_json::to_value(&g).ok()?;
        (g, o.clone())
    };
    publish(state, s, merged).await;
    Some(goal)
}

async fn save_new(state: &AppState, s: &Session, g: &Goal) {
    let merged = {
        let mut o = s.options.lock().unwrap();
        o["goal"] = serde_json::to_value(g).unwrap_or(Value::Null);
        o.clone()
    };
    publish(state, s, merged).await;
}

async fn publish(state: &AppState, s: &Session, merged: Value) {
    if let Err(e) = state.store.set_options(&s.id, &merged.to_string()).await {
        tracing::warn!("goal: saving options: {e:#}");
    }
    state.broadcast_to(s, json!({ "type": "options", "session": &*s.id, "options": merged }));
}

async fn card(state: &AppState, s: &Session, what: &str, mut body: Value) {
    body["what"] = json!(what);
    if let Err(e) = state.store_event(s, "goal", None, body).await {
        tracing::warn!("goal card: {e:#}");
    }
}

async fn info(state: &AppState, s: &Session, text: &str) {
    card(state, s, "info", json!({ "text": text })).await;
}

/// Drop round messages still waiting in the queue (the loop no longer runs).
async fn drop_queued_rounds(state: &AppState, s: &Session, why: &str) {
    let dropped: Vec<String> = {
        let mut q = s.queue.lock().await;
        let ids: Vec<String> = q.iter().filter(|i| is_goal_id(&i.client_id)).map(|i| i.client_id.clone()).collect();
        q.retain(|i| !is_goal_id(&i.client_id));
        ids
    };
    for cid in dropped {
        let _ = state.store_event(s, "send_failed", None, json!({ "clientId": cid, "error": why })).await;
    }
    state.broadcast_status(s).await;
}

async fn pause(state: &Arc<AppState>, s: &Arc<Session>, reason: &str, pending_eval: bool) {
    let was_running = load(s).is_some_and(|g| g.status == "running");
    let Some(g) = modify(state, s, |g| {
        g.status = "paused".into();
        g.reason = reason.to_owned();
        g.pending_eval |= pending_eval;
        mark_paused(g);
    })
    .await
    else {
        return;
    };
    drop_queued_rounds(state, s, "목표 순환을 멈춰 취소함").await;
    card(state, s, "pause", json!({ "reason": reason, "round": g.round, "best": g.best })).await;
    if was_running {
        notify(state, s, NotifyKind::Goal);
    }
}

/// A step failed. When the user already paused or ended the goal, keep their state.
async fn fail(state: &Arc<AppState>, s: &Arc<Session>, reason: &str, pending_eval: bool) {
    if load(s).is_some_and(|g| g.status == "running") {
        pause(state, s, reason, pending_eval).await;
    } else {
        modify(state, s, |g| g.pending_eval |= pending_eval).await;
    }
}

async fn finish(state: &Arc<AppState>, s: &Arc<Session>, status: &str, reason: &str) {
    let Some(g) = modify(state, s, |g| {
        g.status = status.to_owned();
        g.reason = reason.to_owned();
        g.pending_eval = false;
    })
    .await
    else {
        return;
    };
    drop_queued_rounds(state, s, "목표 순환이 끝나 취소함").await;
    // Item 51: no candidate stays in the goal folder, and the candidate folders go.
    cand::at_finish(state, s).await;
    let g = load(s).unwrap_or(g);
    let memory = goal_memory(state, s, &g, reason).await;
    card(
        state,
        s,
        "done",
        json!({
            "reason": reason, "round": g.round, "best": g.best, "bestRound": g.best_round, "baseline": g.baseline, "metric": g.metric,
            "unmeasured": g.round > g.evaluated_round && g.best.is_some(),
            "meas": if inst_approved(&g) { json!({ "used": g.meas_used, "budget": g.meas_budget, "final": g.meas["final"], "structureBad": g.meas["structureBad"] == true, "calibrations": g.meas["calibrations"], "unconfirmed": g.meas["confirmLeft"].as_u64().unwrap_or(0) > 0 }) } else { Value::Null },
            "journal": g.journal, "journalFile": if g.journal.is_empty() { Value::Null } else { json!(journal_file(&g)) }, "memory": memory,
            "stall": stall::summary(&g),
        }),
    )
    .await;
    notify(state, s, NotifyKind::Goal);
}

/// The end of a goal in its journal file, and one short project memory that points to the file.
/// Returns the memory text when one was saved.
async fn goal_memory(state: &AppState, s: &Session, g: &Goal, reason: &str) -> Option<String> {
    if g.journal.is_empty() {
        return None;
    }
    let mut end = format!("{reason} · 최고 {} ({}회차) · 기준 {} · {}회차까지", opt_num(g.best), g.best_round, opt_num(g.baseline), g.round);
    if let Some(st) = stall::summary(g) {
        end.push_str(&format!(" · 마지막 개선 뒤 정체 {}회차 · 방향 제안 {}번", st["stalled"], st["proposals"]));
        if g.redefines > 0 {
            end.push_str(&format!(" · 문제 재검토 {}번", g.redefines));
        }
    }
    write_journal(g, &end).await;
    if !state.memory_on.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let text = gj::memory_text(&g.objective, g.round, &g.journal, &journal_file(g))?;
    super::check_memory_text(&text).ok()?;
    let key = super::normalize_path(&s.cwd, "");
    match state.store.add_memory("project", &key, &text, "goal", Some(&s.id)).await {
        Ok((_, false)) => {
            state.broadcast_all(json!({ "type": "memories_changed" }));
            Some(text)
        }
        Ok((_, true)) => Some(text),
        Err(e) => {
            tracing::warn!("goal memory: {e:#}");
            None
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Entry points

/// A `/goal` command from a page. Pause, end and status act at once; the rest run in the
/// session's dispatcher (so they never overlap a turn).
pub(crate) async fn command(state: &Arc<AppState>, s: &Arc<Session>, text: &str) -> Result<(), String> {
    let cmd = parse_command(text)?;
    let goal = load(s);
    match cmd {
        Cmd::Status => {
            let text = match &goal {
                None => "목표가 없습니다. 예:\n/goal 정확도를 0.9 이상으로\n평가: python eval.py\n지표: score 최대\n예산: 5회 2시간".to_owned(),
                Some(g) => status_text(g),
            };
            info(state, s, &text).await;
        }
        Cmd::Pause => {
            if !goal.as_ref().is_some_and(|g| g.status == "running") {
                return Err("진행 중인 목표 순환이 없습니다".into());
            }
            s.goal_cancel.send_replace(true);
            // A round may finish after this: resuming measures it before the next one.
            let measured = goal.as_ref().is_some_and(|g| g.best.is_some());
            pause(state, s, "사용자가 멈춤", measured).await;
        }
        Cmd::End => {
            if !goal.as_ref().is_some_and(Goal::active) {
                return Err("끝낼 목표가 없습니다".into());
            }
            s.goal_cancel.send_replace(true);
            finish(state, s, "stopped", "사용자가 끝냄").await;
        }
        Cmd::Start(_) if s.delegating.load(Ordering::SeqCst) => {
            return Err("맡긴 일이 끝난 뒤 목표 순환을 시작하세요".into());
        }
        Cmd::Start(_) if super::paperrun::owns(state, s).await => {
            return Err(super::paperrun::RUNNING.into());
        }
        Cmd::Start(_) if goal.as_ref().is_some_and(Goal::active) => {
            return Err("이미 목표가 있습니다. 먼저 '/goal 끝'으로 끝내세요.".into());
        }
        _ => {
            s.queue.lock().await.push_back(Queued { client_id: format!("{JOB_PREFIX}{}", random_token()), text: text.to_owned(), control: true });
            s.queue_notify.notify_one();
            state.broadcast_status(s).await;
        }
    }
    Ok(())
}

fn status_text(g: &Goal) -> String {
    let state = match g.status.as_str() {
        "running" if g.drafting() => "평가 초안 만드는 중",
        "running" if g.phase == "instrument" => "기구 연결 초안 만드는 중",
        "running" => "진행 중",
        "paused" => "멈춤",
        "waiting" if g.drafting() => "평가 초안 확인 대기",
        "waiting" => "사람 결정 대기",
        "done" => "끝남",
        _ => "중단됨",
    };
    let mut t = format!(
        "🎯 목표: {}\n상태: {state}{}\n회차: {}/{} · 최고 {} ({}회차) · 기준 {}\n평가: {} (폴더 {}) · 지표 {} {}",
        g.objective,
        if g.reason.is_empty() { String::new() } else { format!(" ({})", g.reason) },
        g.round,
        g.max_rounds,
        opt_num(g.best),
        g.best_round,
        opt_num(g.baseline),
        g.eval,
        g.dir,
        g.metric,
        g.direction(),
    );
    if !g.locks.is_empty() {
        t.push_str(&format!("\n잠금: {}", g.lock_names().join(", ")));
    }
    if let Some(i) = &g.instrument {
        t.push_str(&format!(
            "\n기구: {} ({}) · 실측 {}/{}회{}",
            i["proposal"]["model"].as_str().or(i["request"].as_str()).unwrap_or(""),
            match i["state"].as_str().unwrap_or("") {
                "approved" if i["tripped"] == true => "트립됨, 해제 필요",
                "approved" => "승인됨",
                "changed" => "기구 파일이 바뀜, 다시 확인 필요",
                "probed" => "읽기 확인 끝, 승인 대기",
                "asked" => "확인 대기",
                _ => "초안 만드는 중",
            },
            g.meas_used,
            g.meas_budget,
            if g.meas["structureBad"] == true { " · 모형 구조 부적합" } else { "" }
        ));
    }
    if !g.best_runs.is_empty() {
        let (sigma, df) = g.sigma_df(&[]);
        if g.identical() {
            t.push_str("\n잡음: 결과가 매번 같음");
        } else {
            t.push_str(&format!("\n잡음: {} (자유도 {df})", g.with_unit(sigma)));
        }
    }
    t
}

/// A goal job from the control queue. Runs while the session counts as busy.
pub(crate) async fn job(state: &Arc<AppState>, s: &Arc<Session>, text: &str) {
    s.goal_cancel.send_replace(false);
    let result = match parse_command(text) {
        Ok(Cmd::Start(spec)) => start(state, s, spec).await,
        Ok(Cmd::Resume) => resume(state, s).await,
        Ok(Cmd::AcceptEval(round)) => accept_eval(state, s, round).await,
        Ok(Cmd::RestoreEval(round)) => restore_eval(state, s, round).await,
        Ok(Cmd::ApproveExperiment(round)) => approve_experiment(state, s, round).await,
        Ok(Cmd::RejectExperiment(round)) => reject_experiment(state, s, round).await,
        Ok(Cmd::ApplyRedefine(round)) => stall::apply(state, s, round).await,
        Ok(Cmd::Retry(token)) => retry::fire(state, s, &token).await,
        Ok(Cmd::KeepGoal(round)) => stall::keep(state, s, round).await,
        Ok(Cmd::DraftCheck(round)) => draft_check(state, s, round).await,
        Ok(Cmd::DraftApprove(round, min)) => draft_approve(state, s, round, min).await,
        Ok(Cmd::DraftFix(round, note)) => draft_fix(state, s, round, &note).await,
        Ok(Cmd::Result(path)) => experiment_result(state, s, &path).await,
        Ok(Cmd::ResultValue(v)) => experiment_value(state, s, v).await,
        Ok(Cmd::Instrument(text)) => instrument_start(state, s, &text).await,
        Ok(Cmd::InstrumentCheck(n)) => instrument_check(state, s, n).await,
        Ok(Cmd::InstrumentApprove(n)) => instrument_approve(state, s, n).await,
        Ok(Cmd::InstrumentFix(n, note)) => instrument_fix(state, s, n, &note).await,
        Ok(Cmd::MeasureGo(n)) => measure_go(state, s, n).await,
        Ok(Cmd::MeasureSkip(n)) => measure_skip(state, s, n).await,
        Ok(Cmd::TripClear) => trip_clear(state, s).await,
        Ok(Cmd::OutputChecked) => output_checked(state, s).await,
        Ok(Cmd::CalibApprove(n)) => calib_approve(state, s, n).await,
        Ok(Cmd::CalibRevert(n)) => calib_revert(state, s, n).await,
        Ok(_) => Ok(()),
        Err(e) => Err(e),
    };
    if let Err(e) = result {
        info(state, s, &format!("🎯 {e}")).await;
    }
}

async fn start(state: &Arc<AppState>, s: &Arc<Session>, spec: Spec) -> Result<(), String> {
    // Every way in (the /goal command, the start_goal tool, a queued job) ends here.
    if super::paperrun::owns(state, s).await {
        chat::take_by_agent(&s.id);
        return Err(super::paperrun::RUNNING.into());
    }
    if s.delegating.load(Ordering::SeqCst) {
        chat::take_by_agent(&s.id);
        return Err("맡긴 일이 끝난 뒤 목표 순환을 시작하세요".into());
    }
    if load(s).is_some_and(|g| g.active()) {
        return Err("이미 목표가 있습니다. 먼저 '/goal 끝'으로 끝내세요.".into());
    }
    if state.history.is_none() {
        return Err("파일 기록(git)을 쓸 수 없어 목표 순환을 시작하지 못했습니다. 되돌리기에 파일 기록이 필요합니다.".into());
    }
    // Item 57: a start the agent queued after the user agreed in conversation.
    let by_agent = chat::take_by_agent(&s.id);
    if spec.eval.is_empty() {
        return start_draft(state, s, spec, by_agent).await;
    }
    let dir = match &spec.dir {
        Some(d) => resolve(&s.cwd, d),
        None => command_files(&spec.eval, &s.cwd).first().and_then(|f| f.parent().map(Path::to_path_buf)).ok_or_else(|| {
            format!("평가 명령의 파일을 세션 폴더({})에서 찾지 못했습니다. '폴더:' 줄로 평가하고 되돌릴 폴더를 적으세요.", s.cwd.display())
        })?,
    };
    if !dir.is_dir() {
        return Err(format!("폴더가 없습니다: {}", dir.display()));
    }
    let dir = canonical(&dir).unwrap_or(dir);
    let mut lock_files = command_files(&spec.eval, &dir);
    for l in &spec.locks {
        let p = resolve(&dir, l);
        if !p.is_file() {
            return Err(format!("잠금 파일이 없습니다: {}", p.display()));
        }
        if let Some(c) = canonical(&p) {
            if !lock_files.contains(&c) {
                lock_files.push(c);
            }
        }
    }
    let locks = hash_all(&lock_files).await?;
    let g = Goal {
        id: format!("{:x}", now_ms_u64()),
        objective: spec.objective,
        eval: spec.eval,
        dir: dir.to_string_lossy().into_owned(),
        metric: spec.metric.unwrap_or_else(|| "score".into()),
        maximize: spec.maximize.unwrap_or(true),
        target: spec.target,
        max_rounds: spec.rounds.unwrap_or(DEFAULT_ROUNDS).min(MAX_ROUNDS),
        max_minutes: spec.minutes.unwrap_or(DEFAULT_MINUTES).min(MAX_MINUTES),
        eval_minutes: spec.eval_minutes.unwrap_or(DEFAULT_EVAL_MINUTES).min(MAX_EVAL_MINUTES),
        locks,
        min_diff: spec.min_diff.unwrap_or(0.0),
        unit: spec.unit.unwrap_or_default(),
        status: "running".into(),
        reason: "기준값 재는 중".into(),
        started: now_ms_u64(),
        meas_budget: spec.meas_budget.unwrap_or(0),
        instrument: spec.instrument.map(|t| json!({ "state": "pending", "request": t })),
        journal_prior: dir.join(gj::FILE).is_file(),
        sim: spec.sim,
        ..Goal::default()
    };
    save_new(state, s, &g).await;
    // A new session is named after the goal, not after its first round message.
    if !s.has_title.swap(true, std::sync::atomic::Ordering::Relaxed) && state.store.set_title(&s.id, &super::title_from(&format!("🎯 {}", g.objective))).await.is_ok() {
        state.broadcast_sessions().await;
    }
    card(
        state,
        s,
        "start",
        json!({
            "objective": g.objective, "eval": g.eval, "dir": g.dir, "metric": g.metric, "maximize": g.maximize,
            "target": g.target, "maxRounds": g.max_rounds, "maxMinutes": g.max_minutes, "evalMinutes": g.eval_minutes,
            "locks": g.lock_names(), "byAgent": by_agent,
        }),
    )
    .await;
    if baseline(state, s, "기준값").await {
        next_after_baseline(state, s).await;
    }
    Ok(())
}

/// A goal without an evaluation: the agent drafts one, labdesk checks it, the user approves.
async fn start_draft(state: &Arc<AppState>, s: &Arc<Session>, spec: Spec, by_agent: bool) -> Result<(), String> {
    let dir = match &spec.dir {
        Some(d) => resolve(&s.cwd, d),
        None => s.cwd.clone(),
    };
    if !dir.is_dir() {
        return Err(format!("폴더가 없습니다: {}", dir.display()));
    }
    let dir = canonical(&dir).unwrap_or(dir);
    if !super::guard_allows(state, s, &dir.to_string_lossy()) {
        return Err(format!("평가 폴더는 세션 폴더나 허용 폴더 안이어야 합니다: {}", dir.display()));
    }
    let g = Goal {
        id: format!("{:x}", now_ms_u64()),
        objective: spec.objective,
        dir: dir.to_string_lossy().into_owned(),
        metric: spec.metric.unwrap_or_else(|| "score".into()),
        maximize: spec.maximize.unwrap_or(true),
        target: spec.target,
        max_rounds: spec.rounds.unwrap_or(DEFAULT_ROUNDS).min(MAX_ROUNDS),
        max_minutes: spec.minutes.unwrap_or(DEFAULT_MINUTES).min(MAX_MINUTES),
        eval_minutes: spec.eval_minutes.unwrap_or(DEFAULT_EVAL_MINUTES).min(MAX_EVAL_MINUTES),
        min_diff: spec.min_diff.unwrap_or(0.0),
        unit: spec.unit.unwrap_or_default(),
        status: "running".into(),
        reason: "평가 초안 만드는 중".into(),
        started: now_ms_u64(),
        phase: "draft".into(),
        meas_budget: spec.meas_budget.unwrap_or(0),
        instrument: spec.instrument.map(|t| json!({ "state": "pending", "request": t })),
        journal_prior: dir.join(gj::FILE).is_file(),
        sim: spec.sim,
        ..Goal::default()
    };
    save_new(state, s, &g).await;
    if !s.has_title.swap(true, std::sync::atomic::Ordering::Relaxed) && state.store.set_title(&s.id, &super::title_from(&format!("🎯 {}", g.objective))).await.is_ok() {
        state.broadcast_sessions().await;
    }
    card(
        state,
        s,
        "start",
        json!({
            "objective": g.objective, "eval": "", "draft": true, "dir": g.dir, "metric": g.metric, "maximize": g.maximize,
            "target": g.target, "maxRounds": g.max_rounds, "maxMinutes": g.max_minutes, "evalMinutes": g.eval_minutes, "locks": [], "byAgent": by_agent,
        }),
    )
    .await;
    send_draft(state, s, None).await;
    Ok(())
}

/// Ask the agent for an evaluation draft (again, with the user's note).
async fn send_draft(state: &Arc<AppState>, s: &Arc<Session>, note: Option<&str>) {
    let Some(g) = modify(state, s, |g| {
        g.draft_attempt += 1;
        g.draft = None;
        g.phase = "draft".into();
        if g.draft_sent == 0 {
            g.draft_sent = now_ms_u64();
        }
    })
    .await
    else {
        return;
    };
    let id = format!("{GOAL_PREFIX}{}-d{}", g.id, g.draft_attempt);
    let text = draft_message(&g, note);
    modify(state, s, |g| {
        g.sent_id = id.clone();
        g.reason = "평가 초안 만드는 중".into();
    })
    .await;
    match enqueue_message(state, s, &id, &text).await {
        Ok(r) if !r.duplicate => {}
        Ok(_) => fail(state, s, "평가 초안 요청이 이미 보낸 것으로 처리되어 보내지 못했습니다", false).await,
        Err(e) => fail(state, s, &format!("평가 초안 요청을 보내지 못했습니다: {e:#}"), false).await,
    }
}

pub(crate) fn draft_message(g: &Goal, note: Option<&str>) -> String {
    let mut t = format!("🎯 목표 순환: 평가 만들기 ({}번째 초안)\n목표: {}\n폴더: {}\n", g.draft_attempt, g.objective, g.dir);
    if let Some(n) = note.filter(|n| !n.trim().is_empty()) {
        t.push_str(&format!("\n사용자 의견: {}\n", n.trim()));
    }
    t.push_str(&format!(
        "\n할 일 (아직 개선 작업은 하지 않는다):\n\
         1. 이 목표를 숫자 하나로 재는 평가 스크립트를 폴더 안에 만든다. 출력의 마지막 줄은 `{}=값` 형식이다 (블록의 metric도 같은 이름을 쓴다). 같은 파일로 여러 번 돌리면 같은 조건에서 재야 한다.\n\
         2. 이미 아는 좋은 예와 나쁜 예를 3~6개 고른다. 프로젝트 데이터, 지난 결과, 논문에서 고른다. 없으면 시뮬레이션으로 만들고 출처에 그렇다고 적는다.\n\
         3. 예마다 같은 기준으로 점수를 내는 확인 명령을 만든다. 출력은 한 줄에 하나씩 name과 value 키를 가진 JSON이다.\n\
         4. 사용자는 코드를 보지 않고 결과로 판단한다. 무엇을 재는지 쉬운 말 3~4줄, 단위, 물리적 의미, 의미 있는 최소 차이를 정한다.\n\
         4-1. labdesk가 승인 전에 확인한다: 점수는 목표에 적힌 더 좋은 결과를 직접 재야 한다 (끝낸 비교 수, 판정 건수 같은 진행률이 아니다). 결과는 나아지지 않는데 점수만 오르는 쉬운 길이 없어야 한다. 지금 상태에서 개선 하나로도 점수가 움직여야 한다 (모든 조건을 갖춰야만 0을 벗어나는 점수는 안 된다). 허점은 결과 쪽에서 막고 (실측값을 읽지 못하게, 고정 상수 검사), 고칠 대상(모형의 식이나 구조)을 지금 모양 하나로 묶지 않는다. 실측값을 모형에 표로 박는 길은 기본 검사 하나면 된다 (실측값 그대로나 상승분, 비율의 표가 모형 파일에 있으면 실패). 다른 표기로 바꾼 표는 회차마다 원인 검토가 diff에서 잡으므로, 모든 표기를 막는 숫자 검사를 늘리지 않는다.\n\
         4-2. 이 턴에 새로 만든 파일은 모두 평가 쪽 파일로 잠긴다. 순환은 잠긴 파일을 고치지 못한다. 그래서 순환에서 고칠 모형이나 변수 파일은 이 턴에 새로 만들지 않는다 (평가가 돌 때 쓰는 출력 파일은 잠그지 않는다).\n\
         5. 결과를 눈으로 비교할 수 있게 결과물 만들기 명령을 만든다 (labdesk의 검토 모델이 예의 결과물 쌍을 보고 더 나은 쪽을 고른다). 이 명령은 {{out}} 자리의 폴더에 그림(png), 영상(mp4), 글(md), 표(csv) 중 알맞은 것을 만든다. {{example}} 자리에 예 이름이 오면 그 예의 결과물을, 비어 있으면 지금 파일 상태의 결과물을 만든다. 점수, 오차 같은 평가 값은 결과물(그림의 글자, 제목, 표)에 쓰지 않는다. 점수에 끌리지 않고 결과만 보고 고르게 하기 위해서다. labdesk가 결과물에서 점수를 찾으면 확인이 실패한다.\n\
         답 끝에 코드 블록 하나를 둔다. 블록 언어 이름은 eval-proposal, 내용은 JSON 객체 하나다. \
         키는 explain(쉬운 설명 문장 배열), metric(지표 이름), unit(단위), direction(\"max\" 또는 \"min\"), eval(평가 명령), \
         examples_cmd(예 확인 명령), show_cmd(결과물 만들기 명령), examples(name, kind(\"good\" 또는 \"bad\"), source를 가진 객체 배열), min_diff(숫자), \
         meaning(물리적 의미 한 줄), dir(선택: 평가를 돌릴 폴더의 절대 경로)이다. \
         labdesk가 두 명령을 직접 돌려 예의 점수와 잡음을 잰 뒤 사용자에게 보여 준다.",
        g.metric
    ));
    t.push_str(&sim::draft_rules(&g.sim));
    t
}

/// The answer to a draft request: check the block, then wait for the user.
async fn after_draft(state: &Arc<AppState>, s: &Arc<Session>, client_id: &str, clean: bool) {
    if !clean {
        pause(state, s, "평가 초안 턴이 실패했거나 중간에 멈췄습니다. '계속'을 누르면 다시 요청합니다.", false).await;
        return;
    }
    let answer = final_answer(state, s, client_id).await;
    let proposal = match eval_proposal(&answer) {
        Some(Ok(p)) => p,
        Some(Err(e)) => {
            pause(state, s, &format!("평가 초안의 형식이 틀렸습니다: {e}. '계속'을 누르면 다시 요청합니다."), false).await;
            return;
        }
        None => {
            pause(state, s, "답에 평가 초안 블록(eval-proposal)이 없습니다. '계속'을 누르면 다시 요청합니다.", false).await;
            return;
        }
    };
    let Some(g) = load(s) else { return };
    // The agent may name the folder, but only inside the session folder or an allowed folder:
    // a revert changes files there.
    let dir = match proposal["dir"].as_str() {
        Some(d) => {
            let p = resolve(Path::new(&g.dir), d);
            match canonical(&p).filter(|c| c.is_dir()) {
                Some(c) if super::guard_allows(state, s, &c.to_string_lossy()) => c,
                Some(c) => {
                    pause(state, s, &format!("초안의 폴더가 세션 폴더나 허용 폴더 밖입니다: {}", c.display()), false).await;
                    return;
                }
                None => {
                    pause(state, s, &format!("초안의 폴더가 없습니다: {}", p.display()), false).await;
                    return;
                }
            }
        }
        None => PathBuf::from(&g.dir),
    };
    let mut missing = missing_command_files(proposal["eval"].as_str().unwrap_or(""), &dir);
    missing.extend(missing_command_files(proposal["examplesCmd"].as_str().unwrap_or(""), &dir));
    missing.extend(missing_command_files(proposal["showCmd"].as_str().unwrap_or(""), &dir));
    if !missing.is_empty() {
        pause(state, s, &format!("초안 명령의 파일이 없습니다: {}. '계속'을 누르면 다시 요청합니다.", missing.join(", ")), false).await;
        return;
    }
    let attempt = g.draft_attempt;
    modify(state, s, |g| {
        g.draft = Some(json!({ "attempt": attempt, "proposal": proposal, "dir": dir.to_string_lossy(), "state": "asked" }));
        g.status = "waiting".into();
        g.reason = "평가 초안 확인 대기".into();
        mark_paused(g);
    })
    .await;
    // labdesk runs the agent's commands outside a turn only where the project lets commands
    // run without asking; otherwise the user starts them from the card.
    let allow = state.project_settings_for(&s.cwd).get("approval").and_then(|a| a.as_str()) == Some("allow");
    if allow {
        match run_draft_check(state, s).await {
            // Item 4-41: labdesk approves by itself; a push only when a person is needed.
            Ok(()) => judge_and_approve(state, s).await,
            Err(e) => {
                info(state, s, &format!("🎯 {e}")).await;
                notify(state, s, NotifyKind::Goal);
            }
        }
        if load(s).and_then(|g| g.draft).is_some_and(|d| d["state"] == "failed") {
            notify(state, s, NotifyKind::Goal);
        }
    } else {
        card(state, s, "draft", json!({ "attempt": attempt, "proposal": proposal, "dir": dir.to_string_lossy(), "needRun": true })).await;
        notify(state, s, NotifyKind::Goal);
    }
}

/// Run the draft's example check and calibration, record the result and show it.
async fn run_draft_check(state: &Arc<AppState>, s: &Arc<Session>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    let d = g.draft.clone().ok_or("확인할 평가 초안이 없습니다")?;
    let p = d["proposal"].clone();
    let attempt = d["attempt"].as_u64().unwrap_or(0);
    let dir = d["dir"].as_str().unwrap_or(&g.dir).to_owned();
    let eval = p["eval"].as_str().unwrap_or("").to_owned();
    let examples_cmd = p["examplesCmd"].as_str().unwrap_or("").to_owned();
    let mut files = command_files(&eval, Path::new(&dir));
    let show_cmd = p["showCmd"].as_str().unwrap_or("").to_owned();
    for f in command_files(&examples_cmd, Path::new(&dir)).into_iter().chain(command_files(&show_cmd, Path::new(&dir))) {
        if !files.contains(&f) {
            files.push(f);
        }
    }
    let mut locks = hash_all(&files).await?;
    // Item 4-43: the files the draft turn created are locked too, except what the commands below
    // write (outputs): those are told apart by their change time after the check.
    let check_start = std::time::SystemTime::now();
    let created = {
        let (dir, since, have) = (dir.clone(), g.draft_sent, files.clone());
        tokio::task::spawn_blocking(move || draft_created(&dir, since, &have)).await.unwrap_or_default()
    };
    let mut probe = Goal { eval: eval.clone(), dir: dir.clone(), eval_minutes: g.eval_minutes, ..Goal::default() };
    let draft_metric = p["metric"].as_str().unwrap_or("score").to_owned();
    let result: Result<Value, String> = async {
        let aside = cand::set_aside(Path::new(&dir));
        let out = run_command(s, &examples_cmd, Path::new(&dir), g.eval_minutes).await.map_err(|e| format!("예 확인 명령이 실패했습니다: {e}"));
        drop(aside);
        let out = out?;
        let scores = parse_example_scores(&out);
        let maximize = p["direction"] != "min";
        let mut rows = Vec::new();
        for e in p["examples"].as_array().cloned().unwrap_or_default() {
            let name = e["name"].as_str().unwrap_or("").to_owned();
            rows.push(json!({ "name": name, "kind": e["kind"], "source": e["source"], "value": scores.get(&name) }));
        }
        let vals = |k: &str| rows.iter().filter(|r| r["kind"] == k).filter_map(|r| r["value"].as_f64()).collect::<Vec<_>>();
        let (good, bad) = (vals("good"), vals("bad"));
        let all_scored = rows.iter().all(|r| r["value"].is_number());
        let order_ok = all_scored
            && !good.is_empty()
            && !bad.is_empty()
            && if maximize {
                good.iter().cloned().fold(f64::INFINITY, f64::min) > bad.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
            } else {
                good.iter().cloned().fold(f64::NEG_INFINITY, f64::max) < bad.iter().cloned().fold(f64::INFINITY, f64::min)
            };
        // The printed name may be the draft's metric or the goal's default name: use the one found.
        let t0 = std::time::Instant::now();
        let aside = cand::set_aside(Path::new(&dir));
        let out = run_command(s, &eval, Path::new(&dir), g.eval_minutes).await.map_err(|e| format!("평가 명령이 실패했습니다: {e}"));
        drop(aside);
        let out = out?;
        let mut secs = t0.elapsed().as_secs_f64();
        let key = [draft_metric.as_str(), g.metric.as_str()]
            .into_iter()
            .find(|k| parse_metric(&out, &[k]).is_some() && out.to_lowercase().contains(&k.to_lowercase()))
            .ok_or_else(|| {
                let last = out.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("(출력 없음)");
                format!("평가 출력에서 '{draft_metric}=값' 줄을 찾지 못했습니다. 마지막 줄: {}", cut_chars(last, 200))
            })?
            .to_owned();
        probe.metric = key.clone();
        let mut runs = vec![parse_metric(&out, &[key.as_str()]).unwrap_or(f64::NAN)];
        while runs.len() < goalstats::CALIBRATE_FIRST || (!goalstats::all_same(&runs) && runs.len() < goalstats::CALIBRATE_NOISY) {
            let (v, t) = measure_timed(s, &probe).await.map_err(|e| format!("평가 명령이 실패했습니다: {e}"))?;
            runs.push(v);
            secs = t;
        }
        let sd = (goalstats::sum_sq(&runs) / (runs.len() - 1) as f64).sqrt();
        // Results of every example, for the pairs the user answers before approving.
        for (i, r) in rows.iter().enumerate() {
            if let Some(v) = r["value"].as_f64() {
                let key = format!("d{attempt}e{i}");
                let name = r["name"].as_str().unwrap_or("");
                render(state, s, &g.id, &show_cmd, &dir, g.eval_minutes, &key, Some(name), v).await?;
                let out = goalab::art_dir(state, &s.id, &g.id, &key);
                let text = tokio::task::spawn_blocking(move || goalab::text_results(&out)).await.unwrap_or_default();
                if goalab::results_show_score(&text, v) {
                    return Err(format!("결과물에 평가 점수가 보입니다 (예 {name}의 점수 {}). 사람이 점수에 끌리지 않게 결과물 만들기 명령에서 점수와 오차 값을 빼야 합니다", fmt_num(v)));
                }
            }
        }
        let extra = draft_locks(created, check_start).await;
        let draft_names: Vec<String> = extra.keys().cloned().collect();
        locks.extend(extra);
        Ok(json!({
            "examples": rows, "allScored": all_scored, "orderOk": order_ok, "metricKey": key,
            "runs": runs, "mean": goalstats::mean(&runs), "sigma": sd, "same": goalstats::all_same(&runs), "evalSecs": secs,
            "locks": locks, "draftLocks": draft_names,
        }))
    }
    .await;
    let (state_word, check) = match &result {
        Ok(c) => ("checked", c.clone()),
        Err(e) => ("failed", json!({ "error": e })),
    };
    modify(state, s, |g| {
        if let Some(d) = g.draft.as_mut() {
            d["state"] = json!(state_word);
            d["check"] = check.clone();
        }
    })
    .await;
    let mut shown = check.clone();
    if let Some(o) = shown.as_object_mut() {
        o.remove("locks");
        o.remove("draftLocks");
    }
    card(state, s, "draft", json!({ "attempt": attempt, "proposal": p, "dir": dir, "check": shown, "lockNames": locks.keys().map(|k| shown_path(k, &dir)).collect::<Vec<_>>(), "auto": true })).await;
    Ok(())
}

// --- Result check (item 4-41: Opus judges the pairs) ----------------------------------------

/// Run the show command for the current files (or one example) and keep its results under
/// `key` with `score`. Returns the kept file names.
#[allow(clippy::too_many_arguments)]
async fn render(state: &Arc<AppState>, s: &Arc<Session>, goal_id: &str, show_cmd: &str, dir: &str, minutes: u64, key: &str, example: Option<&str>, score: f64) -> Result<Vec<String>, String> {
    let out = goalab::art_dir(state, &s.id, goal_id, key);
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).map_err(|e| format!("결과물 폴더를 만들지 못했습니다: {e}"))?;
    let cmdline = fill_slot(&fill_slot(show_cmd, "out", &out.to_string_lossy()), "example", example.unwrap_or(""));
    run_command(s, &cmdline, Path::new(dir), minutes).await.map_err(|e| format!("결과물 명령이 실패했습니다: {e}"))?;
    let kept = {
        let out = out.clone();
        tokio::task::spawn_blocking(move || goalab::keep_results(&out)).await.unwrap_or_default()
    };
    if kept.is_empty() {
        return Err("결과물 명령이 그림, 영상, 글, 표 파일을 만들지 않았습니다".into());
    }
    let (k, files) = (key.to_owned(), kept.clone());
    modify(state, s, |g| {
        g.artifacts.insert(k.clone(), files);
        g.art_scores.insert(k, score);
    })
    .await;
    Ok(kept)
}

/// Scores from an old evaluation do not compare with the new one: later pairs use only
/// results measured under the evaluation in force. Answers stay for the consistency check.
fn forget_loop_results(g: &mut Goal) {
    g.art_scores.retain(|k, _| k.starts_with('d'));
    g.artifacts.retain(|k, _| k.starts_with('d'));
}

/// Item 4-43: the evaluation files for the draft gate: the locked files in full, then the other
/// text files in the folder whose name the locked files mention (modules they import, data they
/// read), all cut to the gate's limits by the prompt.
fn gate_files(dir: &str, locks: &BTreeMap<String, String>, eval_cmd: &str) -> Vec<(String, String)> {
    const CODE: &[&str] = &["py", "m", "jl", "r", "js", "mjs", "ts", "rs", "c", "cpp", "h", "json", "csv", "toml", "yaml", "yml", "txt"];
    // At most a bounded start of each file: a locked data file can be large.
    let head = |p: &Path| -> Result<String, std::io::Error> {
        use std::io::Read;
        let mut buf = Vec::new();
        std::fs::File::open(p)?.take(256 * 1024).read_to_end(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    };
    // The draft turn's files are locked too (item 4-43): the evaluation command's files first,
    // then locked code, then locked data, so a pile of data files cannot push the script out.
    let cmd: Vec<String> = command_files(eval_cmd, Path::new(dir)).iter().map(|c| c.to_string_lossy().into_owned()).collect();
    let mut locked: Vec<(u8, &String)> = locks.keys().map(|p| (if cmd.contains(p) { 0 } else if is_code_file(p) { 1 } else { 2 }, p)).collect();
    locked.sort_by_key(|(r, _)| *r);
    let mut out: Vec<(String, String)> = locked.into_iter().take(12).map(|(_, p)| (shown_path(p, dir), head(Path::new(p)).unwrap_or_else(|e| format!("(읽지 못함: {e})")))).collect();
    let locked_text: String = out.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n");
    let shown: Vec<String> = locks.keys().map(|p| shown_path(p, dir)).collect();
    // Modules first (an import line names them), then other code, then data files.
    let mut picks: Vec<(u8, String)> = Vec::new();
    for (name, len) in cand::walk(Path::new(dir)) {
        if len > 1 << 20 || shown.contains(&name) || name.starts_with("labdesk-") {
            continue;
        }
        let p = Path::new(&name);
        let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let Some(rank) = CODE.iter().position(|c| *c == ext) else { continue };
        if stem.len() < 3 || !locked_text.contains(&stem) {
            continue;
        }
        let imported = locked_text.lines().any(|l| {
            let l = l.trim_start();
            (l.starts_with("import ") || l.starts_with("from ") || l.contains("require(") || l.starts_with("use ") || l.starts_with("#include") || l.starts_with("source(")) && l.contains(&stem)
        });
        let code = rank < 11; // py .. h are code; json and later are data
        picks.push((if imported { 0 } else if code { 1 } else { 2 }, name));
    }
    picks.sort_by_key(|(r, _)| *r);
    for (_, name) in picks.into_iter().take(12usize.saturating_sub(out.len())) {
        if let Ok(t) = head(&Path::new(dir).join(&name)) {
            out.push((name, t));
        }
    }
    out
}

/// Item 4-43: ask the review model whether the checked draft's score measures the objective's
/// result, has no easy shortcut and can move. Err: the call failed or the answer was unreadable.
async fn gate_draft(state: &Arc<AppState>, s: &Arc<Session>, g: &Goal, d: &Value) -> Result<Value, String> {
    let p = &d["proposal"];
    let dir = d["dir"].as_str().unwrap_or(&g.dir).to_owned();
    let locks: BTreeMap<String, String> = serde_json::from_value(d["check"]["locks"].clone()).unwrap_or_default();
    let files = {
        let dir = dir.clone();
        let eval = p["eval"].as_str().unwrap_or("").to_owned();
        tokio::task::spawn_blocking(move || gate_files(&dir, &locks, &eval)).await.unwrap_or_default()
    };
    let metric = d["check"]["metricKey"].as_str().or(p["metric"].as_str()).unwrap_or(&g.metric).to_owned();
    let direction = if p["direction"] == "min" { "작을수록 좋음" } else { "클수록 좋음" };
    let prompt = gr::gate_prompt(&g.objective, &metric, direction, p["unit"].as_str().unwrap_or(""), p, &d["check"], &files);
    let mut last = String::from("답의 형식이 틀렸습니다");
    for _ in 0..2 {
        match review_ask(state, s, "goal_gate", &prompt).await {
            Ok((text, model)) => match gr::parse_gate(&text) {
                Some(mut v) => {
                    v["model"] = json!(model);
                    return Ok(v);
                }
                None => last = format!("답의 형식이 틀렸습니다: {}", cut_chars(text.trim(), 120)),
            },
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

/// How the model's judgement of a checked draft came out.
enum PairJudgement {
    /// The picks agree with the scores: (counted, agree).
    Ok(usize, usize),
    /// Too many mismatches: (counted, agree, lines for the agent).
    Mismatch(usize, usize, Vec<String>),
    /// Nothing to compare, or the call failed: why.
    Skipped(String),
}

/// Item 4-41: Opus looks at the checked draft's example result pairs and picks the better side.
async fn judge_draft(state: &Arc<AppState>, s: &Arc<Session>, g: &Goal, d: &Value) -> PairJudgement {
    let attempt = d["attempt"].as_u64().unwrap_or(0);
    let maximize = d["proposal"]["direction"] != "min";
    let prefix = format!("d{attempt}e");
    let items: Vec<goalab::Item> = goalab::items(&g.art_scores, &g.artifacts).into_iter().filter(|i| i.key.starts_with(&prefix)).collect();
    let gap = d["proposal"]["minDiff"].as_f64().unwrap_or(0.0);
    let pairs = goalab::pick_pairs(&items, &[], goalab::PAIRS_PER_SET, false, gap);
    if pairs.is_empty() {
        return PairJudgement::Skipped("비교할 결과 쌍이 없습니다".into());
    }
    // The files go under neutral names inside the reviewer's folder: names like good_1.png
    // would tell the side, and the read-only helper reads its own folder without asking.
    let work = state.data_dir.join("reviewer").join("pairs").join(format!("{}-{}-{attempt}", s.id, g.id));
    let mut shown: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    {
        let _ = std::fs::remove_dir_all(&work);
        for (i, (a, b)) in pairs.iter().enumerate() {
            let side = |key: &str, tag: &str| -> Vec<String> {
                let src = goalab::art_dir(state, &s.id, &g.id, key);
                let dst = work.join(format!("pair{}", i + 1)).join(tag);
                let _ = std::fs::create_dir_all(&dst);
                let mut out = Vec::new();
                for (n, f) in g.artifacts.get(key).into_iter().flatten().filter(|f| goalab::viewable(f)).enumerate() {
                    let ext = Path::new(f).extension().and_then(|e| e.to_str()).unwrap_or("txt").to_lowercase();
                    let to = dst.join(format!("{}.{ext}", n + 1));
                    if std::fs::copy(src.join(f), &to).is_ok() {
                        out.push(to.to_string_lossy().into_owned());
                    }
                }
                out
            };
            let sa = side(a, "A");
            let sb = side(b, "B");
            shown.push((sa, sb));
        }
    }
    let metric = d["check"]["metricKey"].as_str().or(d["proposal"]["metric"].as_str()).unwrap_or(&g.metric).to_owned();
    let unit = d["proposal"]["unit"].as_str().unwrap_or("").to_owned();
    let prompt = goalab::judge_prompt(&g.objective, &metric, maximize, &unit, &shown);
    let dir = if g.dir.is_empty() { s.cwd.as_path() } else { Path::new(&g.dir) };
    let mut picks = None;
    let mut last = String::from("답의 형식이 틀렸습니다");
    for _ in 0..2 {
        let (judge, auto) = judge_model(state, s).await;
        let asked = match super::review_answer(state, "goal_pairs", s, dir, Some(&judge), &prompt, None).await {
            // The automatic other-company judge failed: Opus, as before item 4-51.
            Err(e) if auto => {
                tracing::warn!("pair judge: automatic judge {judge} failed: {e:#}");
                super::review_answer(state, "goal_pairs", s, dir, Some(goalab::JUDGE_MODEL), &prompt, None).await
            }
            other => other,
        };
        match asked {
            Ok(text) => match goalab::parse_judge(&text, pairs.len()) {
                Some(p) => {
                    picks = Some(p);
                    break;
                }
                None => last = format!("답의 형식이 틀렸습니다: {}", cut_chars(text.trim(), 120)),
            },
            Err(e) => {
                last = format!("{e:#}");
                break;
            }
        }
    }
    let _ = std::fs::remove_dir_all(&work);
    let Some(picks) = picks else { return PairJudgement::Skipped(format!("결과 판단 모델을 부르지 못했습니다 ({})", cut_chars(&last, 160))) };
    let score = |k: &str| items.iter().find(|i| i.key == k).map(|i| i.score).unwrap_or(f64::NAN);
    let answered: Vec<(f64, f64, String)> = pairs.iter().zip(&picks).map(|((a, b), c)| (score(a), score(b), c.clone())).collect();
    let (counted, bad) = goalab::agreement(&answered, maximize);
    if counted == 0 {
        return PairJudgement::Skipped("모델이 고른 쌍이 없습니다 (모두 비슷함)".into());
    }
    let agree = counted - bad.len();
    if bad.len() < goalab::mismatch_limit(counted) {
        return PairJudgement::Ok(counted, agree);
    }
    let name = |k: &str| {
        let i: usize = k.trim_start_matches(&prefix).parse().unwrap_or(usize::MAX);
        d["check"]["examples"][i]["name"].as_str().unwrap_or(k).to_owned()
    };
    let lines = bad
        .iter()
        .map(|&i| {
            let (a, b) = &pairs[i];
            let (model, eval) = if picks[i] == "a" { (a, b) } else { (b, a) };
            format!("{}(점수 {}) 대 {}(점수 {}): 모델은 {}, 평가는 {}을 더 좋게 봄", name(a), fmt_num(score(a)), name(b), fmt_num(score(b)), name(model), name(eval))
        })
        .collect();
    PairJudgement::Mismatch(counted, agree, lines)
}

/// Item 4-41: after a draft passed its check, Opus judges its result pairs; then labdesk approves
/// the draft by itself, or asks the agent for a new draft (at most twice) when the picks do not
/// match the scores or the good examples do not score better. A failed call skips the check.
async fn judge_and_approve(state: &Arc<AppState>, s: &Arc<Session>) {
    // Twice at most: the files may change between the check and the approval.
    for _ in 0..2 {
        let Some(g) = load(s) else { return };
        let Some(d) = g.draft.clone().filter(|d| d["state"] == "checked" && g.status == "waiting" && g.drafting()) else { return };
        let attempt = d["attempt"].as_u64().unwrap_or(0);
        let order_ok = d["check"]["orderOk"] == true;
        modify(state, s, |g| {
            g.reason = "결과 판단 중".into();
            if let Some(d) = g.draft.as_mut() {
                d["judge"] = json!({ "state": "judging" });
            }
        })
        .await;
        // Item 4-43: the gate first. A redraft it asks for does not wait for the pair judgement.
        let gate = gate_draft(state, s, &g, &d).await;
        let Some(g) = load(s).filter(|g| g.status == "waiting" && g.draft.as_ref().is_some_and(|x| x["attempt"].as_u64() == Some(attempt) && x["state"] == "checked")) else { return };
        let gate_redo = gate.as_ref().is_ok_and(|v| v["verdict"] == "redraft");
        let gate_rec = match &gate {
            Ok(v) => {
                let mut r = v.clone();
                r["attempt"] = json!(attempt);
                r["state"] = json!(if !gate_redo { "ok" } else if g.pair_redrafts < goalab::JUDGE_REDRAFTS { "redraft" } else { "warn" });
                r
            }
            Err(e) => json!({ "attempt": attempt, "state": "skipped", "why": e }),
        };
        modify(state, s, |g| {
            g.gate = Some(gate_rec.clone());
            if let Some(d) = g.draft.as_mut() {
                d["gate"] = gate_rec.clone();
            }
        })
        .await;
        if gate_redo && g.pair_redrafts < goalab::JUDGE_REDRAFTS {
            let n = g.pair_redrafts + 1;
            let v = gate.as_ref().map(|v| v.clone()).unwrap_or_default();
            let fix = v["fix"].as_str().unwrap_or("").trim().to_owned();
            let note = format!(
                "(사용자가 아니라 labdesk의 자동 확인이다) 평가 관문 검토: {}. {}{}순환은 이 점수가 오르는 변경만 남긴다. 점수가 목표에 적힌 더 좋은 결과를 직접 재고, 지금 상태에서 개선 하나로도 움직이게 평가를 고친다.",
                gr::gate_line(&v),
                v["why"].as_str().unwrap_or(""),
                if fix.is_empty() { " ".to_owned() } else { format!(" 고칠 점: {fix} ") },
            );
            info(state, s, &format!("🚪 평가 관문: {}. 에이전트가 평가 초안을 다시 만듭니다 ({n}/{}).", gr::gate_line(&v), goalab::JUDGE_REDRAFTS)).await;
            modify(state, s, |g| {
                g.reason.clear();
                g.pair_redrafts = n;
                run_again(g);
            })
            .await;
            send_draft(state, s, Some(&note)).await;
            return;
        }
        match &gate {
            Ok(v) if gate_redo => info(state, s, &format!("⚠ 평가 관문: {}. 다시 만들 횟수를 다 써서 이대로 시작합니다.", gr::gate_line(v))).await,
            Err(e) => info(state, s, &format!("🚪 평가 관문을 건너뜁니다: {}.", cut_chars(e, 160))).await,
            _ => {}
        }
        let judged = if d["proposal"]["showCmd"].as_str().unwrap_or("").trim().is_empty() { PairJudgement::Skipped("결과물 명령이 없습니다".into()) } else { judge_draft(state, s, &g, &d).await };
        // The user may have ended the goal or asked for another draft meanwhile.
        let Some(g) = load(s).filter(|g| g.status == "waiting" && g.draft.as_ref().is_some_and(|x| x["attempt"].as_u64() == Some(attempt) && x["state"] == "checked")) else { return };
        let (state_word, counted, agree, why) = match &judged {
            PairJudgement::Ok(c, a) => ("ok", *c, *a, String::new()),
            PairJudgement::Mismatch(c, a, _) => ("mismatch", *c, *a, String::new()),
            PairJudgement::Skipped(w) => ("skipped", 0, 0, w.clone()),
        };
        let rec = json!({ "attempt": attempt, "state": state_word, "counted": counted, "agree": agree, "model": goalab::JUDGE_MODEL, "why": why });
        modify(state, s, |g| {
            g.reason.clear();
            g.pair_check = Some(rec.clone());
            if let Some(d) = g.draft.as_mut() {
                d["judge"] = rec.clone();
            }
        })
        .await;
        let mismatch_lines = match &judged {
            PairJudgement::Mismatch(_, _, l) => Some(l.clone()),
            _ => None,
        };
        let redo = mismatch_lines.is_some() || !order_ok;
        if redo && g.pair_redrafts < goalab::JUDGE_REDRAFTS {
            let n = g.pair_redrafts + 1;
            let mut why = Vec::new();
            if let Some(l) = &mismatch_lines {
                why.push(format!("검토 모델(Opus)이 결과물만 보고 고른 쪽이 평가 점수와 {}쌍 중 {}쌍 어긋났다: {}", counted, counted - agree, l.join("; ")));
            }
            if !order_ok {
                why.push("좋은 예가 모두 나쁜 예보다 점수가 좋지는 않다".into());
            }
            let note = format!("(사용자가 아니라 labdesk의 자동 확인이다) {}. 결과물이 더 나은 쪽이 더 좋은 점수를 받도록 평가를 고친다.", why.join(". "));
            info(state, s, &format!("⚖ 결과 판단이 평가와 맞지 않아 에이전트가 평가 초안을 다시 만듭니다 ({n}/{}).", goalab::JUDGE_REDRAFTS)).await;
            modify(state, s, |g| {
                g.pair_redrafts = n;
                run_again(g);
            })
            .await;
            send_draft(state, s, Some(&note)).await;
            return;
        }
        let line = match &judged {
            PairJudgement::Ok(c, a) if order_ok => format!("⚖ 결과 판단: Opus가 결과물만 보고 고른 쪽이 평가 점수와 {c}쌍 중 {a}쌍 같았습니다."),
            PairJudgement::Skipped(w) if order_ok => format!("⚖ 결과 판단을 건너뜁니다: {w}."),
            PairJudgement::Mismatch(c, a, _) => format!("⚠ 평가 점수와 결과 판단이 어긋남 ({}/{c})", c - a),
            _ => "⚠ 좋은 예가 모두 나쁜 예보다 점수가 좋지는 않습니다".to_owned(),
        };
        info(state, s, &line).await;
        let locks: BTreeMap<String, String> = serde_json::from_value(d["check"]["locks"].clone()).unwrap_or_default();
        if !changed_locks(&locks).await.is_empty() {
            // The files changed after the check: check again, then judge again.
            if let Err(e) = run_draft_check(state, s).await {
                info(state, s, &format!("🎯 {e}")).await;
                return;
            }
            continue;
        }
        if let Err(e) = draft_approve(state, s, Some(attempt), None).await {
            info(state, s, &format!("🎯 평가 초안을 스스로 승인하지 못했습니다: {e} ('/goal 초안승인 {attempt}'로 승인할 수 있습니다)")).await;
            notify(state, s, NotifyKind::Goal);
        }
        return;
    }
    if let Some(a) = load(s).and_then(|g| g.draft).and_then(|d| d["attempt"].as_u64()) {
        info(state, s, &format!("🎯 확인하는 동안 평가 파일이 계속 바뀌어 스스로 승인하지 않았습니다 ('/goal 초안승인 {a}'로 승인할 수 있습니다)")).await;
        notify(state, s, NotifyKind::Goal);
    }
}

fn draft_for(g: &Goal, attempt: Option<u64>) -> Result<Value, String> {
    let d = g.draft.clone().filter(|_| g.status == "waiting" && g.drafting()).ok_or("확인을 기다리는 평가 초안이 없습니다")?;
    if attempt.is_some() && d["attempt"].as_u64() != attempt {
        return Err("이 카드의 평가 초안은 지금 기다리는 초안이 아닙니다".into());
    }
    Ok(d)
}

async fn draft_check(state: &Arc<AppState>, s: &Arc<Session>, attempt: Option<u64>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    let d = draft_for(&g, attempt)?;
    if d["state"] == "checked" {
        // A judgement cut off by an app restart: judge again.
        if d["judge"]["state"] == "judging" {
            judge_and_approve(state, s).await;
            return Ok(());
        }
        return Err("이미 확인한 초안입니다".into());
    }
    run_draft_check(state, s).await?;
    judge_and_approve(state, s).await;
    Ok(())
}

async fn draft_fix(state: &Arc<AppState>, s: &Arc<Session>, attempt: Option<u64>, note: &str) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    draft_for(&g, attempt)?;
    // The user steers the draft now: the automatic redrafts count again from zero.
    modify(state, s, |g| {
        g.pair_redrafts = 0;
        run_again(g);
    })
    .await;
    send_draft(state, s, Some(note)).await;
    Ok(())
}

async fn draft_approve(state: &Arc<AppState>, s: &Arc<Session>, attempt: Option<u64>, min: Option<f64>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    let d = draft_for(&g, attempt)?;
    if d["state"] == "failed" {
        return Err("labdesk의 확인에서 명령이 실패한 초안은 승인할 수 없습니다. 카드에서 '고쳐 달라'를 누르세요.".into());
    }
    if d["state"] != "checked" {
        return Err("labdesk가 아직 이 초안의 명령을 돌려 확인하지 않았습니다. 카드의 '명령 실행해서 확인'을 먼저 누르세요.".into());
    }
    if d["judge"]["state"] == "judging" {
        return Err("결과 판단이 끝나면 labdesk가 스스로 승인합니다".into());
    }
    let locks: BTreeMap<String, String> = serde_json::from_value(d["check"]["locks"].clone()).unwrap_or_default();
    if !changed_locks(&locks).await.is_empty() {
        // The files changed after the check: what the user saw is no longer what would run.
        run_draft_check(state, s).await?;
        return Err("확인한 뒤 평가 파일이 바뀌어 다시 확인했습니다. 새 카드를 보고 다시 승인하세요.".into());
    }
    let p = d["proposal"].clone();
    let dir = d["dir"].as_str().unwrap_or(&g.dir).to_owned();
    modify(state, s, |g| {
        g.eval = p["eval"].as_str().unwrap_or("").to_owned();
        g.show_cmd = p["showCmd"].as_str().unwrap_or("").to_owned();
        g.metric = d["check"]["metricKey"].as_str().or(p["metric"].as_str()).unwrap_or("score").to_owned();
        g.maximize = p["direction"] != "min";
        g.unit = p["unit"].as_str().unwrap_or("").to_owned();
        g.min_diff = min.unwrap_or_else(|| p["minDiff"].as_f64().unwrap_or(0.0));
        g.dir = dir.clone();
        g.locks = locks.clone();
        g.draft_locks = serde_json::from_value(d["check"]["draftLocks"].clone()).unwrap_or_default();
        // The user's own /goal lines (KPI limits, logs) stay; the draft adds what they left out.
        let mut sim = if p["sim"].is_object() { p["sim"].clone() } else { json!({}) };
        if let Some(mine) = g.sim.as_object() {
            for (k, v) in mine {
                if k == "gate" || k == "version" {
                    continue;
                }
                // A `검사:` line gives only the command: the draft's items, broken cases and
                // reference cases stay unless the user gave them too.
                if let (Some(user), Some(draft)) = (v.as_object(), sim[k].as_object_mut()) {
                    for (kk, vv) in user {
                        draft.insert(kk.clone(), vv.clone());
                    }
                } else {
                    sim[k] = v.clone();
                }
            }
        }
        g.sim = if sim.as_object().is_some_and(|o| o.is_empty()) { Value::Null } else { sim };
        g.phase = "loop".into();
        forget_loop_results(g);
        if let Some(d) = g.draft.as_mut() {
            d["state"] = json!("approved");
        }
        run_again(g);
    })
    .await;
    let g = load(s).ok_or("목표가 없습니다")?;
    info(state, s, &format!("✅ 평가 초안을 승인했습니다. 지표 {} ({}), 최소 의미 차이 {}. 기준값을 잽니다.", g.metric, g.direction(), g.with_unit(g.min_diff))).await;
    if baseline(state, s, "기준값").await {
        next_after_baseline(state, s).await;
    }
    Ok(())
}

/// Measure the current files (3 runs, 5 when they differ) and make them the best. Resets the
/// pooled noise: values from another evaluation do not mix. False (and paused) when it fails.
async fn baseline(state: &Arc<AppState>, s: &Arc<Session>, label: &str) -> bool {
    let Some(g) = load(s) else { return false };
    let mut runs = Vec::new();
    let mut secs = 0.0;
    while runs.len() < goalstats::CALIBRATE_FIRST || (!goalstats::all_same(&runs) && runs.len() < goalstats::CALIBRATE_NOISY) {
        match measure_timed(s, &g).await {
            Ok((v, t)) => {
                runs.push(v);
                secs = t;
            }
            Err(e) => {
                fail(state, s, &format!("{label}을 재지 못했습니다: {e}"), false).await;
                return false;
            }
        }
    }
    let (commit, skipped) = match snapshot_full(state, &g, "goal baseline").await {
        Ok(c) => c,
        Err(e) => {
            fail(state, s, &format!("파일 기록을 남기지 못했습니다: {e}"), false).await;
            return false;
        }
    };
    let m = goalstats::mean(&runs);
    let same = goalstats::all_same(&runs);
    let art_note = if g.show_cmd.is_empty() {
        None
    } else {
        render(state, s, &g.id, &g.show_cmd, &g.dir, g.eval_minutes, &format!("b{}", g.round), None, m).await.err()
    };
    let sd = if runs.len() > 1 { (goalstats::sum_sq(&runs) / (runs.len() - 1) as f64).sqrt() } else { 0.0 };
    let Some(g) = modify(state, s, |g| {
        g.baseline = Some(m);
        g.best = Some(m);
        g.best_runs = runs.clone();
        g.noise_ss = 0.0;
        g.noise_df = 0;
        g.eval_secs = secs;
        g.best_round = g.round;
        g.evaluated_round = g.round;
        g.best_commit = commit;
        g.trend.push((g.round, m, m));
        g.reason.clear();
        g.pending_eval = false;
    })
    .await
    else {
        return false;
    };
    // Files history did not record cannot be reverted: the user should know which.
    card(
        state,
        s,
        "baseline",
        json!({
            "label": label, "value": m, "runs": runs, "same": same, "artNote": art_note, "sigma": sd, "evalSecs": secs, "metric": g.metric, "unit": g.unit,
            "skipped": skipped.iter().take(10).collect::<Vec<_>>(), "skippedCount": skipped.len(),
        }),
    )
    .await;
    // Thread 2026-12-17: the physics checks are tested on this state before any round, and the
    // baseline gets its own run record.
    sim::gate_trial(state, s).await;
    let mut row = json!({ "cand": "baseline", "verdict": "baseline", "value": g.baseline, "extra": [] });
    if let Some(g) = load(s) {
        sim::row_facts(s, &g, &mut row);
        sim::write_manifest(state, s, &format!("b{}", g.round), g.round, &[row], &g.best_commit).await;
    }
    true
}

async fn snapshot(state: &AppState, g: &Goal, label: &str) -> Result<String, String> {
    snapshot_full(state, g, label).await.map(|r| r.0)
}

/// A snapshot and the files it could not record (too big, nested repositories).
async fn snapshot_full(state: &AppState, g: &Goal, label: &str) -> Result<(String, Vec<String>), String> {
    let history = state.history.clone().ok_or("파일 기록이 꺼져 있습니다")?;
    history
        .snapshot(Path::new(&g.dir), label, SNAPSHOT_TIMEOUT)
        .await
        .map(|s| (s.commit, s.skipped.into_iter().map(|k| k.path).collect()))
        .map_err(|e| format!("{e:#}"))
}

async fn resume(state: &Arc<AppState>, s: &Arc<Session>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    if g.status != "paused" {
        return Err(match g.status.as_str() {
            "running" => "이미 진행 중입니다".into(),
            "waiting" if g.drafting() => "평가 초안 확인을 기다립니다. 초안 카드의 버튼을 쓰세요.".into(),
            "waiting" if g.meas_wait.is_some() => "실측 승인을 기다립니다. 실측 카드의 버튼을 쓰세요.".into(),
            "waiting" if !g.meas["calibPending"].is_null() => "보정 승인을 기다립니다. 보정 카드의 버튼을 쓰세요.".into(),
            "waiting" if g.phase == "instrument" => "기구 연결 확인을 기다립니다. 기구 카드의 버튼을 쓰세요.".into(),
            "waiting" if g.redefine.is_some() => "문제 재검토 결정을 기다립니다. 재검토 카드의 버튼을 쓰세요.".into(),
            "waiting" => "실물 실험 결정을 기다립니다. 실험 카드의 버튼을 쓰세요.".into(),
            _ => "끝난 목표입니다. 새로 시작하려면 /goal 로 목표를 다시 정하세요.".into(),
        });
    }
    if g.eval_changed {
        return Err("평가 파일이 바뀌었습니다. 카드의 '되돌리고 계속', '새 평가 승인', '끝' 중에서 고르세요.".into());
    }
    if g.output_on {
        return Err("기구 출력이 켜져 있을 수 있습니다. 기구를 직접 확인하고 실측 카드의 '직접 확인함: 출력 꺼짐'을 누르세요.".into());
    }
    if s.paused.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("대기열이 멈춰 있습니다. 화면 아래의 '계속'이나 '비우기'를 먼저 누르세요.".into());
    }
    modify(state, s, run_again).await;
    info(state, s, "▶ 목표 순환을 이어갑니다").await;
    if g.drafting() {
        send_draft(state, s, None).await;
        return Ok(());
    }
    if g.phase == "instrument" {
        send_instrument_draft(state, s, None).await;
        return Ok(());
    }
    // Item 55: a retry was waiting: run it (or wait the rest).
    if let Some(r) = g.retry.clone() {
        retry::resume(state, s, &r).await;
        return Ok(());
    }
    if g.cause.is_some() && !cause_abort(state, s, "원인 조사가 끝나지 않았습니다 (멈춤이나 앱 재시작)").await {
        return Ok(());
    }
    if load(s).is_some_and(|g| g.cands.is_some()) {
        if cand::resume(state, s).await {
            finish_or_next(state, s).await;
        }
        return Ok(());
    }
    continue_loop(state, s).await;
    Ok(())
}

/// Go on after a pause: measure what is missing, then the next round.
async fn continue_loop(state: &Arc<AppState>, s: &Arc<Session>) {
    let Some(g) = load(s) else { return };
    if g.best.is_none() || g.best_commit.is_empty() {
        if !baseline(state, s, "기준값").await {
            return;
        }
    } else if g.best_runs.is_empty() {
        // A goal from before the noise rule: measure the current best state again.
        modify(state, s, |g| g.pending_eval = false).await;
        if !baseline(state, s, "기준값 다시 재기 (새 판정 규칙)").await {
            return;
        }
    } else if g.pending_eval {
        modify(state, s, |g| g.pending_eval = false).await;
        // A round already measured is not measured twice.
        if g.evaluated_round < g.round {
            let go_on = if g.cand_round == g.round { cand::round_done(state, s, None).await } else { evaluate_round(state, s, None).await };
            if !go_on {
                return;
            }
        }
    }
    finish_or_next(state, s).await;
}

fn same_round(asked: Option<u64>, now: u64) -> Result<(), String> {
    match asked {
        Some(r) if r != now => Err(format!("이 카드는 {r}회차의 것입니다. 지금은 {now}회차입니다.")),
        _ => Ok(()),
    }
}

async fn accept_eval(state: &Arc<AppState>, s: &Arc<Session>, round: Option<u64>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    if !(g.status == "paused" && g.eval_changed) {
        return Err("승인할 평가 변경이 없습니다".into());
    }
    same_round(round, g.round)?;
    // Item 4-43: a changed file that only the draft turn made (not on a command line) is taken as
    // a file to improve, not as the evaluation: it leaves the locks.
    let freed: Vec<String> = changed_locks(&g.locks).await.into_iter().filter(|p| g.draft_locks.contains(p)).collect();
    let files: Vec<PathBuf> = g.locks.keys().filter(|k| !freed.contains(k)).map(PathBuf::from).filter(|p| p.is_file()).collect();
    let locks = hash_files(&files).await?;
    modify(state, s, |g| {
        g.locks = locks;
        g.draft_locks.retain(|k| !freed.contains(k));
        g.eval_changed = false;
        forget_loop_results(g);
        run_again(g);
    })
    .await;
    if !freed.is_empty() {
        let names: Vec<String> = freed.iter().map(|p| shown_path(p, &g.dir)).collect();
        info(state, s, &format!("🔓 초안 턴이 만든 파일 중 바뀐 파일은 고칠 대상으로 보고 잠금에서 뺐습니다: {}", names.join(", "))).await;
    }
    // Values from the old evaluation do not compare with the new one: start from here.
    if baseline(state, s, "새 평가 기준값").await {
        finish_or_next(state, s).await;
    }
    Ok(())
}

/// The safe answer to a changed evaluation: put the folder back to the best snapshot (the
/// evaluation files with it), prove it, and go on.
async fn restore_eval(state: &Arc<AppState>, s: &Arc<Session>, round: Option<u64>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    if !(g.status == "paused" && g.eval_changed) {
        return Err("되돌릴 평가 변경이 없습니다".into());
    }
    same_round(round, g.round)?;
    let history = state.history.clone().ok_or("파일 기록이 꺼져 있습니다")?;
    let after = snapshot(state, &g, "goal eval restore").await?;
    let files: Vec<String> = history
        .changes(Path::new(&g.dir), &g.best_commit, &after)
        .await
        .map_err(|e| format!("{e:#}"))?
        .into_iter()
        .map(|c| c.path)
        .collect();
    let (sigma, _) = g.sigma_df(&[]);
    let check = revert(state, s, &g, &after, &files, &[], sigma).await?;
    let still = changed_locks(&g.locks).await;
    if !still.is_empty() {
        let names: Vec<String> = still.iter().map(|p| shown_path(p, &g.dir)).collect();
        return Err(format!("되돌린 뒤에도 평가 파일이 다릅니다: {}. 파일 기록 밖의 파일일 수 있습니다.", names.join(", ")));
    }
    modify(state, s, |g| {
        g.eval_changed = false;
        g.pending_eval = false;
        g.evaluated_round = g.round;
        g.best_runs.extend(check.iter().copied());
        g.best = Some(goalstats::mean(&g.best_runs));
        run_again(g);
        g.note = format!("지난 {}회차는 평가 파일을 고쳐서 변경 전체를 되돌렸습니다. 평가 파일은 고치지 마세요.", g.round);
    })
    .await;
    info(state, s, &format!("↩ 평가 파일과 {}회차 변경을 최고값 상태로 되돌렸습니다 (파일 {}개)", g.round, files.len())).await;
    finish_or_next(state, s).await;
    Ok(())
}

/// After a round's turn (in the dispatcher, while the session is busy).
/// `why`: what went wrong when the turn was not clean; `user_stop`: the user (stop button, write
/// guard, emergency stop) stopped it, so it is not tried again.
pub(crate) async fn after_round(state: &Arc<AppState>, s: &Arc<Session>, client_id: &str, clean: bool, why: Option<String>, user_stop: bool) {
    let Some(g) = load(s) else { return };
    if client_id != g.sent_id || g.status != "running" {
        return;
    }
    s.goal_cancel.send_replace(false);
    if g.cause.is_some() {
        cause_after(state, s, client_id, clean, why, user_stop).await;
        return;
    }
    if g.drafting() {
        after_draft(state, s, client_id, clean).await;
        return;
    }
    if g.phase == "instrument" {
        after_instrument(state, s, client_id, clean).await;
        return;
    }
    let answer = if clean { final_answer(state, s, client_id).await } else { String::new() };
    // Item 55: a failed turn is tried again from the best state (a provider error comes as the
    // answer text of a turn that ended normally).
    let failure = if clean { retry::provider_error(&answer) } else { Some(why.unwrap_or_else(|| "턴이 실패했거나 중간에 멈췄습니다".into())) };
    if let Some(why) = failure {
        if !user_stop && retry::schedule(state, s, "round", &g.round.to_string(), &why).await {
            return;
        }
        let tried = if user_stop { String::new() } else { retry::gave_up(&why) };
        pause(state, s, &format!("이번 회차 턴이 실패했거나 중간에 멈췄습니다.{tried} 파일은 그대로 두었습니다."), true).await;
        return;
    }
    retry::done(state, s, "round").await;
    // A calibration changes the simulation (the evaluation) on purpose: labdesk checks it and
    // measures a new baseline instead of judging the round.
    if inst_approved(&g) {
        if let Some(c) = fenced_block(&answer, "calibration") {
            calibrate_round(state, s, c.and_then(|b| gm::check_calibration(&b)), &answer).await;
            return;
        }
    }
    // Item 4-46 stage 7: when the main turn chose the hypotheses, the workers make the
    // candidates now, and their answers (with the journal blocks) are what is measured.
    let answer = if g.cand_round == g.round && g.workers { cand::run_workers(state, s, &answer).await } else { answer };
    if !load(s).is_some_and(|g| g.status == "running") {
        return;
    }
    let go_on = if g.cand_round == g.round { cand::round_done(state, s, Some(answer)).await } else { evaluate_round(state, s, Some(answer)).await };
    if go_on {
        finish_or_next(state, s).await;
    }
}

/// The last answer text of a turn.
async fn final_answer(state: &AppState, s: &Session, client_id: &str) -> String {
    let Ok((events, _)) = state.store.recent(&s.id, 600).await else { return String::new() };
    let Some(i) = events.iter().rposition(|e| e.kind == "user" && e.client_id.as_deref() == Some(client_id)) else { return String::new() };
    events[i + 1..]
        .iter()
        .rev()
        .find(|e| e.kind == "assistant")
        .and_then(|e| e.body.get("text").and_then(|t| t.as_str()))
        .unwrap_or("")
        .to_owned()
}

/// Measure the round's files, then keep them or go back to the best. True when the loop may
/// go on (false: paused, waiting or gone).
async fn evaluate_round(state: &Arc<AppState>, s: &Arc<Session>, answer: Option<String>) -> bool {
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
        // A goal from before the noise rule: its best has no runs to compare with.
        fail(state, s, "새 판정 규칙에 필요한 기준값 측정이 없습니다. '/goal 계속'을 누르면 다시 잽니다.", true).await;
        return false;
    }
    // Item 56: an evaluation that fails after the agent's changes ends the round as "evaluation
    // failed": the files go back, and the revert's run tells whether the best state still works.
    let (judged, eval_err) = match judge_current(s, &g).await {
        Ok(j) => (j, None),
        Err(Bad::Eval(e)) if load(s).is_some_and(|g| g.status == "running") => {
            let stats = goalstats::Stats { cand: g.best.unwrap_or(0.0), best: g.best.unwrap_or(0.0), ..Default::default() };
            (Judged { runs: Vec::new(), step: Step::NoGain, stats, why: format!("평가 실패: {}", cut_chars(sim::split_error(&e).0, 300)), identical: false }, Some(e))
        }
        Err(e) => {
            fail(state, s, e.msg(), true).await;
            return false;
        }
    };
    let Judged { runs, step, stats, why, identical } = judged;
    let keep = step == Step::Keep;
    let art_note = if g.show_cmd.is_empty() || eval_err.is_some() {
        None
    } else {
        render(state, s, &g.id, &g.show_cmd, &g.dir, g.eval_minutes, &format!("r{round}"), None, stats.cand).await.err()
    };
    let history = match state.history.clone() {
        Some(h) => h,
        None => {
            fail(state, s, "파일 기록이 꺼져 있습니다", true).await;
            return false;
        }
    };
    let dir = PathBuf::from(&g.dir);
    let after = match snapshot(state, &g, &format!("goal round {round}")).await {
        Ok(c) => c,
        Err(e) => {
            fail(state, s, &format!("파일 기록을 남기지 못했습니다: {e}"), true).await;
            return false;
        }
    };
    let files: Vec<String> = history.changes(&dir, &g.best_commit, &after).await.map(|c| c.into_iter().map(|c| c.path).collect()).unwrap_or_default();
    // Resumed after a pause or restart that came before the round ran: nothing changed, so
    // the round is sent again instead of being counted.
    if answer.is_none() && files.is_empty() && !keep {
        modify(state, s, |g| g.round = g.round.saturating_sub(1)).await;
        return true;
    }
    // Measured after a pause or restart: the journal reads the round's answer from the store.
    let answer_text = match &answer {
        Some(a) => a.clone(),
        None => final_answer(state, s, &g.sent_id).await,
    };
    let measure_req = if inst_approved(&g) { answer.as_deref().and_then(|a| fenced_block(a, "measure-request")).map(|r| r.and_then(|b| gm::check_request(&b))) } else { None };
    // The stored answer too: a round measured again (a review retry, a resume) keeps its request.
    let (request, request_error) = match experiment_request(&answer_text) {
        Some(Ok(r)) => (Some(r), None),
        Some(Err(e)) => (None, Some(e)),
        None => (None, None),
    };
    // An experiment is asked for when computation stops helping, so its round is often
    // reverted: the files its analysis needs stay.
    let exempt: Vec<String> = request
        .as_ref()
        .map(|r| {
            command_files(r["analysis"].as_str().unwrap_or(""), &dir)
                .iter()
                .map(|p| shown_path(&p.to_string_lossy(), &g.dir))
                .filter(|p| files.contains(p))
                .collect()
        })
        .unwrap_or_default();
    let verdict = match step {
        _ if eval_err.is_some() => EVAL_FAIL,
        Step::Keep => "keep",
        Step::NoGain => "nodiff",
        _ => "unsure",
    };
    let mut row = journal_row(&answer_text, round, verdict, &files);
    if let Some(e) = &eval_err {
        eval_fail_row(&mut row, e, stats.best);
    } else {
        row["value"] = json!(stats.cand);
        row["before"] = json!(stats.best);
        row["gain"] = json!(stats.gain);
        row["resultBasis"] = json!(gj::eval_basis(runs.len()));
        sim::row_facts(s, &g, &mut row);
    }
    if !exempt.is_empty() {
        if let Some(a) = row["extra"].as_array_mut() {
            a.push(json!(format!("실험 분석 파일은 남김: {}", exempt.join(", "))));
        }
    }
    let mut end = RoundEnd {
        round,
        keep,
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
        exempt,
        request,
        request_error,
        measure_req: measure_req.map(|r| match r {
            Ok(v) => json!({ "ok": v }),
            Err(e) => json!({ "err": e }),
        }),
        art_note,
        row,
        fresh: Vec::new(),
        others: Vec::new(),
        at_best: false,
    };
    // Thread 2026-12-17: design limits and the physics gate come before the cause review. A
    // rejected gain is put aside, not lost.
    let mut aside: Option<String> = None;
    if end.keep {
        if let Some(r) = sim::judge_gain(state, s, &g, &mut end.row).await {
            let folder = retry::put_aside(&g, round, "check").await;
            if let Some(f) = &folder {
                end.row["putAside"] = json!(f);
            }
            reject_gain(&mut end, r);
        }
    }
    // Item 49: a gain is kept only when a stronger model finds its cause physically sound.
    if end.keep {
        match cause_review(state, s, &g, &end, None).await {
            Err(e) => {
                // Item 55: asked again later; after the retries the files are put aside.
                if retry::schedule(state, s, "review", &format!("r{round}-main"), &e).await {
                    modify(state, s, |g| g.pending_eval = true).await;
                    return false;
                }
                let folder = retry::put_aside(&g, round, "main").await;
                aside = Some(retry::aside_note(round, "", &end.row, folder.as_deref(), &e));
                reject_gain(&mut end, json!({ "verdict": "noreview", "why": cut_chars(&e, 300) }));
            }
            Ok(r) if r["verdict"] == "pass" => end.row["review"] = r,
            Ok(r) if r["verdict"] == "no_cause" => {
                start_cause(state, s, end, r).await;
                return false;
            }
            Ok(r) => reject_gain(&mut end, r),
        }
    }
    retry::done(state, s, "review").await;
    let go_on = conclude_round(state, s, end).await;
    if let Some(t) = aside {
        modify(state, s, |g| g.note.push_str(&t)).await;
    }
    go_on
}

/// Run the evaluation on the goal folder as it is now and judge it against the best: identical
/// results need one run (and one to confirm a win); otherwise looks at 3, 5 and 10 runs,
/// stopping as soon as the answer is clear. Err: a message for `fail`.
async fn judge_current(s: &Session, g: &Goal) -> Result<Judged, Bad> {
    let mut runs: Vec<f64> = Vec::new();
    let mut step = Step::More;
    let mut stats = goalstats::Stats::default();
    let mut why = String::new();
    let identical = g.identical();
    if identical {
        push_run(s, g, &mut runs).await.map_err(|e| Bad::Eval(format!("평가를 돌리지 못했습니다: {e}")))?;
        (step, stats) = goalstats::judge(g.maximize, g.min_diff, &runs, &g.best_runs, g.noise_ss, g.noise_df, false);
        if step == Step::Keep {
            push_run(s, g, &mut runs).await.map_err(|e| Bad::Eval(format!("재측정을 하지 못했습니다: {e}")))?;
            if goalstats::all_same(&runs) {
                why = "결과가 매번 같음: 최고값보다 좋고, 다시 재도 같은 값".into();
            } else {
                // The results move after all: judge with the noise rule.
                step = Step::More;
            }
        } else if stats.gain > 0.0 {
            why = format!("결과가 매번 같음: 좋아졌지만 의미 있는 최소 차이({})보다 작음", g.with_unit(g.min_diff));
        } else {
            why = "결과가 매번 같음: 최고값보다 좋지 않음".into();
        }
    }
    if step == Step::More {
        'looks: for (i, &look) in goalstats::LOOKS.iter().enumerate() {
            while runs.len() < look {
                if load(s).is_some_and(|g| g.over_time()) {
                    step = Step::Unsure;
                    why = format!("시간 예산에 닿아 {}번만 잼 → 채택하지 않음", runs.len());
                    break 'looks;
                }
                push_run(s, g, &mut runs).await.map_err(|e| Bad::Eval(format!("평가를 돌리지 못했습니다: {e}")))?;
            }
            (step, stats) = goalstats::judge(g.maximize, g.min_diff, &runs, &g.best_runs, g.noise_ss, g.noise_df, i + 1 == goalstats::LOOKS.len());
            if step != Step::More {
                break;
            }
        }
        if why.is_empty() {
            let n = runs.len();
            why = match step {
                Step::Keep => format!("{n}번 잰 평균이 최고값보다 확실히 좋음"),
                Step::NoGain if g.min_diff > 0.0 => format!("{n}번 잰 평균의 차이가 최소 의미 차이({})보다 작아 일찍 멈춤", g.with_unit(g.min_diff)),
                Step::NoGain => format!("{n}번 잰 평균이 최고값보다 좋지 않아 일찍 멈춤"),
                _ => format!("{n}번 쟀지만 차이가 잡음과 구별되지 않음 → 채택하지 않음"),
            };
        }
    }
    if runs.is_empty() {
        return Err(Bad::Other("시간 예산이 남지 않아 이번 회차를 재지 못했습니다".into()));
    }
    if stats.df == 0 && stats.sigma == 0.0 && stats.cand == 0.0 && stats.best == 0.0 {
        stats = goalstats::judge(g.maximize, g.min_diff, &runs, &g.best_runs, g.noise_ss, g.noise_df, true).1;
    }
    Ok(Judged { runs, step, stats, why, identical })
}

/// The review said no: the round is reverted, and its row says why.
fn reject_gain(end: &mut RoundEnd, review: Value) {
    let v = review["verdict"].as_str().unwrap_or("no_cause");
    end.keep = false;
    end.verdict = match v {
        "checkfail" => "checkfail",
        "limit" => "limit",
        "unphysical" => "unphysical",
        "score_only" => "scoreonly",
        "noreview" => "noreview",
        _ => "nocause",
    }
    .into();
    end.why = match v {
        "checkfail" | "limit" => review["why"].as_str().unwrap_or("").to_owned(),
        _ => format!("원인 검토: {} — {}", gr::verdict_word(v), review["why"].as_str().unwrap_or("")),
    };
    end.row["verdict"] = json!(end.verdict);
    end.row["review"] = review;
}

/// Keep or revert a measured round, record it, show it, and go on to its requests. True when the
/// loop may go on.
async fn conclude_round(state: &Arc<AppState>, s: &Arc<Session>, end: RoundEnd) -> bool {
    let Some(g) = load(s) else { return false };
    let RoundEnd { round, keep, verdict, why, runs, identical, files, after, exempt, request, request_error, measure_req, art_note, row, .. } = end.clone();
    let stats = goalstats::Stats { cand: end.cand, best: end.best, gain: end.gain, sigma: end.sigma, df: end.df, lo: end.lo, hi: end.hi };
    let measure_req: Option<Result<Value, String>> = measure_req.map(|m| match m.get("ok") {
        Some(v) => Ok(v.clone()),
        None => Err(m["err"].as_str().unwrap_or("").to_owned()),
    });
    if keep {
        // The new best's value comes from fresh runs, not from the runs that won.
        let mut fresh: Vec<f64> = end.fresh.clone();
        if !fresh.is_empty() {
            // Item 51: a candidate was confirmed with fresh runs already.
        } else if goalstats::all_same(&runs) && identical {
            fresh.push(runs[runs.len() - 1]);
        } else {
            while fresh.len() < goalstats::REMEASURE {
                match measure(s, &g).await {
                    Ok(v) => fresh.push(v),
                    Err(e) => {
                        fail(state, s, &format!("새 최고값을 다시 재지 못했습니다: {e}"), true).await;
                        return false;
                    }
                }
            }
        }
        let new_best = goalstats::mean(&fresh);
        let mean_c = stats.cand;
        let gain = stats.gain;
        modify(state, s, |g| {
            g.noise_ss += goalstats::sum_sq(&g.best_runs) + goalstats::sum_sq(&runs);
            g.noise_df += (g.best_runs.len().saturating_sub(1) + runs.len().saturating_sub(1)) as u64;
            g.best_runs = fresh.clone();
            g.best = Some(new_best);
            g.best_round = round;
            g.evaluated_round = round;
            g.best_commit = after.clone();
            g.trend.push((round, mean_c, new_best));
            g.note = format!("지난 {round}회차 변경을 채택했습니다 (평균 {}, {}번 측정, 개선 {}). 새 최고값은 다시 잰 {}입니다.", fmt_num(mean_c), runs.len(), fmt_num(gain), fmt_num(new_best));
        })
        .await;
    } else {
        let (sigma, _) = g.sigma_df(&runs);
        let undo: &[String] = if end.at_best { &[] } else { &files };
        let check = match revert(state, s, &g, &after, undo, &exempt, sigma).await {
            Ok(v) => v,
            Err(e) => {
                // Item 56: files that did not come back, or an evaluation that fails at the best
                // state (the environment), are tried again after 5, 15 and 30 minutes.
                let kind = match &e {
                    RevertErr::Files(_) => "revert",
                    RevertErr::Eval(_) => "eval",
                    RevertErr::Other(_) => "",
                };
                let msg = e.to_string();
                if !kind.is_empty() && retry::schedule_with(state, s, kind, &format!("r{round}"), &msg, serde_json::to_value(&end).unwrap_or_default()).await {
                    return false;
                }
                let value = if verdict == EVAL_FAIL { Value::Null } else { json!(stats.cand) };
                // Every candidate of the round is shown, so a candidate whose evaluation failed
                // is not hidden behind the failed revert.
                let candidates = if end.others.is_empty() {
                    Value::Null
                } else {
                    let mut all: Vec<Value> = end.others.clone();
                    all.push(row.clone());
                    all.sort_by(|a, b| a["cand"].as_str().unwrap_or("").cmp(b["cand"].as_str().unwrap_or("")));
                    json!(all)
                };
                card(state, s, "round", json!({ "round": round, "value": value, "runs": runs, "verdict": "revert_failed", "why": msg, "best": g.best, "bestRound": g.best_round, "files": files, "metric": g.metric, "unit": g.unit, "candidates": candidates })).await;
                fail(state, s, &msg, false).await;
                return false;
            }
        };
        retry::done(state, s, "eval").await;
        retry::done(state, s, "revert").await;
        if !exempt.is_empty() {
            // The best state now holds the analysis files too, so later reverts keep them.
            match snapshot(state, &g, "goal best with analysis files").await {
                Ok(c) => {
                    modify(state, s, |g| g.best_commit = c).await;
                }
                Err(e) => {
                    fail(state, s, &format!("파일 기록을 남기지 못했습니다: {e}"), false).await;
                    return false;
                }
            }
        }
        let kept = if exempt.is_empty() { String::new() } else { format!(" 실험 분석 파일({})은 남겼습니다.", exempt.join(", ")) };
        let mean_c = stats.cand;
        let why_note = why.clone();
        modify(state, s, |g| {
            g.noise_ss += goalstats::sum_sq(&runs);
            g.noise_df += runs.len().saturating_sub(1) as u64;
            // The revert check is a fresh run of the best state.
            g.best_runs.extend(check.iter().copied());
            g.best = Some(goalstats::mean(&g.best_runs));
            g.evaluated_round = round;
            if verdict == EVAL_FAIL {
                g.note = format!(
                    "지난 {round}회차 변경은 평가가 실패해 되돌렸습니다 ({why_note}). 파일은 최고값({}) 상태입니다.{kept} 회차를 끝내기 전에 평가 명령이 끝까지 돌아가고 지표 숫자를 출력하는지 확인하세요.",
                    opt_num(g.best)
                );
            } else {
                g.trend.push((round, mean_c, g.best.unwrap_or(mean_c)));
                g.note = format!(
                    "지난 {round}회차 변경은 되돌렸습니다 ({why_note}). 파일은 최고값({}) 상태입니다.{kept} 같은 변경을 다시 하지 마세요.",
                    opt_num(g.best)
                );
            }
        })
        .await;
    }
    // Item 51: every candidate of the round is recorded, in candidate order.
    let mut all: Vec<Value> = end.others.clone();
    all.push(row.clone());
    all.sort_by(|a, b| a["cand"].as_str().unwrap_or("").cmp(b["cand"].as_str().unwrap_or("")));
    let mut row = row;
    let mut stored_all: Vec<Value> = Vec::new();
    for r in all {
        let mine = r["cand"] == row["cand"] && r["verdict"] == row["verdict"];
        let stored = record_round(state, s, r).await;
        if mine {
            row = stored.clone();
        }
        stored_all.push(stored);
    }
    // Item 54: count the stall (nothing kept) or reset it, after the rows took their proposal set.
    // Item 4-43: a round whose every measured candidate scored within the minimum meaningful
    // difference of the best is flat (exactly the best when there is no minimum difference).
    let best_now = load(s).and_then(|g| g.best);
    let vals: Vec<f64> = stored_all.iter().chain(std::iter::once(&row)).filter_map(|r| r["value"].as_f64()).collect();
    let flat = !keep && verdict != EVAL_FAIL && best_now.is_some_and(|b| stall::flat_round(&vals, b, g.min_diff));
    modify(state, s, |g| stall::count(g, keep, flat)).await;
    // Thread 2026-12-17: one run record per round, for comparing runs without opening results.
    sim::write_manifest(state, s, &format!("r{round}"), round, &stored_all, &after).await;
    let candidates = if end.others.is_empty() { Value::Null } else { json!(stored_all) };
    let g = load(s).unwrap_or(g);
    let trend: Vec<&(u64, f64, f64)> = g.trend.iter().rev().take(60).collect::<Vec<_>>().into_iter().rev().collect();
    card(
        state,
        s,
        "round",
        json!({
            "round": round, "value": if verdict == EVAL_FAIL { Value::Null } else { json!(stats.cand) }, "runs": runs, "n": runs.len(), "verdict": verdict, "why": why,
            "incumbent": stats.best, "gain": stats.gain, "lo": stats.lo, "hi": stats.hi, "sigma": stats.sigma, "df": stats.df,
            "same": identical && goalstats::all_same(&runs),
            "best": g.best, "bestRound": g.best_round, "baseline": g.baseline, "minDiff": g.min_diff, "unit": g.unit,
            "files": files.iter().take(30).collect::<Vec<_>>(), "fileCount": files.len(), "metric": g.metric, "maxRounds": g.max_rounds, "kept": exempt, "artNote": art_note,
            "trend": trend, "journal": row, "candidates": candidates,
        }),
    )
    .await;
    match measure_req {
        Some(Ok(req)) => {
            if !measure_requested(state, s, round, req).await {
                return false;
            }
        }
        Some(Err(e)) => add_note(state, s, &format!("실측 요청 블록의 형식이 틀려 재지 않았습니다: {e}")).await,
        None => {}
    }
    if let Some(request) = request {
        // Item 55: the loop does not wait. The card stays; the person approves or turns it down
        // later, and a result comes into a later round message. A newer request replaces one not
        // yet answered; an approved one waiting for its result is kept.
        if g.experiment.as_ref().is_some_and(|e| e["state"] == "approved") {
            add_note(state, s, "실물 실험 요청은 남기지 않았다. 이미 승인된 실험이 결과를 기다린다. 그동안 시뮬레이션과 계산으로 할 수 있는 방향을 고른다.").await;
        } else {
            modify(state, s, |g| {
                g.experiment = Some(json!({ "round": round, "request": request, "state": "asked" }));
                g.note.push_str("\n실물 실험 요청은 카드로 남겼다. 사람이 나중에 승인하거나 거절한다. 그동안 시뮬레이션과 계산으로 할 수 있는 방향을 고른다.");
            })
            .await;
            card(state, s, "experiment", json!({ "round": round, "request": request, "auto": true })).await;
        }
    }
    if let Some(e) = request_error {
        modify(state, s, |g| g.note.push_str(&format!("\n실물 실험 요청 블록의 형식이 틀려 무시했습니다: {e}"))).await;
    }
    true
}

// ---------------------------------------------------------------------------------------------
// Round journal (item 48)

/// A journal row from the agent's answer and the round's changed files.
fn journal_row(answer: &str, round: u64, verdict: &str, files: &[String]) -> Value {
    let mut r = gj::parse(answer);
    r["round"] = json!(round);
    r["verdict"] = json!(verdict);
    r["files"] = json!(files.iter().take(10).collect::<Vec<_>>());
    r["fileCount"] = json!(files.len());
    r["noChange"] = json!(files.is_empty());
    if !r["extra"].is_array() {
        r["extra"] = json!([]);
    }
    r
}

/// Item 56: a row whose evaluation failed after the agent's changes: no value, the error in its
/// notes (the next round message shows it to the agent).
pub(super) fn eval_fail_row(row: &mut Value, err: &str, best: f64) {
    // Thread 2026-12-17: the solver's error lines go to the next round message in full.
    let (err, log) = sim::split_error(err);
    if !log.trim().is_empty() {
        row["evalLog"] = json!(log.trim_end());
    }
    row["verdict"] = json!(EVAL_FAIL);
    row["value"] = Value::Null;
    row["before"] = json!(best);
    row["gain"] = Value::Null;
    row["evalError"] = json!(cut_chars(err, 300));
    if !row["extra"].is_array() {
        row["extra"] = json!([]);
    }
    if let Some(a) = row["extra"].as_array_mut() {
        a.push(json!(format!("평가 실패: {}", cut_chars(err, 200))));
    }
}

/// Add a row. Its `result_note` is the agent's reading of the previous round, so it goes to that
/// row; a reverted round with the same parameter and no similar round named is marked; the
/// journal file is written again. Returns the row as stored.
async fn record_round(state: &AppState, s: &Session, mut row: Value) -> Value {
    let note = row["resultNote"].as_str().unwrap_or("").trim().to_owned();
    row["resultNote"] = json!("");
    if let Some(g) = load(s) {
        gj::check_similar(&g.journal, &mut row);
    }
    let round = row["round"].as_u64().unwrap_or(0);
    // Item 54: the proposal set the row followed.
    if let Some(n) = load(s).and_then(|g| g.proposal).and_then(|p| p["n"].as_u64()) {
        if !row["proposal"].as_str().unwrap_or("").is_empty() {
            row["proposalSet"] = json!(n);
        }
    }
    // Item 4-39: the model that ran the round (the loop can move to another model).
    if let Some(m) = retry::session_model(state, s).await {
        row["model"] = json!(m);
    }
    let stored = row.clone();
    if let Some(g) = modify(state, s, |g| {
        if !note.is_empty() {
            // The previous round's kept row (item 51: a round can have three rows), else its last.
            let prev_round = g.journal.iter().rev().filter_map(|r| r["round"].as_u64()).find(|r| *r < round);
            let idx = prev_round.and_then(|pr| {
                let same: Vec<usize> = (0..g.journal.len()).filter(|i| g.journal[*i]["round"].as_u64() == Some(pr)).collect();
                same.iter().copied().find(|i| g.journal[*i]["verdict"] == "keep").or(same.last().copied())
            });
            if let Some(prev) = idx.map(|i| &mut g.journal[i]) {
                if prev["resultNote"].as_str().unwrap_or("").is_empty() {
                    prev["resultNote"] = json!(note);
                }
            }
        }
        g.journal.push(row);
    })
    .await
    {
        write_journal(&g, "").await;
    }
    stored
}

/// A line labdesk adds to a recorded round (real measurement, calibration, real experiment).
async fn journal_extra(state: &AppState, s: &Session, round: u64, text: String) {
    let mut found = false;
    if let Some(g) = modify(state, s, |g| {
        if let Some(r) = g.journal.iter_mut().rev().find(|r| r["round"].as_u64() == Some(round)) {
            found = true;
            match r["extra"].as_array_mut() {
                Some(a) => a.push(json!(text)),
                None => r["extra"] = json!([text]),
            }
        }
    })
    .await
    {
        if found {
            write_journal(&g, "").await;
        }
    }
}

/// This goal's part of the journal file.
fn journal_section(g: &Goal, end: &str) -> String {
    let head = format!("지표 {} ({}) · 평가 `{}` · 기준값 {} · 목표 id {}", g.metric, g.direction(), g.eval, opt_num(g.baseline), g.id);
    gj::markdown(&g.id, &g.objective, &head, &g.journal, end)
}

fn journal_file(g: &Goal) -> String {
    Path::new(&g.dir).join(gj::FILE).to_string_lossy().into_owned()
}

/// Write this goal's part of the journal file (only labdesk writes it; file history skips it).
async fn write_journal(g: &Goal, end: &str) {
    if g.journal.is_empty() {
        return;
    }
    let path = journal_file(g);
    let section = journal_section(g, end);
    let old = tokio::fs::read_to_string(&path).await.unwrap_or_default();
    if let Err(e) = tokio::fs::write(&path, gj::merge_file(&old, &g.id, &section)).await {
        tracing::warn!("goal journal {path}: {e}");
    }
}

// ---------------------------------------------------------------------------------------------
// Cause review (item 49). The pure parts are in goalreview.rs.

/// The review model (cause review, proposals, problem review): the user's choice in settings,
/// else one family above the session's model.
async fn review_model(state: &AppState, s: &Session) -> Option<String> {
    review_choice(state, s).await.0
}

/// The review model and whether it is the automatic other-company reviewer (item 4-51).
async fn review_choice(state: &AppState, s: &Session) -> (Option<String>, bool) {
    if let Some(m) = state.roster_reviewer() {
        return (Some(m), false);
    }
    let raw = state.store.get_session(&s.id).await.ok().flatten().and_then(|r| r.model);
    let g = load(s);
    if !g.as_ref().is_some_and(|g| g.review_fallback) {
        // The work: the candidates' model, else the roster's worker, else the session's.
        let work = g.as_ref().map(|g| g.cand_model.clone()).filter(|m| !m.is_empty()).or_else(|| state.roster_worker()).or_else(|| raw.clone());
        if let Some(m) = state.other_company(work.as_deref()) {
            return (Some(m), true);
        }
    }
    (fallback_review_model(state, s, raw).await, false)
}

/// The review model before item 4-51: one family above the session's model.
async fn fallback_review_model(state: &AppState, s: &Session, raw: Option<String>) -> Option<String> {
    // Item 4-48: an agy session's Gemini model gives way to the default (reviews run on pi/OMP).
    let session = state.helper_model(raw);
    let models = state.active_models().unwrap_or_default();
    let mut newest = super::newest_by_family(&models);
    retry::without_blocked(load(s).as_ref(), &mut newest);
    let family = session.as_deref().and_then(super::model_family).map(|f| f.0);
    gr::pick_model(family, session.as_deref(), &newest)
}

/// Item 4-51: ask the review model. When the automatic other-company reviewer fails, this loop
/// falls back to the one-family-up Claude reviewer (one line in the chat) and asks again.
/// Returns the answer and the model that gave it.
pub(super) async fn review_ask(state: &Arc<AppState>, s: &Arc<Session>, kind: &'static str, prompt: &str) -> Result<(String, Option<String>), String> {
    let (model, auto) = review_choice(state, s).await;
    let dir = load(s).map(|g| g.dir).filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| s.cwd.clone());
    match super::review_answer(state, kind, s, &dir, model.as_deref(), prompt, None).await {
        Ok(t) => Ok((t, model)),
        Err(e) if auto => {
            modify(state, s, |g| g.review_fallback = true).await;
            let next = review_model(state, s).await;
            let name = |m: &Option<String>| m.clone().unwrap_or_else(|| "기본 모델".into());
            info(state, s, &format!("🔁 다른 회사 검토자 {} 실패 → 이 순환은 {}로 검토합니다", name(&model), name(&next))).await;
            tracing::warn!("goal review: automatic reviewer failed: {e:#}");
            super::review_answer(state, kind, s, &dir, next.as_deref(), prompt, None).await.map(|t| (t, next)).map_err(|e| format!("{e:#}"))
        }
        Err(e) => Err(format!("{e:#}")),
    }
}

/// Item 4-51: the pair judge: the roster's reviewer, else another company than the session's
/// model, else Opus (item 4-41).
async fn judge_model(state: &AppState, s: &Session) -> (String, bool) {
    if let Some(m) = state.roster_reviewer() {
        return (m, false);
    }
    let raw = state.store.get_session(&s.id).await.ok().flatten().and_then(|r| r.model);
    match state.other_company(raw.as_deref()) {
        Some(m) => (m, true),
        None => (goalab::JUDGE_MODEL.to_owned(), false),
    }
}

/// Ask the review model about a gain (`cause`: the agent's investigation, on the second look).
/// A malformed answer is asked once more. Returns {verdict, why, model, investigated}.
async fn cause_review(state: &Arc<AppState>, s: &Arc<Session>, g: &Goal, end: &RoundEnd, cause: Option<&str>) -> Result<Value, String> {
    // Item 4-43: code files first; the question says how many changed in all.
    let mut order: Vec<&String> = end.files.iter().collect();
    order.sort_by_key(|f| !is_code_file(f));
    let mut diffs: Vec<(String, String)> = Vec::new();
    if let Some(history) = state.history.clone() {
        for f in order.into_iter().take(8) {
            if let Ok((d, _)) = history.diff(Path::new(&g.dir), &g.best_commit, &end.after, f, 6000).await {
                diffs.push((f.clone(), d));
            }
        }
    }
    let (dir, locks, eval) = (g.dir.clone(), g.locks.clone(), g.eval.clone());
    let evals = tokio::task::spawn_blocking(move || gate_files(&dir, &locks, &eval)).await.unwrap_or_default();
    let meaning = score_meaning(g);
    let ev = gr::EvalInfo { eval: &g.eval, meaning: &meaning, files: &evals, changed: end.files.len() };
    // (the evaluation part has a smaller budget here: a candidate round can ask three reviews)
    let prompt = gr::prompt(&g.objective, &g.metric, g.direction(), &g.unit, end.best, end.cand, end.gain, &end.row, &diffs, cause, &ev);
    let mut last = String::from("검토 답의 형식이 틀렸습니다");
    for _ in 0..2 {
        match review_ask(state, s, "goal_review", &prompt).await {
            Ok((text, model)) => {
                if let Some((verdict, why)) = gr::parse(&text) {
                    return Ok(json!({ "verdict": verdict, "why": why, "model": model, "investigated": cause.is_some() }));
                }
                last = format!("검토 답의 형식이 틀렸습니다: {}", cut_chars(text.trim(), 200));
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// A source code file (by its extension), for ordering the cause review's diffs.
pub(super) fn is_code_file(path: &str) -> bool {
    const CODE_EXT: &[&str] = &["py", "m", "jl", "r", "js", "mjs", "cjs", "ts", "rs", "c", "cpp", "h", "hpp", "java", "go", "f90"];
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    CODE_EXT.contains(&ext.as_str())
}

/// What the score means: the approved draft's meaning and explanation ("" for a goal started
/// with its evaluation written out).
fn score_meaning(g: &Goal) -> String {
    let Some(p) = g.draft.as_ref().map(|d| &d["proposal"]) else { return String::new() };
    let mut parts: Vec<String> = Vec::new();
    if let Some(m) = p["meaning"].as_str().map(str::trim).filter(|m| !m.is_empty()) {
        parts.push(m.to_owned());
    }
    parts.extend(p["explain"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(|x| x.trim().to_owned()).filter(|x| !x.is_empty()));
    parts.join(" / ")
}

/// "No cause yet": the same round asks the agent to find it (files stay as they are).
async fn start_cause(state: &Arc<AppState>, s: &Arc<Session>, end: RoundEnd, review: Value) {
    let Some(g) = load(s) else { return };
    let id = format!("{GOAL_PREFIX}{}-{}-c{}", g.id, end.round, now_ms_u64());
    let text = gr::cause_message(&g.objective, end.round, &end.row, &end.files, end.best, end.cand, &g.metric, review["why"].as_str().unwrap_or(""), &journal_file(&g));
    let round = end.round;
    let saved = json!({ "end": end, "review": review });
    modify(state, s, |g| {
        g.cause = Some(saved);
        g.sent_id = id.clone();
        g.reason = "원인 조사 중".into();
    })
    .await;
    card(state, s, "cause", json!({ "round": round, "why": review["why"], "model": review["model"] })).await;
    match enqueue_message(state, s, &id, &text).await {
        Ok(r) if !r.duplicate => {}
        Ok(_) => fail(state, s, "원인 조사 메시지가 이미 보낸 것으로 처리되어 보내지 못했습니다", false).await,
        Err(e) => fail(state, s, &format!("원인 조사 메시지를 보내지 못했습니다: {e:#}"), false).await,
    }
}

/// The investigation turn ended: put back any file it changed, ask the review model again, and
/// keep or revert the round.
async fn cause_after(state: &Arc<AppState>, s: &Arc<Session>, client_id: &str, clean: bool, why: Option<String>, user_stop: bool) {
    let Some(g) = load(s) else { return };
    let Some(saved) = g.cause.clone() else { return };
    let mut end: RoundEnd = serde_json::from_value(saved["end"].clone()).unwrap_or_default();
    // Item 55: a failed investigation turn is tried again (the investigation stays saved).
    let failure = if clean { retry::provider_error(&final_answer(state, s, client_id).await) } else { Some(why.unwrap_or_else(|| "턴이 실패했거나 중간에 멈췄습니다".into())) };
    if let Some(why) = &failure {
        if !user_stop && retry::schedule(state, s, "cause", &format!("r{}", end.round), why).await {
            return;
        }
    }
    retry::done(state, s, "cause").await;
    modify(state, s, |g| {
        g.cause = None;
        g.reason.clear();
    })
    .await;
    if failure.is_some() {
        reject_gain(&mut end, json!({ "verdict": "no_cause", "why": "원인 조사 턴이 실패했거나 중간에 멈췄습니다", "model": saved["review"]["model"], "investigated": true }));
        if g.cands.is_some() {
            // Item 51: this candidate is dropped; the others wait for '/goal 계속'.
            if cand::drop_current(state, s, end).await {
                pause(state, s, "원인 조사 턴이 실패했거나 중간에 멈췄습니다. 이 후보는 채택하지 않았습니다. 계속하면 다음 후보를 검토합니다.", false).await;
            }
            return;
        }
        let go_on = conclude_round(state, s, end).await;
        if go_on {
            pause(state, s, "원인 조사 턴이 실패했거나 중간에 멈췄습니다. 이번 회차는 채택하지 않았습니다.", false).await;
        }
        return;
    }
    let answer = final_answer(state, s, client_id).await;
    // The investigation must not change the round's files: put back what it changed.
    let mut restored: Vec<String> = Vec::new();
    if let Some(history) = state.history.clone() {
        let dir = PathBuf::from(&g.dir);
        match snapshot(state, &g, &format!("goal cause check {}", end.round)).await {
            Ok(now) => {
                let changed: Vec<String> = history
                    .changes(&dir, &end.after, &now)
                    .await
                    .map(|c| c.into_iter().map(|c| c.path).collect())
                    .unwrap_or_default();
                if !changed.is_empty() {
                    if let Err(e) = history.restore(&dir, &end.after, &now, &changed, SNAPSHOT_TIMEOUT).await {
                        fail(state, s, &format!("원인 조사 턴에서 바뀐 파일을 되돌리지 못했습니다: {e:#}"), false).await;
                        return;
                    }
                    restored = changed;
                }
            }
            Err(e) => {
                fail(state, s, &format!("파일 기록을 남기지 못했습니다: {e}"), false).await;
                return;
            }
        }
    }
    let mut cause = gr::parse_cause(&answer);
    if !restored.is_empty() {
        cause["restored"] = json!(restored);
        if let Some(a) = end.row["extra"].as_array_mut() {
            a.push(json!(format!("원인 조사 턴에서 바뀐 파일을 되돌림: {}", restored.join(", "))));
        }
    }
    end.row["cause"] = cause.clone();
    let g = load(s).unwrap_or(g);
    let mut stop = None;
    match cause_review(state, s, &g, &end, Some(&gr::cause_text(&cause))).await {
        Ok(r) if r["verdict"] == "pass" => end.row["review"] = r,
        Ok(r) => reject_gain(&mut end, r),
        Err(e) => {
            // No verdict: the gain is not kept, and the loop stops so a person sees why.
            reject_gain(&mut end, json!({ "verdict": "no_cause", "why": format!("원인 검토를 받지 못했습니다: {e}"), "model": saved["review"]["model"], "investigated": true }));
            stop = Some(format!("원인 검토를 받지 못해 {}회차를 채택하지 않았습니다: {e}", end.round));
        }
    }
    let go_on = if g.cands.is_some() {
        // Item 51: kept → the round ends with it; not kept → the next candidate.
        if end.keep {
            cand::adopt(state, s, end).await
        } else if !cand::drop_current(state, s, end).await {
            false
        } else if stop.is_some() {
            true
        } else {
            cand::next(state, s).await
        }
    } else {
        conclude_round(state, s, end).await
    };
    if go_on {
        match stop {
            Some(why) => pause(state, s, &why, false).await,
            None => finish_or_next(state, s).await,
        }
    }
}

/// An investigation that never ended (a pause or an app restart): the gain is not kept.
/// Returns true when the loop may go on.
async fn cause_abort(state: &Arc<AppState>, s: &Arc<Session>, why: &str) -> bool {
    let Some(g) = load(s) else { return false };
    let Some(saved) = g.cause.clone() else { return true };
    let mut end: RoundEnd = serde_json::from_value(saved["end"].clone()).unwrap_or_default();
    modify(state, s, |g| g.cause = None).await;
    reject_gain(&mut end, json!({ "verdict": "no_cause", "why": why, "model": saved["review"]["model"], "investigated": true }));
    if g.cands.is_some() {
        return cand::drop_current(state, s, end).await && cand::next(state, s).await;
    }
    conclude_round(state, s, end).await
}

/// Put the goal folder back to the best snapshot, then prove it: no file differs from the best
/// (except `exempt`, kept on purpose), and one fresh run agrees with the best's runs (exactly
/// when results never moved, else within 4 noise widths). Returns that run.
/// When one run does not agree, two more are taken and their mean of three is judged (item 56:
/// a noisy evaluation passes here; a file outside the history does not). Returns the runs.
async fn revert(state: &Arc<AppState>, s: &Arc<Session>, g: &Goal, after: &str, files: &[String], exempt: &[String], sigma: f64) -> Result<Vec<f64>, RevertErr> {
    let history = state.history.clone().ok_or_else(|| RevertErr::Other("파일 기록이 꺼져 있습니다".into()))?;
    let dir = PathBuf::from(&g.dir);
    let mut paths: Vec<String> = files.iter().filter(|f| !exempt.contains(f)).cloned().collect();
    let mut base = after.to_owned();
    if !paths.is_empty() {
        // Item 56: from the folder as it is now, only the files that still differ from the best
        // (a retry finds some already back, and the history refuses files changed since `after`).
        let now = snapshot(state, g, "goal revert").await.map_err(RevertErr::Other)?;
        let differ: Vec<String> = history
            .changes(&dir, &g.best_commit, &now)
            .await
            .map_err(|e| RevertErr::Other(format!("되돌림을 확인하지 못했습니다: {e:#}")))?
            .into_iter()
            .map(|c| c.path)
            .collect();
        paths.retain(|p| differ.contains(p));
        base = now;
    }
    if !paths.is_empty() {
        history
            .restore(&dir, &g.best_commit, &base, &paths, SNAPSHOT_TIMEOUT)
            .await
            .map_err(|e| RevertErr::Files(format!("되돌리지 못했습니다: {e:#}")))?;
    }
    let check = snapshot(state, g, "goal revert check").await.map_err(RevertErr::Other)?;
    let left: Vec<String> = history
        .changes(&dir, &g.best_commit, &check)
        .await
        .map_err(|e| RevertErr::Other(format!("되돌림을 확인하지 못했습니다: {e:#}")))?
        .into_iter()
        .map(|c| c.path)
        .filter(|p| !exempt.contains(p))
        .collect();
    if !left.is_empty() {
        let names: Vec<String> = left.into_iter().take(10).collect();
        return Err(RevertErr::Files(format!("되돌린 뒤에도 최고값 상태와 다른 파일이 있습니다: {}", names.join(", "))));
    }
    let eval_err = |e: String| RevertErr::Eval(format!("되돌린 최고값 상태에서도 평가를 돌리지 못했습니다: {e}"));
    let mut runs = vec![measure(s, g).await.map_err(eval_err)?];
    if goalstats::consistent(runs[0], &g.best_runs, sigma) {
        return Ok(runs);
    }
    while runs.len() < 3 {
        runs.push(measure(s, g).await.map_err(eval_err)?);
    }
    let m = goalstats::mean(&runs);
    if !goalstats::consistent(m, &g.best_runs, sigma) {
        return Err(RevertErr::Other(format!(
            "되돌린 뒤 평가값이 최고값 {}와 맞지 않습니다 (3번 잰 값 {}, 평균 {}, 잡음 {}). 파일 기록 밖의 파일(.gitignore 대상, 5MB 초과)이 바뀌었거나, 평가가 크게 흔들릴 수 있습니다. 사람이 확인할 일입니다.",
            opt_num(g.best),
            runs.iter().map(|v| fmt_num(*v)).collect::<Vec<_>>().join(", "),
            fmt_num(m),
            fmt_num(sigma)
        )));
    }
    Ok(runs)
}

/// End on the target or a cap; otherwise send the next round.
async fn finish_or_next(state: &Arc<AppState>, s: &Arc<Session>) {
    let Some(g) = load(s) else { return };
    if g.status != "running" {
        return;
    }
    if g.target_reached() {
        finish(state, s, "done", "목표값에 도달했습니다").await;
        return;
    }
    if g.round >= g.max_rounds {
        finish(state, s, "done", "정한 횟수를 다 썼습니다").await;
        return;
    }
    if g.over_time() {
        finish(state, s, "done", "정한 시간을 다 썼습니다").await;
        return;
    }
    // Item 54: a stall brings new directions, or the problem review (the loop then waits).
    if !stall::check(state, s).await || load(s).is_none_or(|g| g.status != "running") {
        return;
    }
    if modify(state, s, |g| g.round += 1).await.is_none() {
        return;
    }
    send_round(state, s).await;
}

/// Send the round `g.round` (again, after a failed try: a new client id).
async fn send_round(state: &Arc<AppState>, s: &Arc<Session>) {
    let Some(g) = load(s) else { return };
    // Item 51: three candidates per round, except with an instrument (calibration rounds).
    if !inst_approved(&g) {
        cand::prepare_round(state, s).await;
    }
    let workers = cand::labdesk_workers(state, s).await;
    let Some(g) = modify(state, s, |g| g.workers = workers).await else { return };
    let text = round_message(&g);
    let base = format!("{GOAL_PREFIX}{}-{}", g.id, g.round);
    let id = if g.sent_round == g.round { format!("{base}-{}", now_ms_u64()) } else { base };
    modify(state, s, |g| {
        g.note.clear();
        g.next_note.clear();
        g.sent_id = id.clone();
        g.sent_round = g.round;
    })
    .await;
    match enqueue_message(state, s, &id, &text).await {
        Ok(r) if !r.duplicate => {}
        Ok(_) => fail(state, s, "다음 회차 메시지가 이미 보낸 것으로 처리되어 보내지 못했습니다", false).await,
        Err(e) => fail(state, s, &format!("다음 회차를 보내지 못했습니다: {e:#}"), false).await,
    }
}

pub(crate) fn round_message(g: &Goal) -> String {
    let mut t = format!("🎯 목표 순환 {}/{}회차\n목표: {}\n", g.round, g.max_rounds, g.objective);
    t.push_str(&format!("평가: {} (폴더 {}) · 지표 {} {}", g.eval, g.dir, g.metric, g.direction()));
    if let Some(target) = g.target {
        t.push_str(&format!(" · 목표값 {}", fmt_num(target)));
    }
    let u = if g.unit.is_empty() { String::new() } else { format!(" {}", g.unit) };
    t.push_str(&format!("\n지금 최고값: {}{u} ({}회차) · 기준값 {}{u}\n", opt_num(g.best), g.best_round, opt_num(g.baseline)));
    if !g.note.is_empty() {
        t.push_str(&format!("\n{}\n", g.note));
    }
    if !g.next_note.is_empty() {
        t.push_str(&format!("\n{}\n", g.next_note));
    }
    if inst_approved(g) {
        t.push_str(&measure_rules(g));
    }
    t.push_str(&sim::rules(&g.sim));
    if g.round > 1 {
        // The full rules went with round 1; later rounds carry a short reminder.
        t.push_str(&format!(
            "\n1회차 규칙대로 {}. 평가 파일({})은 고치지 않는다. 답 끝에 {} 블록을 둔다. \
             실물 실험이 꼭 필요할 때만 experiment-request 블록을 쓴다 (키: decision, prediction, interval, design, measure, cost_krw, analysis).\n",
            if g.cand_round != g.round { "개선안 하나를 골라 고친다" } else if g.workers { "가설 3개를 정한다" } else { "후보 3개를 만든다" },
            if g.locks.is_empty() { "평가 명령이 쓰는 파일".to_owned() } else { g.lock_names().join(", ") },
            if g.cand_round == g.round && g.workers { "candidates (journal은 일꾼이 쓴다)" } else { "journal" }
        ));
        if g.cand_round == g.round {
            t.push_str(&cand::rules(g));
        }
        t.push_str(&stall::rules(g));
        if code_mode() && !g.workers {
            t.push_str(CODE_RULES);
        }
        t.push_str(&gj::message(&g.journal, g.round, &journal_file(g), g.journal_prior));
        return t;
    }
    if g.cand_round == g.round && g.workers {
        t.push_str("\n이번 회차에 할 일:\n1. 아래 후보 규칙대로 가설 3개를 정한다 (파일은 고치지 않는다. 후보는 일꾼이 만든다).\n");
    } else if g.cand_round == g.round {
        t.push_str("\n이번 회차에 할 일:\n1. 아래 후보 규칙대로 후보 3개를 만든다 (목표 폴더는 직접 고치지 않는다).\n");
    } else {
        t.push_str("\n이번 회차에 할 일:\n1. 개선안 하나를 골라 목표 폴더의 파일을 고친다.\n");
    }
    if g.locks.is_empty() {
        t.push_str("2. 평가 명령이 쓰는 파일은 고치지 않는다.\n");
    } else {
        t.push_str(&format!("2. 평가 파일({})은 고치지 않는다. 고치면 순환이 멈춘다.\n", g.lock_names().join(", ")));
    }
    t.push_str(if g.cand_round == g.round && g.workers {
        "3. 일꾼이 끝나면 labdesk가 평가를 직접 돌린다. 그 결과로 채택하거나 되돌린다.\n\
         4. 답 끝에 candidates 블록을 둔다. journal 블록은 일꾼이 아래 일지 규칙대로 쓴다.\n"
    } else {
        "3. 턴이 끝나면 labdesk가 평가를 직접 돌린다. 그 결과로 채택하거나 되돌린다. 결과가 흔들리면 여러 번 돌려 판단한다. 확인용으로 네가 직접 돌려 봐도 된다.\n\
         4. 답 끝에 아래 일지 규칙대로 journal 블록을 둔다.\n"
    });
    t.push_str(
        "시뮬레이션과 계산은 승인 없이 바로 한다.\n\
         실물 실험이 꼭 필요할 때만 답 끝에 experiment-request 코드 블록 하나를 둔다. 내용은 JSON 객체 하나다. 키:\n\
         - decision: 이 실험으로 정할 것\n\
         - prediction: 예상 측정값 (숫자)\n\
         - interval: 예상 범위 [낮음, 높음]\n\
         - design: 조건과 반복 수\n\
         - measure: 측정 방법\n\
         - cost_krw: 예상 비용 (원)\n\
         - analysis: 결과 파일을 분석해 측정값을 출력하는 명령. 결과 파일 경로 자리에 {file}을 쓴다.\n\
         사람이 승인하고 결과 파일을 올리면 labdesk가 analysis 명령으로 분석한다. 그 결과는 다음 회차에 알려 준다.\n",
    );
    if g.cand_round == g.round {
        t.push_str(&cand::rules(g));
    }
    t.push_str(&stall::rules(g));
    if code_mode() && !g.workers {
        t.push_str(CODE_RULES);
    }
    t.push_str(&gj::message(&g.journal, g.round, &journal_file(g), g.journal_prior));
    t
}

/// Fewer tool calls in goal rounds (candidate 3, "code mode"): independent calls go together in
/// one response, and read batches go into one eval cell that calls the session tools. Writes and
/// judgments stay direct calls.
const CODE_RULES: &str = "\n도구 호출 줄이기 (사용량을 줄인다):\n\
     1. 서로 기다릴 필요가 없는 도구 호출은 한 응답에서 함께 부른다.\n\
     2. 읽기 묶음은 eval 코드 하나로 묶는다. 예: 여러 파일 읽기, 검색, 지표 모으기. eval 안에서 `await tool.<이름>(인자)`로 도구를 부른다. 서로 기다릴 필요가 없으면 `Promise.all`로 함께 돌린다.\n\
     3. 파일 쓰기, 고치기, 판정은 지금처럼 도구를 직접 부른다.\n\
     4. 하위 에이전트에게 일을 맡길 때 이 규칙도 함께 전한다.\n";

/// The code-mode rules are on unless `LABDESK_GOAL_CODEMODE=off` (a comparison switch for dev
/// servers, not a setting).
fn code_mode() -> bool {
    !std::env::var("LABDESK_GOAL_CODEMODE").is_ok_and(|v| v.eq_ignore_ascii_case("off"))
}

// ---------------------------------------------------------------------------------------------
// Real experiments

/// Files a command line names (they look like paths with an extension) that do not exist.
fn missing_command_files(cmdline: &str, dir: &Path) -> Vec<String> {
    split_args(cmdline)
        .into_iter()
        .filter(|t| !t.contains("{file}") && !t.starts_with('-') && !t.contains(['(', '=', '\'', '"']))
        .filter(|t| Path::new(t).extension().is_some_and(|e| e.to_string_lossy().chars().all(|c| c.is_ascii_alphanumeric()) && !e.is_empty()))
        .filter(|t| t.parse::<f64>().is_err() && !resolve(dir, t).exists())
        .collect()
}

async fn approve_experiment(state: &Arc<AppState>, s: &Arc<Session>, round: Option<u64>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    let exp = g.experiment.clone().filter(|e| e["state"] == "asked").ok_or("승인을 기다리는 실험 요청이 없습니다")?;
    if round.is_some() && exp["round"].as_u64() != round {
        return Err("이 카드의 실험 요청은 지금 기다리는 요청이 아닙니다".into());
    }
    let analysis = exp["request"]["analysis"].as_str().unwrap_or("").to_owned();
    let missing = missing_command_files(&analysis, Path::new(&g.dir));
    if !missing.is_empty() {
        return Err(format!("분석 명령의 파일이 없습니다: {}. 거절하거나 '/goal 끝'을 고르세요.", missing.join(", ")));
    }
    // The analysis script is locked like the evaluation: it must not change after approval.
    let files = command_files(&analysis, Path::new(&g.dir));
    let locks = hash_all(&files).await?;
    let names: Vec<String> = locks.keys().map(|p| shown_path(p, &g.dir)).collect();
    modify(state, s, |g| {
        if let Some(e) = g.experiment.as_mut() {
            e["state"] = json!("approved");
            e["locks"] = json!(locks);
        }
        if g.status == "waiting" {
            g.reason = "실물 실험 결과 파일 대기".into();
        }
    })
    .await;
    card(state, s, "experiment_approved", json!({ "round": exp["round"], "analysis": analysis, "locks": names })).await;
    Ok(())
}

async fn reject_experiment(state: &Arc<AppState>, s: &Arc<Session>, round: Option<u64>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    if !g.experiment.as_ref().is_some_and(|e| e["state"] == "asked") {
        return Err("거절할 실험 요청이 없습니다".into());
    }
    let was_waiting = g.status == "waiting";
    if round.is_some() && g.experiment.as_ref().and_then(|e| e["round"].as_u64()) != round {
        return Err("이 카드의 실험 요청은 지금 기다리는 요청이 아닙니다".into());
    }
    modify(state, s, |g| {
        g.experiment = None;
        if was_waiting {
            run_again(g);
        }
        g.next_note.push_str("\n실물 실험 요청을 사람이 거절했다. 시뮬레이션이나 계산으로 할 수 있는 방법을 고른다.");
    })
    .await;
    info(state, s, "🧪 실물 실험 요청을 거절했습니다.").await;
    if was_waiting {
        finish_or_next(state, s).await;
    }
    Ok(())
}

/// A real experiment's value typed in (no analysis command).
async fn experiment_value(state: &Arc<AppState>, s: &Arc<Session>, actual: f64) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    let exp = g.experiment.clone().filter(|e| e["state"] == "approved").ok_or("결과를 기다리는 승인된 실험이 없습니다")?;
    experiment_done(state, s, &exp, actual, "직접 입력").await;
    Ok(())
}

async fn experiment_result(state: &Arc<AppState>, s: &Arc<Session>, path: &str) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    let exp = g.experiment.clone().filter(|e| e["state"] == "approved").ok_or("결과를 기다리는 승인된 실험이 없습니다")?;
    let file = [resolve(&s.cwd, path), resolve(Path::new(&g.dir), path)].into_iter().find(|p| p.is_file()).ok_or_else(|| format!("결과 파일이 없습니다: {path}"))?;
    let file = canonical(&file).unwrap_or(file);
    let locks: BTreeMap<String, String> = serde_json::from_value(exp["locks"].clone()).unwrap_or_default();
    let changed = changed_locks(&locks).await;
    if !changed.is_empty() {
        let names: Vec<String> = changed.iter().map(|p| shown_path(p, &g.dir)).collect();
        return Err(format!("승인 뒤 분석 스크립트가 바뀌었습니다: {}. 실험을 다시 승인하거나 /goal 끝을 고르세요.", names.join(", ")));
    }
    let req = &exp["request"];
    let analysis = req["analysis"].as_str().unwrap_or("");
    let cmdline = fill_slot(analysis, "file", &file.to_string_lossy());
    let out = run_command(s, &cmdline, Path::new(&g.dir), g.eval_minutes).await.map_err(|e| format!("분석 명령이 실패했습니다: {e}"))?;
    let actual = parse_metric(&out, &[g.metric.as_str(), "result", "value", "actual"]).ok_or("분석 출력에서 측정값을 찾지 못했습니다 (마지막 줄에 숫자나 result=값)")?;
    let shown = shown_path(&file.to_string_lossy(), &s.cwd.to_string_lossy());
    experiment_done(state, s, &exp, actual, &shown).await;
    Ok(())
}

async fn experiment_done(state: &Arc<AppState>, s: &Arc<Session>, exp: &Value, actual: f64, shown: &str) {
    let req = &exp["request"];
    let prediction = req["prediction"].as_f64();
    let interval = req["interval"].as_array().and_then(|a| Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?)));
    let inside = interval.map(|(lo, hi)| lo <= actual && actual <= hi);
    card(
        state,
        s,
        "experiment_result",
        json!({ "round": exp["round"], "file": shown, "decision": req["decision"], "prediction": prediction, "interval": req["interval"], "actual": actual, "inside": inside }),
    )
    .await;
    let range = interval.map(|(lo, hi)| format!(" (예상 범위 {}~{})", fmt_num(lo), fmt_num(hi))).unwrap_or_default();
    let verdict = match inside {
        Some(true) => "예상 범위 안입니다.",
        Some(false) => "예상 범위 밖입니다. 가정을 다시 보세요.",
        None => "",
    };
    if let Some(r) = exp["round"].as_u64() {
        let place = match inside {
            Some(true) => " (범위 안)",
            Some(false) => " (범위 밖)",
            None => "",
        };
        journal_extra(state, s, r, format!("실물 실험: 예측 {}, 실제 {}{place}", opt_num(prediction), fmt_num(actual))).await;
    }
    let was_waiting = load(s).is_some_and(|g| g.status == "waiting");
    modify(state, s, |g| {
        g.experiment = None;
        if was_waiting {
            run_again(g);
        }
        g.next_note.push_str(&format!(
            "\n실물 실험 결과 (정할 것: {}): 예측 {}{range}, 실제 {}. {verdict} 이 결과를 반영해 다음 개선안을 고르세요.",
            req["decision"].as_str().unwrap_or(""),
            opt_num(prediction),
            fmt_num(actual)
        ));
    })
    .await;
    if was_waiting {
        finish_or_next(state, s).await;
    }
}

// ---------------------------------------------------------------------------------------------
// Instruments (item 47). The rules are in goalmeasure.rs.

fn inst_dir(g: &Goal) -> PathBuf {
    Path::new(&g.dir).join(gm::INSTRUMENT_DIR)
}

fn inst_approved(g: &Goal) -> bool {
    g.instrument.as_ref().is_some_and(|i| i["state"] == "approved")
}

async fn add_note(state: &AppState, s: &Session, text: &str) {
    modify(state, s, |g| g.note.push_str(&format!("\n{text}"))).await;
}

fn tail_chars(t: &str, n: usize) -> String {
    let count = t.chars().count();
    if count <= n { t.to_owned() } else { format!("…{}", t.chars().skip(count - n).collect::<String>()) }
}

/// One hash over every file of the instrument folder (relative paths and contents).
async fn folder_hash(dir: &Path) -> Result<String, String> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<String, String> {
        if !dir.is_dir() {
            return Err(format!("기구 폴더가 없습니다: {}", dir.display()));
        }
        let mut files = Vec::new();
        let mut stack = vec![dir.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).map_err(|e| format!("{}: {e}", d.display()))?.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.is_file() {
                    files.push(p);
                }
                if files.len() > 500 {
                    return Err("기구 폴더에 파일이 너무 많습니다 (500개까지)".into());
                }
            }
        }
        files.sort();
        let mut h = Sha256::new();
        for f in &files {
            let rel = f.strip_prefix(&dir).unwrap_or(f).to_string_lossy().replace('\\', "/");
            if std::fs::metadata(f).map(|m| m.len()).unwrap_or(u64::MAX) > LOCK_MAX_BYTES {
                return Err(format!("기구 폴더의 파일이 너무 큽니다: {rel}"));
            }
            let bytes = std::fs::read(f).map_err(|e| format!("{}: {e}", f.display()))?;
            h.update(rel.as_bytes());
            h.update([0u8]);
            h.update(Sha256::digest(&bytes));
        }
        Ok(format!("{:x}", h.finalize()))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The safe-off command, run even after a stop (its own cancel flag) with a short time limit.
async fn run_off(g: &Goal) -> Result<String, String> {
    let off = g.instrument.as_ref().and_then(|i| i["proposal"]["offCmd"].as_str()).unwrap_or("").to_owned();
    if off.is_empty() {
        return Err("안전 끄기 명령이 없습니다".into());
    }
    let dir = inst_dir(g);
    let cmdline = fill_slot(&off, "dir", &dir.to_string_lossy());
    #[cfg(windows)]
    let mut cmd = {
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/d", "/s", "/c"]).raw_arg(format!("\"{cmdline}\""));
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(&cmdline);
        c
    };
    cmd.current_dir(&dir).env("PYTHONIOENCODING", "utf-8").env("PYTHONUTF8", "1");
    let (keep, rx) = tokio::sync::watch::channel(false);
    let r = crate::film::run(cmd, Duration::from_secs(60), rx, |_| {}).await.map_err(|e| format!("{e:#}"));
    drop(keep);
    r
}

/// Turn the instrument's output off. True when the off command worked.
async fn safe_off(state: &Arc<AppState>, s: &Arc<Session>) -> bool {
    let Some(g) = load(s) else { return false };
    match run_off(&g).await {
        Ok(_) => {
            modify(state, s, |g| g.output_on = false).await;
            true
        }
        Err(e) => {
            info(state, s, &format!("🧯 안전 끄기 명령이 실패했습니다: {e}. 기구를 직접 확인하세요.")).await;
            false
        }
    }
}

/// After the baseline: an instrument named at the start is drafted before round 1.
async fn next_after_baseline(state: &Arc<AppState>, s: &Arc<Session>) {
    if load(s).is_some_and(|g| g.instrument.as_ref().is_some_and(|i| i["state"] == "pending")) {
        send_instrument_draft(state, s, None).await;
    } else {
        finish_or_next(state, s).await;
    }
}

async fn instrument_start(state: &Arc<AppState>, s: &Arc<Session>, text: &str) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    if !g.active() {
        return Err("끝난 목표입니다".into());
    }
    if g.status == "running" {
        return Err("목표 순환이 도는 중입니다. 먼저 '/goal 멈춤'으로 멈춘 뒤 기구를 연결하세요.".into());
    }
    if g.drafting() {
        return Err("평가 초안을 먼저 승인하세요".into());
    }
    if g.output_on {
        return Err("지난 실측의 안전 끄기가 끝나지 않았습니다. 기구를 확인하세요.".into());
    }
    modify(state, s, |g| {
        g.instrument = Some(json!({ "state": "pending", "request": text }));
        g.meas_wait = None;
    })
    .await;
    send_instrument_draft(state, s, None).await;
    Ok(())
}

async fn send_instrument_draft(state: &Arc<AppState>, s: &Arc<Session>, note: Option<&str>) {
    let Some(g) = modify(state, s, |g| {
        g.inst_attempt += 1;
        let request = g.instrument.as_ref().and_then(|i| i["request"].as_str()).unwrap_or("").to_owned();
        g.instrument = Some(json!({ "state": "drafting", "attempt": g.inst_attempt, "request": request }));
        g.phase = "instrument".into();
        run_again(g);
        g.reason = "실험 기구 연결 초안 만드는 중".into();
    })
    .await
    else {
        return;
    };
    let id = format!("{GOAL_PREFIX}{}-i{}", g.id, g.inst_attempt);
    let text = instrument_message(&g, note);
    modify(state, s, |g| g.sent_id = id.clone()).await;
    match enqueue_message(state, s, &id, &text).await {
        Ok(r) if !r.duplicate => {}
        Ok(_) => fail(state, s, "기구 초안 요청이 이미 보낸 것으로 처리되어 보내지 못했습니다", false).await,
        Err(e) => fail(state, s, &format!("기구 초안 요청을 보내지 못했습니다: {e:#}"), false).await,
    }
}

pub(crate) fn instrument_message(g: &Goal, note: Option<&str>) -> String {
    let request = g.instrument.as_ref().and_then(|i| i["request"].as_str()).unwrap_or("");
    let folder = inst_dir(g).display().to_string();
    let mut t = format!(
        "🎯 목표 순환: 실험 기구 연결 ({}번째 초안)\n기구: {request}\n목표: {}\n목표 폴더: {}\n기구 폴더: {}\n",
        g.inst_attempt,
        g.objective,
        g.dir,
        folder
    );
    if let Some(n) = note.filter(|n| !n.trim().is_empty()) {
        t.push_str(&format!("\n사용자 의견: {}\n", n.trim()));
    }
    t.push_str(&format!(
        "\n할 일 (아직 실측은 하지 않는다. 기구의 상태를 바꾸는 명령은 이 턴에서 보내지 않는다):\n\
         1. 이 기구의 설명서를 찾아 읽는다. 제조사 공식 자료를 먼저 쓴다. 필요하면 제조사 공식 사이트의 드라이버만 설치한다.\n\
         2. 스크립트는 모두 기구 폴더({folder}) 안에 만든다. 세 명령은 이 폴더에서 실행된다 (예: node probe.js). 승인하면 이 폴더 전체가 잠긴다. 바꾸면 승인이 풀린다.\n\
         3. probe_cmd: 기구 이름(예: *IDN?)과 지금 설정만 읽는다. 출력, 이동, 가열처럼 상태를 바꾸는 명령은 쓰지 않는다.\n\
         4. measure_cmd: 설정값마다 {{이름}} 자리를 둔다 (labdesk가 승인한 한계 안의 숫자를 넣는다). 설정하고, 재고, 출력을 끈다. \
         출력은 `value=측정값` 한 줄과, 읽는 값(readings)마다 `read.이름=값` 한 줄이다. 예상 밖의 값이 나오면 스스로도 출력을 끄고 실패 코드로 끝낸다.\n\
         5. off_cmd: 출력을 끄고 안전 상태로 둔다. 여러 번 불러도 안전해야 한다. labdesk는 실측 뒤와 모든 실패 때 이 명령을 부른다.\n\
         SCPI 기구에서 ?로 끝나지 않는 설정 명령은 대개 답을 보내지 않는다. 설정 명령 뒤에 답을 기다리지 말고, 필요하면 *OPC?나 SYST:ERR? 같은 질의로 확인한다.\n\
         6. 한계: params(설정값)와 readings(읽는 값)마다 name, unit, kind(voltage, current, power, temperature, frequency, time, position, speed, other), \
         manual(설명서의 [최소, 최대]), rating(측정 대상의 정격 [최소, 최대], 아는 경우), source(설명서 쪽수나 절)를 적는다. \
         labdesk는 두 범위가 겹치는 곳의 {}%만 허용한다. readings에는 기구나 측정 대상을 지키려고 감시할 값(예: 출력 전류)만 넣는다. 재려는 값(value) 자체는 넣지 않는다.\n\
         숫자 키(accuracy, manual, rating)는 JSON 숫자로 쓴다. params와 readings는 배열이다. 예: \"params\": [{{\"name\": \"voltage\", \"unit\": \"V\", \"kind\": \"voltage\", \"manual\": [0, 30], \"rating\": [0, 12], \"source\": \"p.3\"}}]. name은 measure_cmd의 {{voltage}} 자리 이름과 같다.\n\
         7. 통신이 끊겼을 때 기구가 어떻게 되는지 설명서에서 찾는다 (comm_loss, comm_loss_source에 쪽수). 못 찾으면 comm_loss_source는 빈 글자로 둔다. 그러면 실측마다 사람이 승인한다.\n\
         8. risk(low, medium, high)와 이유(risk_why)를 정한다. high면 밤(22시~7시)에는 자동으로 재지 않는다.\n\
         9. accuracy: value의 기구 사양 오차 반폭 (value와 같은 단위)과 그 쪽수(accuracy_source). 모르면 0.\n\
         승인 뒤에도 측정과 끄기 스크립트를 직접 실행하지 않는다. 실측은 labdesk가 한다.\n\
         답 끝에 코드 블록 하나를 둔다. 블록 언어 이름은 instrument-proposal, 내용은 JSON 객체 하나다. \
         키는 model, connection, manual(설명서 위치), driver(설치한 드라이버, 없으면 빈 글자), probe_cmd, measure_cmd, off_cmd, params, readings, accuracy, risk, risk_why, comm_loss, comm_loss_source, budget(선택: 실측 횟수 제안)이다. \
         labdesk가 probe_cmd만 먼저 돌려 연결을 확인하고, 사용자가 한계를 승인한다.",
        (gm::SAFETY * 100.0) as u32
    ));
    t
}

/// The answer to an instrument draft: check the block, then the read-only probe.
async fn after_instrument(state: &Arc<AppState>, s: &Arc<Session>, client_id: &str, clean: bool) {
    if !clean {
        pause(state, s, "기구 초안 턴이 실패했거나 중간에 멈췄습니다. '계속'을 누르면 다시 요청합니다.", false).await;
        return;
    }
    let answer = final_answer(state, s, client_id).await;
    let proposal = match fenced_block(&answer, "instrument-proposal").map(|r| r.and_then(|b| gm::check_proposal(&b))) {
        Some(Ok(p)) => p,
        Some(Err(e)) => {
            pause(state, s, &format!("기구 초안의 형식이 틀렸습니다: {e}. '계속'을 누르면 다시 요청합니다."), false).await;
            return;
        }
        None => {
            pause(state, s, "답에 기구 초안 블록(instrument-proposal)이 없습니다. '계속'을 누르면 다시 요청합니다.", false).await;
            return;
        }
    };
    let Some(g) = load(s) else { return };
    // Instrument commands run in the instrument folder.
    let idir = canonical(&inst_dir(&g)).unwrap_or_else(|| inst_dir(&g));
    let mut bad: Vec<String> = Vec::new();
    for (k, name) in [("probeCmd", "probe_cmd"), ("measureCmd", "measure_cmd"), ("offCmd", "off_cmd")] {
        let c = proposal[k].as_str().unwrap_or("");
        bad.extend(missing_command_files(c, &idir));
        if !command_files(c, &idir).iter().any(|f| f.starts_with(&idir)) {
            bad.push(format!("{name}이 기구 폴더의 스크립트를 부르지 않습니다"));
        }
    }
    if !bad.is_empty() {
        pause(state, s, &format!("기구 초안 명령에 문제가 있습니다: {}. '계속'을 누르면 다시 요청합니다.", bad.join(", ")), false).await;
        return;
    }
    modify(state, s, |g| {
        if let Some(i) = g.instrument.as_mut() {
            i["state"] = json!("asked");
            i["proposal"] = proposal.clone();
        }
        g.status = "waiting".into();
        g.reason = "기구 연결 확인 대기".into();
        mark_paused(g);
    })
    .await;
    let allow = state.project_settings_for(&s.cwd).get("approval").and_then(|a| a.as_str()) == Some("allow");
    if allow {
        if let Err(e) = run_probe(state, s).await {
            info(state, s, &format!("🔌 {e}")).await;
        }
    } else {
        card(state, s, "instrument", instrument_body(&load(s).unwrap_or_default(), json!({ "needRun": true }))).await;
    }
    notify(state, s, NotifyKind::Goal);
}

fn instrument_body(g: &Goal, extra: Value) -> Value {
    let i = g.instrument.clone().unwrap_or_default();
    let p = &i["proposal"];
    let (unattended, why) = gm::unattended(p);
    let budget = if g.meas_budget > 0 { g.meas_budget } else { p["budget"].as_u64().unwrap_or(gm::DEFAULT_BUDGET) };
    let mut b = json!({
        "attempt": i["attempt"], "proposal": p, "check": i["check"], "unattended": unattended, "attendedWhy": why,
        "nightOk": p["risk"] != "high", "budget": budget, "safety": gm::SAFETY, "folder": gm::INSTRUMENT_DIR,
    });
    if let (Some(o), Some(e)) = (b.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            o.insert(k.clone(), v.clone());
        }
    }
    b
}

/// Run the read-only probe and lock what was checked (the folder hash).
async fn run_probe(state: &Arc<AppState>, s: &Arc<Session>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    let inst = g.instrument.clone().filter(|i| ["asked", "probed", "changed"].contains(&i["state"].as_str().unwrap_or(""))).ok_or("확인할 기구 초안이 없습니다")?;
    let hash = folder_hash(&inst_dir(&g)).await?;
    let probe = inst["proposal"]["probeCmd"].as_str().unwrap_or("").to_owned();
    let result = run_command(s, &probe, &inst_dir(&g), 2).await;
    let ok = result.is_ok();
    let check = match &result {
        Ok(out) => json!({ "ok": true, "out": tail_chars(out.trim(), 1500) }),
        Err(e) => json!({ "ok": false, "error": cut_chars(e, 1500) }),
    };
    let g = modify(state, s, |g| {
        if let Some(i) = g.instrument.as_mut() {
            i["state"] = json!(if ok { "probed" } else { "asked" });
            i["check"] = check.clone();
            i["folderHash"] = json!(hash);
        }
    })
    .await
    .ok_or("목표가 없습니다")?;
    card(state, s, "instrument", instrument_body(&g, json!({}))).await;
    Ok(())
}

fn same_attempt(asked: Option<u64>, g: &Goal) -> Result<(), String> {
    match asked {
        Some(n) if n != g.inst_attempt => Err("이 카드는 지금 기다리는 기구 초안이 아닙니다".into()),
        _ => Ok(()),
    }
}

async fn instrument_check(state: &Arc<AppState>, s: &Arc<Session>, n: Option<u64>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    same_attempt(n, &g)?;
    if g.status == "running" {
        return Err("목표 순환이 도는 중입니다. 먼저 멈추세요.".into());
    }
    run_probe(state, s).await
}

async fn instrument_approve(state: &Arc<AppState>, s: &Arc<Session>, n: Option<u64>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    same_attempt(n, &g)?;
    let inst = g.instrument.clone().filter(|i| i["state"] == "probed").ok_or("읽기 확인을 통과한 기구 초안이 없습니다. 먼저 확인을 실행하세요.")?;
    let tripped = inst["tripped"] == true;
    if folder_hash(&inst_dir(&g)).await.ok().as_deref() != inst["folderHash"].as_str() {
        return Err("확인한 뒤 기구 폴더가 바뀌었습니다. 확인을 다시 실행하세요.".into());
    }
    let budget = if g.meas_budget > 0 { g.meas_budget } else { inst["proposal"]["budget"].as_u64().unwrap_or(gm::DEFAULT_BUDGET) };
    let g = modify(state, s, |g| {
        if let Some(i) = g.instrument.as_mut() {
            i["state"] = json!("approved");
            i["armed"] = json!(false);
            i["tripped"] = json!(tripped);
        }
        g.meas_budget = budget;
        g.phase = "loop".into();
        run_again(g);
    })
    .await
    .ok_or("목표가 없습니다")?;
    let p = &inst["proposal"];
    let lims: Vec<String> = p["params"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(p["readings"].as_array().into_iter().flatten())
        .map(|l| format!("{} [{}, {}] {}", l["name"].as_str().unwrap_or(""), gm::plain(l["safe"][0].as_f64().unwrap_or(0.0)), gm::plain(l["safe"][1].as_f64().unwrap_or(0.0)), l["unit"].as_str().unwrap_or("")))
        .collect();
    info(state, s, &format!("🔌 기구 연결을 승인했습니다 ({}). 한계: {}. 실측 예산 {}회. 첫 실측 때 한 번 더 승인을 받습니다.", p["model"].as_str().unwrap_or(""), lims.join(", "), g.meas_budget)).await;
    continue_loop(state, s).await;
    Ok(())
}

async fn instrument_fix(state: &Arc<AppState>, s: &Arc<Session>, n: Option<u64>, note: &str) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    same_attempt(n, &g)?;
    if !g.active() {
        return Err("끝난 목표입니다".into());
    }
    if !g.instrument.as_ref().is_some_and(|i| ["asked", "probed", "changed", "approved"].contains(&i["state"].as_str().unwrap_or(""))) {
        return Err("고칠 기구 초안이 없습니다".into());
    }
    if g.status == "running" {
        return Err("목표 순환이 도는 중입니다. 먼저 멈추세요.".into());
    }
    if g.output_on {
        return Err("지난 실측의 안전 끄기가 끝나지 않았습니다. 기구를 확인하세요.".into());
    }
    // The fix needs a new probe and a new approval; the trip flag stays until cleared by hand.
    let tripped = g.instrument.as_ref().is_some_and(|i| i["tripped"] == true);
    send_instrument_draft(state, s, Some(note)).await;
    if tripped {
        modify(state, s, |g| {
            if let Some(i) = g.instrument.as_mut() {
                i["tripped"] = json!(true);
            }
        })
        .await;
    }
    Ok(())
}

fn meas_points(g: &Goal) -> Vec<Value> {
    g.meas["points"].as_array().cloned().unwrap_or_default()
}

fn meas_groups(points: &[Value]) -> Vec<Vec<f64>> {
    points.iter().map(|p| p["values"].as_array().into_iter().flatten().filter_map(|v| v.as_f64()).collect()).collect()
}

fn allowed_calibrations(g: &Goal) -> u64 {
    (g.meas_budget / gm::DEFAULT_BUDGET).max(1)
}

/// Runs held back for the confirmation after a calibration, while one may still come.
fn reserve_runs(g: &Goal, confirming: bool) -> u64 {
    let calibs = g.meas["calibrations"].as_u64().unwrap_or(0);
    if confirming || calibs >= allowed_calibrations(g) || g.meas["structureBad"] == true { 0 } else { gm::CONFIRM_POINTS as u64 }
}

/// The measurement rules in a round message.
fn measure_rules(g: &Goal) -> String {
    let i = g.instrument.clone().unwrap_or_default();
    let p = &i["proposal"];
    let lims: Vec<String> = p["params"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| format!("{} [{}, {}] {}", l["name"].as_str().unwrap_or(""), gm::plain(l["safe"][0].as_f64().unwrap_or(0.0)), gm::plain(l["safe"][1].as_f64().unwrap_or(0.0)), l["unit"].as_str().unwrap_or("")))
        .collect();
    let mut t = format!(
        "\n실험 기구: {} · 실측 {}/{}회 사용 · 보정 {}/{}번 · 설정값 한계: {}\n\
         시뮬레이션에서 가망 있는 결과가 보이고 실측이 필요할 때만 답 끝에 measure-request 블록을 둔다. 내용은 JSON 객체 하나다. \
         키는 points(최대 {}개. 각 점은 params(설정값 이름: 숫자), prediction(이 조건에서 시뮬레이션이 예측한 value, 숫자), u_sim(선택: 예측의 표준 불확도)), why(재는 이유), purpose(마지막 확인이면 \"final\")이다. \
         labdesk가 한계를 확인하고 재며, 잡음을 모를 때는 첫 점을 {}번 잰다. 점마다 일치, 불일치, 판정 불가로 판정해 다음 회차에 알려 준다.\n\
         기구 폴더의 스크립트(측정, 끄기)와 기구 명령은 직접 실행하지 않는다. 실측은 measure-request로만 한다. labdesk만 한계와 예산을 지키며 잰다.\n\
         예산 나누기 (기본): 잡음 확인 30%, 서로 떨어진 조건 점검 40%, 보정 뒤 새 조건 확인 20%, 예비 10%. 보정이 남아 있는 동안 {}회는 보정 뒤 확인용으로 남겨 둔다 (지금 쓸 수 있는 실측: {}회).\n",
        p["model"].as_str().unwrap_or(""),
        g.meas_used,
        g.meas_budget,
        g.meas["calibrations"].as_u64().unwrap_or(0),
        allowed_calibrations(g),
        lims.join(", "),
        gm::MAX_POINTS,
        gm::NOISE_REPEATS,
        reserve_runs(g, false),
        g.meas_budget.saturating_sub(g.meas_used).saturating_sub(reserve_runs(g, false))
    );
    if g.meas["confirmLeft"].as_u64().unwrap_or(0) > 0 {
        t.push_str(&format!("이번에 보정 뒤 확인을 한다: 보정에 쓰지 않은 새 조건 {}개를 measure-request의 앞쪽에 둔다. 하나라도 어긋나면 모형 구조 부적합으로 멈춘다.\n", gm::CONFIRM_POINTS));
    }
    if g.round >= g.max_rounds && g.meas_used < g.meas_budget {
        t.push_str("마지막 회차다: 지금 최고 조건을 measure-request(purpose \"final\")로 실측해 확인한다.\n");
    }
    t
}

/// A measure-request from a round: true to go on with the loop now.
async fn measure_requested(state: &Arc<AppState>, s: &Arc<Session>, round: u64, req: Value) -> bool {
    let Some(g) = load(s) else { return false };
    let inst = g.instrument.clone().unwrap_or_default();
    if inst["tripped"] == true {
        add_note(state, s, "기구가 트립된 뒤 아직 해제되지 않아 실측하지 않았습니다.").await;
        return true;
    }
    if g.meas["structureBad"] == true {
        add_note(state, s, "모형 구조 부적합으로 실측을 멈췄습니다. 시뮬레이션 구조를 다시 본다.").await;
        return true;
    }
    if g.meas_used >= g.meas_budget {
        add_note(state, s, "실측 예산을 다 써서 재지 않았습니다.").await;
        return true;
    }
    let batch = g.meas_seq + 1;
    modify(state, s, |g| {
        g.meas_seq = batch;
        g.meas_wait = Some(json!({ "batch": batch, "round": round, "request": req }));
    })
    .await;
    measure_gate(state, s).await
}

/// Seconds from local (hour, minute, second) to the end of the night.
fn secs_to_morning(h: u32, m: u32, sec: u32) -> u64 {
    let now = (h * 3600 + m * 60 + sec) as i64;
    let end = (gm::NIGHT_TO * 3600) as i64;
    let d = if now < end { end - now } else { 24 * 3600 - now + end };
    d.max(60) as u64
}

async fn local_hms(state: &AppState) -> Option<(u32, u32, u32)> {
    let st = state.store.local_stamp().await.ok()?;
    let t = st.split('-').nth(1)?;
    Some((t.get(0..2)?.parse().ok()?, t.get(2..4)?.parse().ok()?, t.get(4..6)?.parse().ok()?))
}

/// Run the waiting batch now, or wait for a click or for the morning. True to go on now.
async fn measure_gate(state: &Arc<AppState>, s: &Arc<Session>) -> bool {
    let Some(g) = load(s) else { return false };
    let Some(wait) = g.meas_wait.clone() else { return true };
    let inst = g.instrument.clone().unwrap_or_default();
    let p = inst["proposal"].clone();
    if folder_hash(&inst_dir(&g)).await.ok().as_deref() != inst["folderHash"].as_str() {
        modify(state, s, |g| {
            if let Some(i) = g.instrument.as_mut() {
                i["state"] = json!("changed");
            }
            g.meas_wait = None;
        })
        .await;
        let g = load(s).unwrap_or_default();
        card(state, s, "instrument", instrument_body(&g, json!({ "changed": true }))).await;
        pause(state, s, "승인 뒤 기구 폴더가 바뀌어 승인이 풀렸습니다. 기구 카드에서 다시 확인하고 승인하세요.", false).await;
        return false;
    }
    let batch = wait["batch"].as_u64().unwrap_or(0);
    let (unattended, why) = gm::unattended(&p);
    let armed = inst["armed"] == true;
    let ask = |why: String, night: bool| {
        let wait = wait.clone();
        async move {
            let g = modify(state, s, |g| {
                g.status = "waiting".into();
                g.reason = if night { format!("밤({}시~{}시)에는 위험도 높은 실측을 하지 않습니다", gm::NIGHT_FROM, gm::NIGHT_TO) } else { "실측 승인 대기".into() };
                mark_paused(g);
            })
            .await
            .unwrap_or_default();
            card(state, s, "measure_ask", json!({ "batch": batch, "points": wait["request"]["points"], "why": why, "night": night, "used": g.meas_used, "budget": g.meas_budget })).await;
            notify(state, s, NotifyKind::Goal);
        }
    };
    if !armed || !unattended {
        let why = if !armed { "처음으로 기구의 상태를 바꾸는 실측입니다".to_owned() } else { format!("무인 실측 조건이 아닙니다: {why}") };
        ask(why, false).await;
        return false;
    }
    if p["risk"] == "high" {
        if let Some((h, m, sec)) = local_hms(state).await.filter(|(h, _, _)| gm::is_night(*h)) {
            ask(format!("위험도 high: {}시에 자동으로 이어갑니다", gm::NIGHT_TO), true).await;
            let (st, ss) = (state.clone(), s.clone());
            let secs = secs_to_morning(h, m, sec);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(secs)).await;
                let still = load(&ss).is_some_and(|g| g.status == "waiting" && g.meas_wait.as_ref().and_then(|w| w["batch"].as_u64()) == Some(batch));
                if still {
                    ss.queue.lock().await.push_back(Queued { client_id: format!("{JOB_PREFIX}{}", random_token()), text: format!("/goal 실측승인 {batch}"), control: true });
                    ss.queue_notify.notify_one();
                    st.broadcast_status(&ss).await;
                }
            });
            return false;
        }
    }
    run_batch(state, s).await
}

async fn measure_go(state: &Arc<AppState>, s: &Arc<Session>, n: Option<u64>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    let wait = g.meas_wait.clone().filter(|_| g.status == "waiting").ok_or("승인을 기다리는 실측이 없습니다")?;
    if n.is_some() && wait["batch"].as_u64() != n {
        return Err("이 카드의 실측은 지금 기다리는 실측이 아닙니다".into());
    }
    modify(state, s, |g| {
        if let Some(i) = g.instrument.as_mut() {
            i["armed"] = json!(true);
        }
        run_again(g);
    })
    .await;
    if run_batch(state, s).await {
        finish_or_next(state, s).await;
    }
    Ok(())
}

async fn measure_skip(state: &Arc<AppState>, s: &Arc<Session>, n: Option<u64>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    let wait = g.meas_wait.clone().filter(|_| g.status == "waiting").ok_or("거절할 실측이 없습니다")?;
    if n.is_some() && wait["batch"].as_u64() != n {
        return Err("이 카드의 실측은 지금 기다리는 실측이 아닙니다".into());
    }
    modify(state, s, |g| {
        g.meas_wait = None;
        g.note.push_str("\n사용자가 이번 실측을 거절했습니다. 시뮬레이션으로 이어간다.");
        run_again(g);
    })
    .await;
    info(state, s, "🔌 실측을 거절했습니다. 목표 순환을 이어갑니다.").await;
    finish_or_next(state, s).await;
    Ok(())
}

async fn trip_clear(state: &Arc<AppState>, s: &Arc<Session>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    if !g.instrument.as_ref().is_some_and(|i| i["tripped"] == true) {
        return Err("트립된 기구가 없습니다".into());
    }
    if g.output_on && !safe_off(state, s).await {
        return Err("안전 끄기가 아직 실패합니다. 기구를 직접 확인하세요.".into());
    }
    modify(state, s, |g| {
        if let Some(i) = g.instrument.as_mut() {
            i["tripped"] = json!(false);
            i["armed"] = json!(false);
        }
    })
    .await;
    info(state, s, "🔌 트립을 해제했습니다. 다음 실측은 다시 승인을 받습니다. 순환은 '/goal 계속'으로 이어갑니다.").await;
    Ok(())
}

async fn output_checked(state: &Arc<AppState>, s: &Arc<Session>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    if !g.output_on {
        return Err("꺼지지 않은 출력이 없습니다".into());
    }
    if g.status == "running" {
        return Err("목표 순환이 도는 중입니다".into());
    }
    modify(state, s, |g| g.output_on = false).await;
    info(state, s, "🔌 사용자가 기구를 직접 확인해 출력이 꺼져 있다고 했습니다. 안전 끄기 스크립트를 고친 뒤 다시 승인하세요.").await;
    Ok(())
}

enum Stop {
    Trip(String),
    Fail(String),
}

/// One physical run: folder check, count, measure, readings check.
async fn measure_once(state: &Arc<AppState>, s: &Arc<Session>, values: &[(String, f64)]) -> Result<f64, Stop> {
    let g = load(s).ok_or_else(|| Stop::Fail("목표가 없습니다".into()))?;
    let inst = g.instrument.clone().unwrap_or_default();
    let p = &inst["proposal"];
    if folder_hash(&inst_dir(&g)).await.ok().as_deref() != inst["folderHash"].as_str() {
        return Err(Stop::Fail("승인 뒤 기구 폴더가 바뀌었습니다".into()));
    }
    if g.meas_used >= g.meas_budget {
        return Err(Stop::Fail("실측 예산을 다 썼습니다".into()));
    }
    modify(state, s, |g| {
        g.output_on = true;
        g.meas_used += 1;
    })
    .await;
    let cmd = gm::fill(p["measureCmd"].as_str().unwrap_or(""), values);
    let out = run_command(s, &cmd, &inst_dir(&g), g.eval_minutes).await.map_err(|e| Stop::Fail(format!("측정 명령이 실패했습니다: {e}")))?;
    let readings = p["readings"].as_array().cloned().unwrap_or_default();
    let (v, got) = gm::parse_run(&out, &readings).map_err(Stop::Fail)?;
    if let Some(over) = gm::over_limit(&got, &readings) {
        return Err(Stop::Trip(over));
    }
    Ok(v)
}

/// A failed or tripped run: safe-off first, then stop the loop.
async fn measure_stopped(state: &Arc<AppState>, s: &Arc<Session>, stop: Stop, batch: u64) {
    let off_ok = safe_off(state, s).await;
    let off = if off_ok { "기구 안전 끄기 완료" } else { "기구 안전 끄기 실패, 직접 확인하세요" };
    match stop {
        Stop::Trip(why) => {
            modify(state, s, |g| {
                if let Some(i) = g.instrument.as_mut() {
                    i["tripped"] = json!(true);
                }
            })
            .await;
            let attempt = load(s).map(|g| g.inst_attempt).unwrap_or(0);
            card(state, s, "trip", json!({ "batch": batch, "why": why, "offOk": off_ok, "attempt": attempt })).await;
            fail(state, s, &format!("실측 중 읽은 값이 한계를 넘어 멈췄습니다: {why} ({off}). 자동으로 다시 시작하지 않습니다."), false).await;
        }
        Stop::Fail(why) => {
            let attempt = load(s).map(|g| g.inst_attempt).unwrap_or(0);
            add_note(state, s, &format!("실측 명령이 실패해 멈췄습니다: {why}. 기구 스크립트를 고치려면 사용자가 기구 카드에서 고쳐 달라고 한다.")).await;
            card(state, s, "measure_fail", json!({ "batch": batch, "why": why, "offOk": off_ok, "attempt": attempt })).await;
            fail(state, s, &format!("실측을 멈췄습니다: {why} ({off})"), false).await;
        }
    }
    notify(state, s, NotifyKind::Goal);
}

/// Run the waiting batch: setpoint checks, runs, safe-off, verdicts, one more run for an
/// undecided point, and the record. True to go on with the loop.
async fn run_batch(state: &Arc<AppState>, s: &Arc<Session>) -> bool {
    let Some(g) = load(s) else { return false };
    let Some(wait) = g.meas_wait.clone() else { return true };
    modify(state, s, |g| g.meas_wait = None).await;
    let batch = wait["batch"].as_u64().unwrap_or(0);
    let inst = g.instrument.clone().unwrap_or_default();
    let p = inst["proposal"].clone();
    let limits = p["params"].as_array().cloned().unwrap_or_default();
    let accuracy = p["accuracy"].as_f64().unwrap_or(0.0);
    let mut pts: Vec<Value> = Vec::new();
    let mut merged = 0;
    for pt in wait["request"]["points"].as_array().cloned().unwrap_or_default() {
        // The same condition twice is one point: labdesk repeats it for the noise itself.
        if pts.iter().any(|q| gm::same_point(&q["params"], &pt["params"])) {
            merged += 1;
        } else {
            pts.push(pt);
        }
    }
    if merged > 0 {
        add_note(state, s, &format!("같은 조건을 여러 번 적은 점 {merged}개는 하나로 합쳤습니다. 잡음을 재려고 같은 조건을 반복하는 일은 labdesk가 한다.")).await;
    }
    let old = meas_points(&g);
    // 1. Every setpoint inside the approved limits, before anything runs.
    let mut plan: Vec<(Value, Vec<(String, f64)>)> = Vec::new();
    for pt in &pts {
        let empty = serde_json::Map::new();
        match gm::check_params(pt["params"].as_object().unwrap_or(&empty), &limits) {
            Ok(v) => plan.push((pt.clone(), v)),
            Err(e) => {
                add_note(state, s, &format!("실측 요청을 거절했습니다 (아무것도 재지 않음): {e}")).await;
                card(state, s, "measure_fail", json!({ "batch": batch, "why": e, "offOk": true, "refused": true })).await;
                return true;
            }
        }
    }
    // 2. After a calibration, the first points are new conditions.
    let confirm_left = g.meas["confirmLeft"].as_u64().unwrap_or(0) as usize;
    if confirm_left > 0 {
        let fresh = plan.len() >= confirm_left && plan.iter().take(confirm_left).all(|(pt, _)| !old.iter().any(|o| gm::same_point(&o["params"], &pt["params"])));
        if !fresh {
            add_note(state, s, &format!("보정 뒤 확인은 보정에 쓰지 않은 새 조건 {confirm_left}개를 앞에 두어야 합니다. 재지 않았습니다.")).await;
            return true;
        }
    }
    // 3. Runs per point: the first point three times while the noise is unknown; the budget cuts.
    // While a calibration may still come, its two confirmation runs stay in reserve.
    let noise_known = gm::pooled(&meas_groups(&old)).is_some();
    let final_req = wait["request"]["final"] == true;
    let reserve = reserve_runs(&g, confirm_left > 0 || final_req);
    let mut left = g.meas_budget.saturating_sub(g.meas_used).saturating_sub(reserve) as usize;
    let mut planned: Vec<(usize, usize)> = Vec::new();
    for (i, _) in plan.iter().enumerate() {
        let want = if i == 0 && !noise_known { gm::NOISE_REPEATS } else { 1 };
        if left == 0 {
            break;
        }
        let n = want.min(left);
        left -= n;
        planned.push((i, n));
    }
    let dropped = plan.len() - planned.len();
    if planned.is_empty() {
        add_note(state, s, &format!("재지 않았습니다: 남은 실측 {}회는 보정 뒤 확인용입니다.", reserve)).await;
        return true;
    }
    let mut values: Vec<Vec<f64>> = vec![Vec::new(); planned.len()];
    for (k, (i, n)) in planned.iter().enumerate() {
        for _ in 0..*n {
            match measure_once(state, s, &plan[*i].1).await {
                Ok(v) => values[k].push(v),
                Err(stop) => {
                    measure_stopped(state, s, stop, batch).await;
                    return false;
                }
            }
        }
    }
    // 4. Verdicts; an undecided point is measured once more while the budget lasts.
    let mut groups = meas_groups(&old);
    groups.extend(values.iter().cloned());
    for k in 0..planned.len() {
        let (pt, _) = &plan[planned[k].0];
        let v = gm::verdict(pt["prediction"].as_f64().unwrap_or(0.0), &values[k], gm::pooled(&groups), accuracy, pt["uSim"].as_f64().unwrap_or(0.0));
        let budget_left = load(s).is_some_and(|g| g.meas_used + reserve < g.meas_budget);
        if v.kind == Kind::Undecided && budget_left && gm::pooled(&groups).is_some() {
            match measure_once(state, s, &plan[planned[k].0].1).await {
                Ok(x) => {
                    values[k].push(x);
                    groups[old.len() + k].push(x);
                }
                Err(stop) => {
                    measure_stopped(state, s, stop, batch).await;
                    return false;
                }
            }
        }
    }
    if !safe_off(state, s).await {
        let attempt = load(s).map(|g| g.inst_attempt).unwrap_or(0);
        card(state, s, "measure_fail", json!({ "batch": batch, "why": "실측 뒤 안전 끄기 명령이 실패했습니다", "offOk": false, "attempt": attempt })).await;
        fail(state, s, "실측 뒤 안전 끄기가 실패했습니다. 기구를 직접 확인하세요.", false).await;
        notify(state, s, NotifyKind::Goal);
        return false;
    }
    let noise = gm::pooled(&groups);
    let prior = gm::pooled(&meas_groups(&old));
    let mut rows: Vec<Value> = Vec::new();
    let mut structure_bad = false;
    for (k, (i, _)) in planned.iter().enumerate() {
        let pt = &plan[*i].0;
        let v = gm::verdict(pt["prediction"].as_f64().unwrap_or(0.0), &values[k], noise, accuracy, pt["uSim"].as_f64().unwrap_or(0.0));
        let confirm = k < confirm_left;
        if confirm && v.kind == Kind::Disagree {
            structure_bad = true;
        }
        let flagged = prior.map(|(sd, _)| gm::outliers(&values[k], sd)).unwrap_or_default();
        rows.push(json!({
            "batch": batch, "params": pt["params"], "prediction": pt["prediction"], "uSim": pt["uSim"], "values": values[k],
            "mean": v.mean, "e": v.e, "u": if v.u.is_finite() { json!(v.u) } else { Value::Null }, "tau": v.tau, "verdict": v.kind.word(),
            "confirm": confirm, "outliers": flagged,
        }));
    }
    let final_ = wait["request"]["final"] == true;
    let summary: Vec<String> = rows
        .iter()
        .map(|r| {
            format!(
                "조건 {}: 예측 {}, 실측 평균 {} ({}회), {} (허용 ±{}, 불확도 ±{})",
                r["params"],
                fmt_num(r["prediction"].as_f64().unwrap_or(0.0)),
                fmt_num(r["mean"].as_f64().unwrap_or(0.0)),
                r["values"].as_array().map(|a| a.len()).unwrap_or(0),
                match r["verdict"].as_str() {
                    Some("agree") => "일치",
                    Some("disagree") => "불일치",
                    _ => "판정 불가 (확인되지 않음)",
                },
                fmt_num(r["tau"].as_f64().unwrap_or(0.0)),
                r["u"].as_f64().map(fmt_num).unwrap_or_else(|| "모름".into()),
            )
        })
        .collect();
    let disagree = rows.iter().any(|r| r["verdict"] == "disagree");
    let g = modify(state, s, |g| {
        let mut m = if g.meas.is_object() { g.meas.clone() } else { json!({}) };
        let mut all = m["points"].as_array().cloned().unwrap_or_default();
        all.extend(rows.iter().cloned());
        m["points"] = json!(all);
        if confirm_left > 0 {
            // Only agreeing confirmation points count; an undecided or cut one is still owed.
            let agreed = rows.iter().filter(|r| r["confirm"] == true && r["verdict"] == "agree").count();
            m["confirmLeft"] = json!(confirm_left.saturating_sub(agreed));
        }
        if structure_bad {
            m["structureBad"] = json!(true);
        }
        if final_ {
            m["final"] = json!({ "batch": batch, "rows": rows });
        }
        g.meas = m;
        g.note.push_str(&format!("\n실측 결과 (묶음 {batch}, 예산 {}/{}회):\n{}", g.meas_used, g.meas_budget, summary.join("\n")));
        if dropped > 0 {
            g.note.push_str(&format!("\n예산이 모자라 {dropped}개 조건은 재지 않았습니다."));
        }
        let calibs = g.meas["calibrations"].as_u64().unwrap_or(0);
        if disagree && !structure_bad && confirm_left == 0 && calibs < (g.meas_budget / gm::DEFAULT_BUDGET).max(1) {
            g.note.push_str(
                "\n시뮬레이션을 보정하려면 다음 답에서 변수 하나만 물리적 범위 안에서 고치고, 답 끝에 calibration 블록을 둔다 \
                 (JSON 키: param, file, old, new, range([최소, 최대]), why). labdesk가 검사하고 새 기준값을 잰 뒤, 새 조건 2개로 확인한다.",
            );
        }
    })
    .await
    .unwrap_or_default();
    card(
        state,
        s,
        "measure",
        json!({
            "batch": batch, "round": wait["round"], "rows": rows, "noise": noise.map(|(sd, df)| json!({ "s": sd, "df": df })),
            "used": g.meas_used, "budget": g.meas_budget, "dropped": dropped, "confirm": confirm_left > 0, "final": final_,
            "structureBad": structure_bad, "model": p["model"],
        }),
    )
    .await;
    if let Some(r) = wait["round"].as_u64() {
        let count = |v: &str| rows.iter().filter(|x| x["verdict"] == v).count();
        let mut text = format!("실측 (묶음 {batch}): 일치 {}, 불일치 {}, 판정 불가 {}", count("agree"), count("disagree"), count("undecided"));
        if confirm_left > 0 {
            text.push_str(" · 보정 뒤 확인");
        }
        if structure_bad {
            text.push_str(" · 모형 구조 부적합");
        }
        journal_extra(state, s, r, text).await;
    }
    if structure_bad {
        pause(state, s, "모형 구조 부적합: 보정 뒤 확인 실측이 예측과 어긋났습니다. 시뮬레이션의 구조를 다시 봐야 합니다.", false).await;
        return false;
    }
    load(s).is_some_and(|g| g.status == "running")
}

/// A round that answers a disagreement with a calibration block.
async fn calibrate_round(state: &Arc<AppState>, s: &Arc<Session>, parsed: Result<Value, String>, answer: &str) {
    let Some(g) = load(s) else { return };
    let round = g.round;
    let Some(history) = state.history.clone() else {
        fail(state, s, "파일 기록이 꺼져 있습니다", true).await;
        return;
    };
    let after = match snapshot(state, &g, &format!("goal calibration {round}")).await {
        Ok(c) => c,
        Err(e) => {
            fail(state, s, &format!("파일 기록을 남기지 못했습니다: {e}"), true).await;
            return;
        }
    };
    let files: Vec<String> = history.changes(Path::new(&g.dir), &g.best_commit, &after).await.map(|c| c.into_iter().map(|c| c.path).collect()).unwrap_or_default();
    let calibs = g.meas["calibrations"].as_u64().unwrap_or(0);
    let since = g.meas["calibratedBatch"].as_u64().unwrap_or(0);
    let has_disagree = meas_points(&g).iter().any(|p| p["verdict"] == "disagree" && p["batch"].as_u64().unwrap_or(0) > since);
    let calib = parsed.clone().unwrap_or(Value::Null);
    let decision = match parsed {
        Err(e) => Calib::Refuse(format!("calibration 블록의 형식이 틀렸습니다: {e}")),
        Ok(_) if !has_disagree => Calib::Refuse("보정할 불일치 실측이 없습니다".into()),
        Ok(_) if g.meas["confirmLeft"].as_u64().unwrap_or(0) > 0 => Calib::Refuse("지난 보정의 확인 실측을 먼저 합니다".into()),
        Ok(_) if calibs >= allowed_calibrations(&g) => Calib::Refuse("이번 실측 예산에서 할 수 있는 보정을 다 했습니다".into()),
        Ok(ref c) => match gm::judge_calibration(c) {
            // Only the named file may change without a person: anything else (above all a
            // locked evaluation file) is shown and asked.
            Calib::Accept => {
                let named = c["file"].as_str().unwrap_or("").trim();
                let named = if named.is_empty() { String::new() } else { shown_path(&resolve(Path::new(&g.dir), named).to_string_lossy(), &g.dir).replace('\\', "/") };
                let others: Vec<&String> = files.iter().filter(|f| named.is_empty() || f.replace('\\', "/") != named).collect();
                if named.is_empty() {
                    Calib::Ask("보정 블록에 바꾼 파일(file)이 없습니다".into())
                } else if !others.is_empty() {
                    Calib::Ask(format!("보정 블록에 없는 파일도 바뀌었습니다: {}", others.iter().map(|f| f.as_str()).collect::<Vec<_>>().join(", ")))
                } else {
                    Calib::Accept
                }
            }
            other => other,
        },
    };
    let mut row = journal_row(answer, round, "calib", &files);
    row["resultBasis"] = json!("실측 보정");
    let change = format!(
        "{} {} → {}",
        calib["param"].as_str().unwrap_or("?"),
        calib["old"].as_f64().map(fmt_num).unwrap_or_else(|| "?".into()),
        calib["new"].as_f64().map(fmt_num).unwrap_or_else(|| "?".into())
    );
    row["extra"] = json!([match &decision {
        Calib::Accept => format!("보정 받아들임: {change}"),
        Calib::Ask(why) => format!("보정 사람 확인: {change} ({why})"),
        Calib::Refuse(why) => format!("보정 거절, 되돌림: {change} ({why})"),
    }]);
    record_round(state, s, row).await;
    match decision {
        Calib::Accept => {
            modify(state, s, |g| g.evaluated_round = round).await;
            accept_calibration(state, s, calib).await;
        }
        Calib::Ask(why) => {
            modify(state, s, |g| {
                g.meas["calibPending"] = json!({ "calib": calib, "after": after, "files": files, "round": round });
                g.evaluated_round = round;
                g.status = "waiting".into();
                g.reason = "보정 승인 대기".into();
                mark_paused(g);
            })
            .await;
            card(state, s, "calibration", json!({ "state": "ask", "calib": calib, "why": why, "round": round })).await;
            notify(state, s, NotifyKind::Goal);
        }
        Calib::Refuse(why) => {
            let sigma = g.sigma_df(&[]).0;
            if !files.is_empty() {
                if let Err(e) = revert(state, s, &g, &after, &files, &[], sigma).await {
                    fail(state, s, &format!("보정을 되돌리지 못했습니다: {e}"), false).await;
                    return;
                }
            }
            modify(state, s, |g| {
                g.evaluated_round = round;
                g.note.push_str(&format!("\n보정을 받지 않고 이번 회차의 변경을 되돌렸습니다: {why}"));
            })
            .await;
            card(state, s, "calibration", json!({ "state": "refused", "calib": calib, "why": why, "round": round })).await;
            finish_or_next(state, s).await;
        }
    }
}

/// Take a calibration: the simulation (the evaluation) changed on purpose. New locks, old
/// scores dropped, a new baseline, then new conditions confirm it.
async fn accept_calibration(state: &Arc<AppState>, s: &Arc<Session>, calib: Value) {
    let Some(g) = load(s) else { return };
    let files: Vec<PathBuf> = g.locks.keys().map(PathBuf::from).filter(|p| p.is_file()).collect();
    let locks = match hash_files(&files).await {
        Ok(l) => l,
        Err(e) => {
            fail(state, s, &format!("보정 뒤 평가 파일을 잠그지 못했습니다: {e}"), false).await;
            return;
        }
    };
    let batch = g.meas_seq;
    modify(state, s, |g| {
        g.locks = locks;
        g.eval_changed = false;
        g.pending_eval = false;
        forget_loop_results(g);
        let mut m = if g.meas.is_object() { g.meas.clone() } else { json!({}) };
        m["calibrations"] = json!(m["calibrations"].as_u64().unwrap_or(0) + 1);
        m["calibratedBatch"] = json!(batch);
        m["confirmLeft"] = json!(gm::CONFIRM_POINTS);
        m["calibPending"] = Value::Null;
        let mut log = m["calibrationLog"].as_array().cloned().unwrap_or_default();
        log.push(calib.clone());
        m["calibrationLog"] = json!(log);
        g.meas = m;
        g.note.push_str(&format!(
            "\n보정을 받아들였습니다 ({} {} → {}). 다음 답에 measure-request로 보정에 쓰지 않은 새 조건 {}개를 확인한다 (보정한 시뮬레이션의 예측을 적는다).",
            calib["param"].as_str().unwrap_or(""),
            fmt_num(calib["old"].as_f64().unwrap_or(0.0)),
            fmt_num(calib["new"].as_f64().unwrap_or(0.0)),
            gm::CONFIRM_POINTS
        ));
        run_again(g);
    })
    .await;
    card(state, s, "calibration", json!({ "state": "accepted", "calib": calib })).await;
    if baseline(state, s, "보정 뒤 기준값").await {
        finish_or_next(state, s).await;
    }
}

async fn calib_approve(state: &Arc<AppState>, s: &Arc<Session>, n: Option<u64>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    let pending = g.meas["calibPending"].clone();
    if pending.is_null() || g.status != "waiting" {
        return Err("승인을 기다리는 보정이 없습니다".into());
    }
    same_round(n, pending["round"].as_u64().unwrap_or(0))?;
    journal_extra(state, s, pending["round"].as_u64().unwrap_or(0), "사람이 보정을 받아들임".into()).await;
    accept_calibration(state, s, pending["calib"].clone()).await;
    Ok(())
}

async fn calib_revert(state: &Arc<AppState>, s: &Arc<Session>, n: Option<u64>) -> Result<(), String> {
    let g = load(s).ok_or("목표가 없습니다")?;
    let pending = g.meas["calibPending"].clone();
    if pending.is_null() || g.status != "waiting" {
        return Err("되돌릴 보정이 없습니다".into());
    }
    same_round(n, pending["round"].as_u64().unwrap_or(0))?;
    let files: Vec<String> = serde_json::from_value(pending["files"].clone()).unwrap_or_default();
    if !files.is_empty() {
        revert(state, s, &g, pending["after"].as_str().unwrap_or(""), &files, &[], g.sigma_df(&[]).0).await.map_err(|e| format!("보정을 되돌리지 못했습니다: {e}"))?;
    }
    journal_extra(state, s, pending["round"].as_u64().unwrap_or(0), "사람이 보정을 되돌림".into()).await;
    modify(state, s, |g| {
        g.meas["calibPending"] = Value::Null;
        g.note.push_str("\n사용자가 큰 보정을 되돌렸습니다. 더 작은 변화나 다른 설명을 찾는다.");
        run_again(g);
    })
    .await;
    info(state, s, "🔌 보정을 되돌렸습니다. 목표 순환을 이어갑니다.").await;
    finish_or_next(state, s).await;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Stops from outside the loop

/// The app started again: a running goal pauses (its queue was in memory only) and, item 55,
/// goes on by itself a minute later, like '/goal 계속'. Not when an instrument output may be on.
pub(crate) async fn after_restart(state: &Arc<AppState>, s: &Arc<Session>) {
    // Item 4-41: a draft whose result judgement the restart cut off is judged again.
    let judging = load(s).filter(|g| g.status == "waiting" && g.drafting()).and_then(|g| g.draft).filter(|d| d["state"] == "checked" && d["judge"]["state"] == "judging").and_then(|d| d["attempt"].as_u64());
    if let Some(a) = judging {
        s.queue.lock().await.push_back(Queued { client_id: format!("{JOB_PREFIX}{}", random_token()), text: format!("/goal 초안확인 {a}"), control: true });
        s.queue_notify.notify_one();
        state.broadcast_status(s).await;
    }
    if load(s).is_some_and(|g| g.output_on) {
        let ok = safe_off(state, s).await;
        card(state, s, "measure_fail", json!({ "why": "앱이 실측 중에 꺼졌습니다", "offOk": ok })).await;
    }
    if load(s).is_some_and(|g| g.status == "running") {
        let measured = load(s).is_some_and(|g| g.best.is_some());
        let auto = !load(s).is_some_and(|g| g.output_on);
        let Some(g) = modify(state, s, |g| {
            g.status = "paused".into();
            g.reason = if auto { format!("앱이 다시 켜졌습니다. {}분 뒤에 저절로 이어 갑니다", retry::RESUME_MIN) } else { "앱이 다시 켜져 멈췄습니다. 이어가려면 '/goal 계속'".into() };
            g.pending_eval |= measured;
            g.auto_resume = auto;
            mark_paused(g);
        })
        .await
        else {
            return;
        };
        if !auto {
            return;
        }
        if let Some(last) = g.journal.last().and_then(|r| r["round"].as_u64()) {
            journal_extra(state, s, last, "앱이 다시 켜져 저절로 이어 감".to_owned()).await;
        }
        let (st, ss) = (state.clone(), s.clone());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(retry::RESUME_MIN * retry::minute_ms())).await;
            if load(&ss).is_some_and(|g| g.status == "paused" && g.auto_resume) {
                ss.queue.lock().await.push_back(Queued { client_id: format!("{JOB_PREFIX}{}", random_token()), text: "/goal 계속".into(), control: true });
                ss.queue_notify.notify_one();
                st.broadcast_status(&ss).await;
            }
        });
    }
}

/// The goal folder back to `commit` (best state or a candidate), every changed file.
async fn back_to(state: &AppState, g: &Goal, commit: &str) -> Result<(), String> {
    let history = state.history.clone().ok_or("파일 기록이 꺼져 있습니다")?;
    let dir = PathBuf::from(&g.dir);
    let now = snapshot(state, g, "goal back to a saved state").await?;
    let changed: Vec<String> = history.changes(&dir, commit, &now).await.map_err(|e| format!("{e:#}"))?.into_iter().map(|c| c.path).collect();
    if !changed.is_empty() {
        history.restore(&dir, commit, &now, &changed, SNAPSHOT_TIMEOUT).await.map_err(|e| format!("목표 폴더를 되돌리지 못했습니다: {e:#}"))?;
    }
    Ok(())
}

/// The emergency stop: pause a running goal and end its evaluation.
pub(crate) async fn halt(state: &Arc<AppState>, s: &Arc<Session>) {
    s.goal_cancel.send_replace(true);
    if load(s).is_some_and(|g| g.status == "running") {
        pause(state, s, "긴급 정지", true).await;
    }
}

/// The stop button: also ends a running evaluation.
pub(crate) fn cancel(s: &Session) {
    if load(s).is_some_and(|g| g.status == "running") {
        s.goal_cancel.send_replace(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_outputs_are_not_locked() {
        assert!(looks_like_output("run.log") && looks_like_output("cache/a.json") && looks_like_output("results/fit.csv") && looks_like_output("m.PKL"));
        assert!(!looks_like_output("data/ref.csv") && !looks_like_output("eval.py") && !looks_like_output("output.py"));
        assert!(is_code_file("sim/model.py") && !is_code_file("notes.md"));
    }

    #[test]
    fn slots_get_one_pair_of_quotes() {
        let q = |v: &str| quote_arg(v);
        // The agent quoted the slots itself: no second pair (an empty example stayed `""`).
        let c = fill_slot(&fill_slot("python e.py show \"{out}\" \"{example}\"", "out", "C:\\o d"), "example", "");
        assert_eq!(c, format!("python e.py show {} {}", q("C:\\o d"), q("")));
        let c = fill_slot("show '{out}' {out}", "out", "x");
        assert_eq!(c, format!("show {} {}", q("x"), q("x")));
        assert_eq!(fill_slot("cd {dir} && run", "dir", "D:\\w"), format!("cd {} && run", q("D:\\w")));
    }

    #[test]
    fn code_rules_in_round_messages() {
        let g = Goal { round: 2, max_rounds: 5, dir: "D:/g".into(), metric: "rmse".into(), ..Default::default() };
        let m = round_message(&g);
        assert!(m.contains("도구 호출 줄이기") && m.contains("await tool.") && m.contains("하위 에이전트에게 일을 맡길 때"));
        let g1 = Goal { round: 1, ..g };
        assert!(round_message(&g1).contains("Promise.all"));
    }

    #[test]
    fn commands_parse() {
        assert_eq!(parse_command("/goal").unwrap(), Cmd::Status);
        assert_eq!(parse_command("/goal 멈춤").unwrap(), Cmd::Pause);
        assert_eq!(parse_command(" /goal 계속 ").unwrap(), Cmd::Resume);
        assert_eq!(parse_command("/goal 끝").unwrap(), Cmd::End);
        assert_eq!(parse_command("/goal 결과 uploads/2026-11-22/r.csv").unwrap(), Cmd::Result("uploads/2026-11-22/r.csv".into()));
        assert_eq!(parse_command("/goal 실험승인 3").unwrap(), Cmd::ApproveExperiment(Some(3)));
        assert_eq!(parse_command("/goal 실험거절").unwrap(), Cmd::RejectExperiment(None));
        assert_eq!(parse_command("/goal 목표고치기 7").unwrap(), Cmd::ApplyRedefine(Some(7)));
        assert_eq!(parse_command("/goal 그대로계속").unwrap(), Cmd::KeepGoal(None));
        assert_eq!(parse_command("/goal 평가되돌림 4").unwrap(), Cmd::RestoreEval(Some(4)));
        assert!(matches!(parse_command("/goal 평가승인 그냥\n평가: e").unwrap(), Cmd::Start(_)));
        assert!(parse_command("/goals x").is_err());
        assert!(!is_goal_command("/goalx"));
        assert!(is_goal_command("/goal\n평가: x"));
        let Cmd::Start(spec) = parse_command("/goal 정확도 올리기\n둘째 줄\n평가: node score.js\n지표: acc 최소\n목표값: 0.9\n예산: 3회 30분\n잠금: a.py, data/v.csv\n시간제한: 2분").unwrap() else { panic!() };
        assert_eq!(spec.objective, "정확도 올리기\n둘째 줄");
        assert_eq!(spec.eval, "node score.js");
        assert_eq!(spec.metric.as_deref(), Some("acc"));
        assert_eq!(spec.maximize, Some(false));
        assert_eq!(spec.target, Some(0.9));
        assert_eq!((spec.rounds, spec.minutes, spec.eval_minutes), (Some(3), Some(30), Some(2)));
        assert_eq!(spec.locks, vec!["a.py".to_owned(), "data/v.csv".to_owned()]);
        let Cmd::Start(spec) = parse_command("/goal x\n평가: e\n최소차이: 0.5\n단위: N").unwrap() else { panic!() };
        assert_eq!((spec.min_diff, spec.unit.as_deref()), (Some(0.5), Some("N")));
        assert!(parse_command("/goal x\n평가: e\n최소차이: -1").is_err());
        let Cmd::Start(spec) = parse_command("/goal x\neval: python e.py\nbudget: 2h").unwrap() else { panic!() };
        assert_eq!((spec.rounds, spec.minutes, spec.metric, spec.maximize), (None, Some(120), None, None));
        // No evaluation line: the agent drafts one.
        let Cmd::Start(spec) = parse_command("/goal 목표만 있음").unwrap() else { panic!() };
        assert!(spec.eval.is_empty());
        assert_eq!(parse_command("/goal 초안승인 2 0.5").unwrap(), Cmd::DraftApprove(Some(2), Some(0.5)));
        assert_eq!(parse_command("/goal 초안승인 2").unwrap(), Cmd::DraftApprove(Some(2), None));
        assert!(parse_command("/goal 초안승인 2 -1").is_err());
        assert_eq!(parse_command("/goal 초안수정 3 좋은 예가 더 낮음").unwrap(), Cmd::DraftFix(Some(3), "좋은 예가 더 낮음".into()));
        assert_eq!(parse_command("/goal 초안확인 1").unwrap(), Cmd::DraftCheck(Some(1)));
        assert_eq!(parse_command("/goal 기구 Keysight E36231A").unwrap(), Cmd::Instrument("Keysight E36231A".into()));
        assert_eq!(parse_command("/goal 기구승인 2").unwrap(), Cmd::InstrumentApprove(Some(2)));
        assert_eq!(parse_command("/goal 실측승인 3").unwrap(), Cmd::MeasureGo(Some(3)));
        assert_eq!(parse_command("/goal 결과값 3.25").unwrap(), Cmd::ResultValue(3.25));
        assert!(parse_command("/goal 결과값 abc").is_err());
        assert_eq!(parse_command("/goal 트립해제").unwrap(), Cmd::TripClear);
        assert_eq!(parse_command("/goal 출력확인").unwrap(), Cmd::OutputChecked);
        let sp = parse_spec("목표\n평가: python e.py\n예산: 5회 2시간, 실측 12회\n기구: Fake PSU").unwrap();
        assert_eq!((sp.rounds, sp.minutes, sp.meas_budget, sp.instrument.as_deref()), (Some(5), Some(120), Some(12), Some("Fake PSU")));
        assert_eq!(parse_spec("목표\n예산: 실측7회").unwrap().meas_budget, Some(7));
        assert!(parse_spec("목표\n예산: 실측 많이").is_err());
        assert_eq!(secs_to_morning(23, 0, 0), 8 * 3600);
        assert_eq!(secs_to_morning(6, 59, 0), 60);
        assert!(parse_command("/goal x\n평가: e\n예산: 많이").is_err());
        // A multi-line message that starts with a word like 계속 is a new goal, not resume.
        assert!(matches!(parse_command("/goal 계속 개선\n평가: e").unwrap(), Cmd::Start(_)));
    }

    #[test]
    fn metric_parse() {
        assert_eq!(parse_metric("noise\nscore=0.81\n", &["score"]), Some(0.81));
        assert_eq!(parse_metric("score: 3\nother: 9", &["score"]), Some(3.0));
        assert_eq!(parse_metric("{\"score\": 0.5, \"x\": 1}\nbye", &["score"]), Some(0.5));
        assert_eq!(parse_metric("Score = 7 points", &["score"]), Some(7.0));
        assert_eq!(parse_metric("result\n42\n", &["score"]), Some(42.0));
        assert_eq!(parse_metric("score=1\nscore=2", &["score"]), Some(2.0));
        assert_eq!(parse_metric("all good", &["score"]), None);
        assert_eq!(parse_metric("score=nan", &["score"]), None);
        assert_eq!(parse_metric("value: 4", &["acc", "value"]), Some(4.0));
    }

    #[test]
    fn experiment_block() {
        assert!(experiment_request("no block here").is_none());
        // The round message describes the block in words only: an echo of it is not a request.
        let g = Goal { round: 1, max_rounds: 5, objective: "o".into(), eval: "e".into(), metric: "score".into(), maximize: true, ..Goal::default() };
        assert!(experiment_request(&round_message(&g)).is_none());
        let ok = "바꿨습니다.\n```experiment-request\n{\"decision\":\"온도\",\"prediction\":3.2,\"interval\":[2,4],\"design\":\"3회\",\"measure\":\"저울\",\"cost_krw\":50000,\"analysis\":\"python a.py {file}\"}\n```\n";
        let v = experiment_request(ok).unwrap().unwrap();
        assert_eq!(v["prediction"], 3.2);
        assert_eq!(v["interval"], json!([2.0, 4.0]));
        assert_eq!(v["costKrw"], 50000.0);
        let no_slot = ok.replace(" {file}", "");
        assert!(experiment_request(&no_slot).unwrap().is_err());
        let open = "```experiment-request\n{\"decision\":\"x\"}";
        assert!(experiment_request(open).unwrap().is_err());
        let bad_interval = ok.replace("[2,4]", "[4,2]");
        assert!(experiment_request(&bad_interval).unwrap().is_err());
    }

    #[test]
    fn draft_block() {
        let g = Goal { draft_attempt: 1, objective: "o".into(), dir: "d".into(), metric: "score".into(), ..Goal::default() };
        // The draft request describes the block in words: an echo is not a draft.
        assert!(eval_proposal(&draft_message(&g, Some("note"))).is_none());
        let ok = "초안입니다.\n```eval-proposal\n{\"explain\":[\"힘을 잰다\"],\"metric\":\"force\",\"unit\":\"N\",\"direction\":\"min\",\"eval\":\"python e.py\",\"examples_cmd\":\"python ex.py\",\"show_cmd\":\"python show.py {out} {example}\",\"examples\":[{\"name\":\"a\",\"kind\":\"good\",\"source\":\"논문\"},{\"name\":\"b\",\"kind\":\"bad\",\"source\":\"시뮬레이션\"}],\"min_diff\":0.2}\n```";
        let v = eval_proposal(ok).unwrap().unwrap();
        assert_eq!((v["metric"].as_str(), v["direction"].as_str(), v["minDiff"].as_f64()), (Some("force"), Some("min"), Some(0.2)));
        assert!(eval_proposal(&ok.replace("\"bad\"", "\"good\"")).unwrap().is_err(), "needs a bad example");
        assert!(eval_proposal(&ok.replace("force", "for ce")).unwrap().is_err());
        assert!(eval_proposal(&ok.replace(" {out}", "")).unwrap().is_err(), "show_cmd needs {{out}}");
        assert!(eval_proposal(&ok.replace("\"min\",", "\"up\",")).unwrap().is_err());
        let scores = parse_example_scores("noise\n{\"name\": \"a\", \"value\": 1.5}\n{\"name\":\"b\",\"value\":3}\n");
        assert_eq!(scores.get("a"), Some(&1.5));
        assert_eq!(parse_example_scores("{\"examples\":[{\"name\":\"x\",\"value\":2}]}").get("x"), Some(&2.0));
    }

    #[test]
    fn goal_rules() {
        let mut g = Goal { maximize: true, target: Some(0.9), best: Some(0.95), ..Goal::default() };
        assert!(g.target_reached());
        g.maximize = false;
        assert!(!g.target_reached());
        assert_eq!(fmt_num(0.5), "0.5");
        assert_eq!(fmt_num(3.0), "3");
        assert_eq!(shown_path("C:\\w\\goal\\a.py", "C:\\w\\goal"), "a.py");
        assert_eq!(shown_path("D:/x/a.py", "C:/w"), "D:/x/a.py");
        assert_eq!(minutes_of("2시간"), Some(120));
        assert_eq!(minutes_of("45m"), Some(45));
        assert_eq!(minutes_of("1.5h"), Some(90));
        let mut g = Goal { started: 1000, ..Goal::default() };
        mark_paused(&mut g);
        let at = g.paused_at;
        mark_paused(&mut g);
        assert_eq!(g.paused_at, at);
        run_again(&mut g);
        assert!(g.started >= 1000 && g.paused_at == 0 && g.status == "running");
        let dir = std::env::temp_dir();
        assert_eq!(missing_command_files("python surely-missing-analysis.py {file} --x 1.5", &dir), vec!["surely-missing-analysis.py".to_owned()]);
        assert!(missing_command_files("python -c \"print(1.5)\" {file}", &dir).is_empty());
    }

    #[test]
    fn eval_failure_rows() {
        let mut row = journal_row("```journal\n{\"hypothesis\":\"h\"}\n```", 3, "nodiff", &["sim.js".to_owned()]);
        eval_fail_row(&mut row, "SyntaxError: Unexpected token ')'", 0.003);
        assert_eq!(row["verdict"], EVAL_FAIL);
        assert!(row["value"].is_null() && row["gain"].is_null());
        assert_eq!(row["before"], 0.003);
        assert!(row["extra"][0].as_str().unwrap().starts_with("평가 실패: SyntaxError"));
        assert_eq!(gj::verdict_word(&row), "평가 실패, 되돌림");
        // a RoundEnd of a failed round survives the retry's JSON (no NaN)
        let end = RoundEnd { round: 3, verdict: EVAL_FAIL.into(), cand: 0.003, best: 0.003, row, ..Default::default() };
        let back: RoundEnd = serde_json::from_value(serde_json::to_value(&end).unwrap()).unwrap();
        assert_eq!(back.verdict, EVAL_FAIL);
        assert_eq!(RevertErr::Files("x".into()).to_string(), "x");
    }
}
