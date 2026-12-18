//! Item 4-61: server-owned evidence for an automatic research run.
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;

use crate::{AppState, Session, cut_chars, film, goal, normalize_path, now_ms_u64, random_token, strip_verbatim};
use crate::paperrun::PaperRun;

#[path = "paperloop.rs"]
mod research;
use research::{DataInput, Review, Verdict};
pub(super) use research::{FailureEvent, GateDataset, Question, StartDatasets, REVIEW_MISSING, provisional_end, write_failure};
#[path = "papersubmit.rs"]
mod submission;
pub(super) use submission::{Submission, write_claims_table};

/// Item 4-61 fix: safety caps only. A 7-day run at the observed pace writes about 4,400 rows (about
/// 15 MB of state), so these stop only a broken loop that keeps adding records. Deleted rows and failed
/// fetches stay in the record and count, because the caps bound the state file.
const MAX_ROWS: usize = 100_000;
const MAX_SOURCES: usize = 100_000;
const ROWS_FULL: &str = "주장-근거 표 기록이 안전선(10만 행)에 닿았습니다.";
const SOURCES_FULL: &str = "원문 기록이 안전선(10만 개)에 닿았습니다.";

/// Why one more row cannot go in (`extra` rows are already promised to a running lock).
fn rows_full(run: &PaperRun, extra: usize) -> Option<&'static str> {
    (run.claims.len() + extra >= MAX_ROWS).then_some(ROWS_FULL)
}

/// Why a new source cannot be fetched. A retry of a failed source replaces its record.
fn sources_full(run: &PaperRun, retry: bool) -> Option<&'static str> {
    (!retry && run.sources.len() >= MAX_SOURCES).then_some(SOURCES_FULL)
}

/// Item 4-61 fix: a full safety cap, if any, and whether nothing can move the run on (rows full:
/// no lock or result row can go in). With only sources full, saved sources still allow work.
pub(super) fn limit_full(run: &PaperRun) -> Option<(&'static str, bool)> {
    rows_full(run, 0).map(|full| (full, true)).or_else(|| sources_full(run, false).map(|full| (full, false)))
}

/// Item 4-61 fix: a number that grows whenever a server tool changes the run's record
/// (rows, sources, questions, locks, judgments, submissions). Every part only grows.
pub(super) fn progress_mark(run: &PaperRun) -> u64 {
    let judged: usize = run.criteria.iter().map(|c| c.reviews.len() + c.attempts.len() + usize::from(c.judgment.is_some())).sum();
    let kept = run.sources.iter().filter(|s| s.ok).count();
    // Failed fetches are not progress: a run with a full table could keep resetting the count with them.
    let counts = kept + run.criteria.len() + run.questions.len() + run.judged_holdouts.len() + judged;
    run.table_version.saturating_add(counts as u64).saturating_add(run.submission.as_ref().map_or(0, |s| s.at()))
}

/// Test helper: `live` kept rows and `deleted` deleted rows, plus `ok`/`failed` sources.
#[cfg(test)]
pub(super) fn fill_for_test(run: &mut PaperRun, live: usize, deleted: usize, ok: usize, failed: usize) {
    for i in 0..live + deleted {
        let mut row = Row::new(Kind::Quote, format!("row {i}"));
        row.deleted = i >= live;
        add_row(run, row);
    }
    for i in 0..ok + failed {
        let source: Source = serde_json::from_value(json!({
            "id": format!("s{}", run.sources.len() + 1), "input": format!("https://example.org/{i}"), "via": "direct",
            "ok": i < ok, "status": if i < ok { 200 } else { 403 }, "finalUrl": "", "contentType": "", "words": 0,
            "bodySha256": "", "textSha256": "", "fetchedAt": 0, "attempts": []
        })).unwrap();
        run.sources.push(source);
    }
}
const MAX_BODY: usize = 100 * 1024 * 1024;
const BOT_MARKERS: [&str; 7] = ["just a moment", "잠시만 기다리십시오", "verify you are human", "captcha",
    "are you a robot", "attention required", "cf-challenge"];
pub(super) const STOPPED: &str = "중단했습니다.";
const READ_ERROR: &str = "근거 파일을 읽지 못했습니다.";
const WRITE_ERROR: &str = "근거 파일을 저장하지 못했습니다.";
const HOLDOUT_CHANGED: &str = "보류 자료 바뀜";
const BOT_CHECK: &str = "봇 확인 화면";
pub(super) const ONLY_STEP: &str = "자동 연구 단계에서만 쓸 수 있습니다.";
pub(super) const BUSY: &str = "다른 근거 작업이 진행 중입니다. 끝난 뒤 다시 부르세요.";

type Result<T> = std::result::Result<T, String>;
type Cancel = watch::Receiver<bool>;
type Hashes = BTreeMap<PathBuf, String>;
type Values = BTreeMap<String, f64>;
pub(super) type Reply = Result<String>;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Source {
    id: String,
    input: String,
    via: String,
    ok: bool,
    status: u16,
    final_url: String,
    content_type: String,
    words: usize,
    body_sha256: String,
    text_sha256: String,
    fetched_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    saved_at: Option<Value>,
    attempts: Vec<FetchAttempt>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct FetchAttempt {
    via: String,
    status: u16,
    note: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Quote {
    source: String,
    text: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct HoldoutInput {
    name: String,
    path: PathBuf,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Holdout {
    #[serde(flatten)]
    input: HoldoutInput,
    hash: String,
    files: u64,
    bytes: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
enum Op {
    #[serde(rename = "<")]
    Lt,
    #[serde(rename = "<=")]
    Le,
    #[serde(rename = ">")]
    Gt,
    #[serde(rename = ">=")]
    Ge,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
enum Than {
    Number(f64),
    Name(String),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct Condition {
    value: String,
    op: Op,
    than: Than,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LockInput {
    question: String,
    claim: String,
    limit_quote: Quote,
    reported_quote: Quote,
    holdout: HoldoutInput,
    command: String,
    scripts: Vec<PathBuf>,
    pass: Vec<Condition>,
    minutes: Option<i64>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum CriteriaStatus {
    Locked,
    Abandoned,
    Judged,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Criteria {
    id: String,
    status: CriteriaStatus,
    #[serde(flatten)]
    question: LockedQuestion,
    claim: String,
    limit_quote: Quote,
    reported_quote: Quote,
    holdout: Holdout,
    command: String,
    scripts: Vec<PathBuf>,
    script_hashes: Hashes,
    pass: Vec<Condition>,
    minutes: u64,
    locked_at: u64,
    #[serde(default)]
    already_used: Vec<String>,
    /// Item 4-61: holdout files appeared after the run started (downloaded or made by the run).
    /// Recorded for the report only: the plan's three "already used" lists decide provisional.
    #[serde(default, skip_serializing_if = "is_false")]
    new_during_run: bool,
    #[serde(default)]
    reviews: Vec<Review>,
    attempts: Vec<JudgeAttempt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    judgment: Option<Judgment>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
enum LockedQuestion {
    Linked { question: String, #[serde(rename = "questionText")] text: String },
    Standalone { question: String },
}

impl LockedQuestion {
    fn id(&self) -> Option<&str> {
        match self {
            Self::Linked { question, .. } => Some(question),
            Self::Standalone { .. } => None,
        }
    }

    fn text(&self) -> &str {
        match self {
            Self::Linked { text, .. } => text,
            Self::Standalone { question } => question,
        }
    }
}

impl Criteria {
    fn passed(&self) -> bool {
        self.status == CriteriaStatus::Judged && self.judgment.as_ref().is_some_and(|j| j.pass)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct JudgeAttempt {
    at: u64,
    error: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    script_hashes: Hashes,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Judgment {
    at: u64,
    values: Values,
    pass: bool,
    script_hashes: Hashes,
    output: PathBuf,
    #[serde(default, skip_serializing_if = "is_false")]
    provisional: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    review_missing: bool,
}

fn is_false(value: &bool) -> bool { !value }

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct JudgedHoldout {
    #[serde(flatten)]
    input: HoldoutInput,
    hash: String,
    criteria: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Criteria,
    Result,
    Quote,
    Guide,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Row {
    id: String,
    kind: Kind,
    sentence: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    criteria: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quote: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    inputs: Vec<PathBuf>,
    /// Item 4-61: input contents fixed when the row was added (before the judgment).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    input_hashes: Hashes,
    pass: Vec<Condition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    minutes: Option<u64>,
    added_at: u64,
    deleted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    deleted_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    check: Option<Check>,
}

impl Row {
    fn new(kind: Kind, sentence: String) -> Self {
        Self {
            id: String::new(), kind, sentence, criteria: None, source: None, quote: None,
            command: None, inputs: Vec::new(), input_hashes: Hashes::new(), pass: Vec::new(), minutes: None, added_at: now_ms_u64(),
            deleted: false, deleted_at: None, check: None,
        }
    }

    fn citation(&self) -> (&str, &str) {
        (self.source.as_deref().unwrap_or_default(), self.quote.as_deref().unwrap_or_default())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Check {
    at: u64,
    ok: bool,
    values: Values,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    input_hashes: Hashes,
    #[serde(default, skip_serializing_if = "is_false")]
    provisional: bool,
}

impl Check {
    fn new(ok: bool, error: Option<String>) -> Self {
        Self { at: now_ms_u64(), ok, values: Values::new(), error, input_hashes: Hashes::new(), provisional: false }
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub(super) enum ClaimInput {
    Add { #[serde(flatten)] row: NewRow },
    Delete { row: String },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(super) enum NewRow {
    Result { sentence: String, criteria: String, command: String, inputs: Vec<PathBuf>, pass: Vec<Condition>, minutes: Option<i64> },
    Quote { sentence: String, source: String, quote: String },
    Guide { sentence: String, source: String, quote: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceArgs {
    url: Option<String>,
    doi: Option<String>,
    guide: Option<String>,
}

pub(super) enum Input {
    Source(SourceInput),
    Data(DataInput),
    Lock(LockInput),
    Judge(String),
    Claim(ClaimInput),
    Check,
    Submit(submission::SubmitInput),
}

pub(super) enum SourceInput {
    Url(String),
    Doi(String),
    Guide(String),
}

impl SourceInput {
    fn as_str(&self) -> &str {
        match self {
            Self::Url(s) | Self::Doi(s) | Self::Guide(s) => s,
        }
    }
}

pub(super) const TOOL_NAMES: [&str; 7] = ["paper_source", "paper_data", "paper_lock", "paper_judge", "paper_claim", "paper_check", "paper_submit"];

impl Input {
    pub(super) fn parse(name: &str, args: &Value) -> Result<Self> {
        let invalid = || format!("{name} 인수를 확인하세요.");
        match name {
            "paper_source" => {
                if !args.as_object().is_some_and(|obj| obj.len() == 1) {
                    return Err(invalid());
                }
                let args: SourceArgs = serde_json::from_value(args.clone()).map_err(|_| invalid())?;
                let input = match (args.url, args.doi, args.guide) {
                    (Some(url), None, None) if web_host(&url).is_some() => SourceInput::Url(url),
                    (None, Some(doi), None) if doi.starts_with("10.") && !doi.chars().any(char::is_whitespace) => SourceInput::Doi(doi),
                    (None, None, Some(guide)) if guide_slug(&guide) => SourceInput::Guide(guide),
                    _ => return Err(invalid()),
                };
                Ok(Self::Source(input))
            }
            "paper_lock" => serde_json::from_value(args.clone()).map(Self::Lock).map_err(|_| invalid()),
            "paper_data" => serde_json::from_value(args.clone()).map(Self::Data).map_err(|_| invalid()),
            "paper_judge" => args.get("criteria").and_then(Value::as_str).map(|id| Self::Judge(id.into())).ok_or_else(invalid),
            "paper_claim" => serde_json::from_value(args.clone()).map(Self::Claim).map_err(|_| invalid()),
            "paper_check" if args.is_null() || args.as_object().is_some_and(|obj| obj.is_empty()) => Ok(Self::Check),
            "paper_submit" => serde_json::from_value(args.clone()).map(Self::Submit).map_err(|_| invalid()),
            _ => Err(invalid()),
        }
    }
}

pub(super) fn tools() -> [Value; 7] {
    let string = json!({"type": "string"});
    let files = |min| json!({"type": "array", "items": string, "minItems": min, "maxItems": 20});
    let minutes = json!({"type": "integer", "description": "Command timeout, default 30 minutes, clamped to 1–240."});
    let quote = json!({"type": "object", "properties": {"source": string, "text": string}, "required": ["source", "text"]});
    let pass = json!({"type": "array", "minItems": 1, "maxItems": 5, "items": {
        "type": "object", "required": ["value", "op", "than"], "properties": {
            "value": string, "op": {"enum": ["<", "<=", ">", ">="]},
            "than": {"anyOf": [{"type": "number"}, string]}
        }
    }});
    let tool = |name, description, properties, required: &[&str]| json!({
        "name": name, "description": description,
        "inputSchema": {"type": "object", "properties": properties, "required": required}
    });
    [
        tool("paper_source", "Fetch and save source text during this paper step. Supply exactly one URL, DOI, or saved guide slug. If busy with this request, call again with the same arguments.",
            json!({"url": string, "doi": string, "guide": string}), &[]),
        tool("paper_data", "Check the files or folders needed for a one-line research question. Use drop to give a one-line reason to drop it. If in progress, call again with the same arguments.",
            json!({"question": string, "drop": string, "datasets": {"type": "array", "minItems": 1, "maxItems": 10,
                "items": {"type": "object", "properties": {"name": string, "path": string}, "required": ["name", "path"]}}}),
            &["question", "datasets"]),
        tool("paper_lock", "Lock the question and criteria before computing. Quote the source limitation and its reported value. The judgment command must use {holdout}. Conditions compare named outputs with numbers or other named outputs. If in progress, call again with the same arguments.",
            json!({"question": string, "claim": string, "limitQuote": quote, "reportedQuote": quote,
                "holdout": {"type": "object", "properties": {"name": string, "path": string}, "required": ["name", "path"]},
                "command": string, "scripts": files(1), "pass": pass, "minutes": minutes}),
            &["question", "claim", "limitQuote", "reportedQuote", "holdout", "command", "scripts", "pass"]),
        tool("paper_judge", "Run the locked holdout judgment on the server. Emit named values as name=value or a JSON object. The first run with a named value is final. If in progress, call again with the same arguments.",
            json!({"criteria": string}), &["criteria"]),
        tool("paper_claim", "Add or delete a claim–evidence row. Before judgment, add result rows with sentence, criteria, command, inputs (list the scripts and data files; their contents are fixed when the row is added), and pass conditions. The command may use {holdout} for its criteria's holdout. Quote and guide rows require sentence, source, and quote. Delete by row ID.",
            json!({"action": {"enum": ["add", "delete"]}, "row": string, "kind": {"enum": ["result", "quote", "guide"]},
                "sentence": string, "criteria": string, "command": string, "inputs": files(0), "pass": pass,
                "minutes": minutes, "source": string, "quote": string}), &["action"]),
        tool("paper_check", "Check all live claim–evidence rows on the server before requesting success. If in progress, call again with the same arguments.",
            json!({}), &[]),
        tool("paper_submit", "Register a submission package or draft. Use an official guide source with a guide row. Supply the editable DOCX or TeX, its PDF, and a Markdown report. If in progress, call again with the same arguments.",
            json!({"journal": string, "guide": string, "manuscript": string, "pdf": string, "report": string,
                "figures": {"type": "array", "items": string, "maxItems": 50}, "code": files(0)}),
            &["journal", "guide", "manuscript", "pdf", "report"]),
    ]
}

/// The watch value also survives a waiter going away before the tool reply is delivered.
#[derive(Clone)]
pub(super) struct Job {
    pub key: String,
    pub started: Instant,
    pub result: watch::Receiver<Option<Reply>>,
    pub reserves_row: bool,
    pub returned: Arc<AtomicBool>,
}

impl Job {
    pub(super) fn running(&self) -> bool {
        self.result.borrow().is_none() && self.result.has_changed().is_ok()
    }

    pub(super) async fn wait(mut self, deadline: tokio::time::Instant) -> Reply {
        match tokio::time::timeout_at(deadline, self.result.wait_for(Option::is_some)).await {
            Ok(Ok(result)) => {
                self.returned.store(true, Ordering::Relaxed);
                result.clone().expect("finished evidence job")
            }
            Ok(Err(_)) => {
                self.returned.store(true, Ordering::Relaxed);
                Err("근거 작업을 마치지 못했습니다.".into())
            }
            Err(_) => Ok(format!("진행 중입니다 ({}초 경과). 같은 인수로 다시 부르세요.", self.started.elapsed().as_secs())),
        }
    }
}

pub(super) fn job_key(tool: &str, args: &Value) -> String {
    fn canonical(value: &Value) -> Value {
        match value {
            Value::Object(obj) => {
                let fields: BTreeMap<_, _> = obj.iter().map(|(k, v)| (k.clone(), canonical(v))).collect();
                Value::Object(fields.into_iter().collect())
            }
            Value::Array(list) => Value::Array(list.iter().map(canonical).collect()),
            _ => value.clone(),
        }
    }
    digest(format!("{tool}\n{}", canonical(args)).as_bytes())
}

pub(super) fn wait_time() -> Duration {
    let ms = std::env::var("LABDESK_PAPER_WAIT_MS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(40_000);
    Duration::from_millis(ms.clamp(1, 40_000))
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn cancelled(cancel: &Cancel) -> Result<()> {
    if *cancel.borrow() { Err(STOPPED.into()) } else { Ok(()) }
}

fn one_line(s: &str) -> bool {
    !s.trim().is_empty() && !s.contains(['\n', '\r'])
}

fn check_conditions(pass: &[Condition]) -> Result<()> {
    if !(1..=5).contains(&pass.len()) || pass.iter().any(|c| {
        c.value.trim().is_empty() || matches!(&c.than, Than::Name(name) if name.trim().is_empty())
    }) {
        return Err("판정식의 값 이름과 조건 수를 확인하세요.".into());
    }
    Ok(())
}

fn conditions_pass(pass: &[Condition], values: &Values) -> bool {
    pass.iter().all(|c| {
        let Some(&value) = values.get(&c.value) else { return false };
        let than = match &c.than {
            Than::Number(number) => *number,
            Than::Name(name) => match values.get(name) {
                Some(&number) => number,
                None => return false,
            },
        };
        match c.op {
            Op::Lt => value < than,
            Op::Le => value <= than,
            Op::Gt => value > than,
            Op::Ge => value >= than,
        }
    })
}

fn minutes(value: Option<i64>) -> u64 {
    value.unwrap_or(30).clamp(1, 240) as u64
}

fn command_timeout(run: &PaperRun, minutes: u64) -> Duration {
    let remaining = run.ends_at.saturating_sub(now_ms_u64()).max(60_000);
    Duration::from_millis(remaining.min(minutes * 60_000))
}

#[cfg(windows)]
mod windows_job {
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::ptr::null;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> RawHandle;
        fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
        fn TerminateJobObject(job: RawHandle, exit_code: u32) -> i32;
    }

    pub(super) struct Job(OwnedHandle);

    impl Job {
        pub(super) fn attach(child: &tokio::process::Child) -> Option<Self> {
            let process = child.raw_handle()?;
            // The child owns its process handle; an unnamed job returns a new handle for us.
            let raw = unsafe { CreateJobObjectW(null(), null()) };
            if raw.is_null() {
                return None;
            }
            let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
            (unsafe { AssignProcessToJobObject(handle.as_raw_handle(), process) } != 0).then_some(Self(handle))
        }

        pub(super) fn terminate(&self) -> bool {
            // The job handle remains valid for the call and contains only our command tree.
            unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) != 0 }
        }
    }
}

async fn run_program(mut cmd: Command, stdin: Option<&[u8]>, stdout: Option<std::fs::File>, timeout: Duration, mut cancel: Cancel) -> Result<Output> {
    cancelled(&cancel)?;
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(stdout.map(Stdio::from).unwrap_or_else(Stdio::piped))
        .stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|_| "명령을 시작하지 못했습니다.")?;
    let pid = child.id().unwrap_or(0);
    #[cfg(windows)]
    let job = windows_job::Job::attach(&child);
    let input = child.stdin.take();
    let work = async move {
        if let Some(mut pipe) = input {
            let _ = pipe.write_all(stdin.unwrap_or_default()).await;
            drop(pipe);
        }
        child.wait_with_output().await.map_err(|_| "명령 출력을 읽지 못했습니다.".into())
    };
    tokio::pin!(work);
    let error = tokio::select! {
        biased;
        _ = cancel.wait_for(|v| *v) => STOPPED,
        _ = tokio::time::sleep(timeout) => "시간 초과",
        result = &mut work => return result,
    };
    if pid > 0 {
        #[cfg(windows)]
        if !job.as_ref().is_some_and(windows_job::Job::terminate) {
            film::kill_tree(pid).await;
        }
        #[cfg(unix)]
        {
            let _ = Command::new("kill").args(["-KILL", "--", &format!("-{pid}")])
                .stdout(Stdio::null()).stderr(Stdio::null()).status().await;
        }
    }
    Err(error.into())
}

fn shell(command: &str, folder: &Path) -> Command {
    let command = goal::fill_slot(command, "dir", &folder.to_string_lossy());
    #[cfg(windows)]
    let mut cmd = {
        let mut cmd = Command::new("cmd");
        cmd.args(["/d", "/s", "/c"]).raw_arg(format!("\"{command}\""));
        cmd
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(command);
        cmd
    };
    cmd.current_dir(folder).envs([
        ("PYTHONIOENCODING", "utf-8"), ("PYTHONUTF8", "1"), ("PYTHONHASHSEED", "0"), ("LABDESK_SEED", "0"),
    ]);
    cmd
}

fn stderr_tail(output: &Output) -> String {
    let err = match std::str::from_utf8(&output.stderr) {
        Ok(text) => std::borrow::Cow::Borrowed(text),
        Err(_) => encoding_rs::EUC_KR.decode(&output.stderr).0,
    };
    let mut lines: Vec<_> = err.lines().rev().filter(|l| !l.trim().is_empty()).take(6).collect();
    lines.reverse();
    cut_chars(&lines.join(" | "), 1600)
}

fn pass_names(pass: &[Condition]) -> BTreeSet<&str> {
    let mut names = BTreeSet::new();
    for c in pass {
        names.insert(c.value.as_str());
        if let Than::Name(name) = &c.than {
            names.insert(name);
        }
    }
    names
}

fn output_values(out: &str, names: &BTreeSet<&str>) -> Values {
    names.iter().filter_map(|&name| goal::parse_named_metric(out, &[name]).map(|v| (name.into(), v))).collect()
}

async fn file_values(path: &Path, pass: &[Condition], cancel: &Cancel) -> Result<Values> {
    let file = fs::File::open(path).await.map_err(|_| READ_ERROR)?;
    let mut lines = BufReader::new(file).split(b'\n');
    let names = pass_names(pass);
    let mut values = Values::new();
    while let Some(line) = lines.next_segment().await.map_err(|_| READ_ERROR)? {
        cancelled(cancel)?;
        // A later non-finite line must not erase an earlier finite value.
        values.extend(output_values(&String::from_utf8_lossy(&line), &names).into_iter().filter(|(_, v)| v.is_finite()));
    }
    Ok(values)
}

async fn read_hash(path: &Path, copy: Option<&Path>, cancel: &Cancel) -> Result<(String, u64)> {
    read_hash_prefix(path, copy, 0, None, cancel).await.map(|(hash, bytes, _)| (hash, bytes))
}

async fn read_hash_prefix(path: &Path, copy: Option<&Path>, prefix_len: usize, limit: Option<(u64, &str)>,
    cancel: &Cancel) -> Result<(String, u64, Vec<u8>)> {
    cancelled(cancel)?;
    let mut file = fs::File::open(path).await.map_err(|_| READ_ERROR)?;
    let mut output = if let Some(path) = copy {
        let mut options = fs::OpenOptions::new();
        options.write(true);
        if limit.is_some() { options.create_new(true); } else { options.create(true).truncate(true); }
        Some(options.open(path).await.map_err(|_| WRITE_ERROR)?)
    } else {
        None
    };
    let mut hash = Sha256::new();
    let mut bytes = 0;
    let mut prefix = Vec::new();
    let mut buf = vec![0; 256 * 1024];
    loop {
        cancelled(cancel)?;
        let n = file.read(&mut buf).await.map_err(|_| READ_ERROR)?;
        if n == 0 {
            break;
        }
        bytes += n as u64;
        if let Some((max, error)) = limit && bytes > max {
            return Err(error.into());
        }
        hash.update(&buf[..n]);
        let keep = n.min(prefix_len - prefix.len());
        prefix.extend_from_slice(&buf[..keep]);
        if let Some(output) = &mut output {
            output.write_all(&buf[..n]).await.map_err(|_| WRITE_ERROR)?;
        }
    }
    if let Some(output) = &mut output {
        output.flush().await.map_err(|_| WRITE_ERROR)?;
    }
    Ok((format!("{:x}", hash.finalize()), bytes, prefix))
}

async fn resolve_file(folder: &Path, path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(folder.join(path)).map_err(|_| READ_ERROR)?;
    if !path.as_os_str().is_empty() && path.to_str().is_some() && fs::metadata(&path).await.is_ok_and(|m| m.is_file()) {
        Ok(path)
    } else {
        Err(format!("파일이 없습니다: {}", path.display()))
    }
}

async fn resolve_files(folder: &Path, paths: &[PathBuf], cancel: &Cancel) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for path in paths {
        cancelled(cancel)?;
        files.push(resolve_file(folder, path).await?);
    }
    Ok(files)
}

async fn file_hashes(files: &[PathBuf], copy_dir: Option<&Path>, cancel: &Cancel) -> Result<Hashes> {
    let mut hashes = Hashes::new();
    for (index, file) in files.iter().enumerate() {
        let copy = if let Some(dir) = copy_dir {
            let dir = dir.join((index + 1).to_string());
            fs::create_dir_all(&dir).await.map_err(|_| WRITE_ERROR)?;
            Some(dir.join(file.file_name().ok_or(READ_ERROR)?))
        } else {
            None
        };
        hashes.insert(file.clone(), read_hash(file, copy.as_deref(), cancel).await?.0);
    }
    Ok(hashes)
}

async fn resolved(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).await.map(strip_verbatim).map_err(|_| READ_ERROR.into())
}

fn inside(path: &Path, folder: &Path) -> bool {
    let path = normalize_path(path, "");
    let folder = normalize_path(folder, "");
    crate::inside(&path, &folder)
}

async fn holdout_hash(input: HoldoutInput, evidence: &Path, started_at: u64, cancel: &Cancel) -> Result<(Holdout, bool)> {
    let meta = fs::metadata(&input.path).await.map_err(|_| READ_ERROR)?;
    if meta.is_file() {
        let (hash, bytes) = read_hash(&input.path, None, cancel).await?;
        return Ok((Holdout { input, hash, files: 1, bytes }, research::modified_ms(&meta).is_some_and(|at| at >= started_at)));
    }
    if !meta.is_dir() {
        return Err(READ_ERROR.into());
    }
    let mut hash = Sha256::new();
    let mut files = 0;
    let mut bytes = 0;
    let mut recent = false;
    let mut sorted = BTreeMap::new();
    let mut dirs = vec![(input.path.clone(), vec![input.path.clone()])];
    while let Some((dir, ancestors)) = dirs.pop() {
        cancelled(cancel)?;
        let mut entries = fs::read_dir(dir).await.map_err(|_| READ_ERROR)?;
        while let Some(entry) = entries.next_entry().await.map_err(|_| READ_ERROR)? {
            cancelled(cancel)?;
            let path = entry.path();
            let real = resolved(&path).await?;
            if inside(&real, evidence) {
                return Err("근거 폴더를 보류 자료로 쓸 수 없습니다.".into());
            }
            let meta = fs::metadata(&path).await.map_err(|_| READ_ERROR)?;
            if meta.is_dir() {
                if ancestors.iter().any(|p| inside(&real, p) && inside(p, &real)) {
                    return Err("보류 자료 폴더에 순환 링크가 있습니다.".into());
                }
                let mut parents = ancestors.clone();
                parents.push(real);
                dirs.push((path, parents));
            } else if meta.is_file() {
                recent |= research::modified_ms(&meta).is_some_and(|at| at >= started_at);
                let rel = path.strip_prefix(&input.path).map_err(|_| READ_ERROR)?;
                let rel = rel.components().map(|part| part.as_os_str().to_str().ok_or(READ_ERROR))
                    .collect::<std::result::Result<Vec<_>, _>>()?.join("/");
                sorted.insert(rel, path);
            } else {
                return Err(READ_ERROR.into());
            }
        }
    }
    for (path, file) in sorted {
        let (file_hash, len) = read_hash(&file, None, cancel).await?;
        hash.update(path);
        hash.update(b"\0");
        hash.update(file_hash);
        hash.update(b"\n");
        files += 1;
        bytes += len;
    }
    Ok((Holdout { input, hash: format!("{:x}", hash.finalize()), files, bytes }, recent))
}

fn ignored_quote_char(c: char) -> bool {
    matches!(c, '\u{00ad}' | '\u{200b}'..='\u{200d}' | '\u{feff}')
}

fn normalize_quote(text: &str, keep_hyphen: bool) -> String {
    let mut chars = text.chars().peekable();
    let mut result = String::new();
    let mut space = false;
    let mut letter = false;
    while let Some(c) = chars.next() {
        let piece = match c {
            c if ignored_quote_char(c) => continue,
            'ﬀ' => "ff", 'ﬁ' => "fi", 'ﬂ' => "fl", 'ﬃ' => "ffi", 'ﬄ' => "ffl", 'ﬅ' | 'ﬆ' => "st",
            '‘' | '’' | '‚' | '′' => "'",
            '“' | '”' | '„' | '″' => "\"",
            '-' | '‐' | '‑' | '‒' | '–' | '—' | '−' => {
                if letter && !space && chars.peek().is_some_and(|&c| c.is_whitespace() || ignored_quote_char(c)) {
                    let mut ahead = chars.clone();
                    let mut line_break = false;
                    while let Some(c) = ahead.next_if(|&c| c.is_whitespace() || ignored_quote_char(c)) {
                        line_break |= matches!(c, '\r' | '\n' | '\u{0085}' | '\u{2028}' | '\u{2029}');
                    }
                    if line_break && ahead.peek().is_some_and(|c| c.is_alphabetic()) {
                        chars = ahead;
                        if !keep_hyphen { continue; }
                    }
                }
                "-"
            }
            c if c.is_whitespace() => { space = !result.is_empty(); continue; }
            c => {
                if space { result.push(' '); }
                result.push(c);
                space = false;
                letter = c.is_alphabetic();
                continue;
            }
        };
        if space { result.push(' '); }
        result.push_str(piece);
        space = false;
        letter = piece.ends_with(char::is_alphabetic);
    }
    result
}

fn normalized_citation(quote: &str) -> Result<String> {
    let quote = normalize_quote(quote, false);
    match quote.chars().count() {
        0..=19 => Err("인용구가 너무 짧습니다".into()),
        20..=2_000 => Ok(quote),
        _ => Err("인용구가 너무 깁니다".into()),
    }
}

async fn match_quote(run: &PaperRun, evidence: &Path, source: &str, quote: &str, cancel: &Cancel) -> Result<()> {
    let quote = normalized_citation(quote)?;
    let record = run.sources.iter().find(|s| s.id == source && s.ok).ok_or("원문을 받지 못한 자료입니다")?;
    let text_file = evidence.join("sources").join(&record.id).join("text.txt");
    let mut file = fs::File::open(&text_file).await.map_err(|_| "원문 파일이 바뀌었습니다")?;
    let mut text = Vec::new();
    let mut hash = Sha256::new();
    let mut buf = vec![0; 256 * 1024];
    loop {
        cancelled(cancel)?;
        let n = file.read(&mut buf).await.map_err(|_| "원문 파일이 바뀌었습니다")?;
        if n == 0 { break; }
        hash.update(&buf[..n]);
        text.extend_from_slice(&buf[..n]);
    }
    if format!("{:x}", hash.finalize()) != record.text_sha256 {
        return Err("원문 파일이 바뀌었습니다".into());
    }
    let task = tokio::task::spawn_blocking(move || {
        let text = String::from_utf8_lossy(&text);
        normalize_quote(&text, false).contains(&quote) || normalize_quote(&text, true).contains(&quote)
    });
    let mut cancel = cancel.clone();
    let found = tokio::select! {
        biased;
        _ = cancel.wait_for(|v| *v) => return Err(STOPPED.into()),
        found = task => found.map_err(|_| READ_ERROR)?,
    };
    if found { Ok(()) } else { Err("원문에서 찾지 못했습니다".into()) }
}

fn guide_slug(s: &str) -> bool {
    (1..=80).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(super) async fn guide_slugs(data: &Path) -> Vec<String> {
    let Ok(mut dirs) = fs::read_dir(data.join("journal-guides")).await else { return Vec::new() };
    let mut slugs = Vec::new();
    while let Ok(Some(entry)) = dirs.next_entry().await {
        if let Some(slug) = entry.file_name().to_str().and_then(|s| s.strip_suffix(".txt"))
            && guide_slug(slug) && entry.file_type().await.is_ok_and(|t| t.is_file())
        {
            slugs.push(slug.to_owned());
        }
    }
    slugs.sort();
    slugs
}

fn web_host(url: &str) -> Option<&str> {
    if url.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    let (host, port) = if let Some(ip) = authority.strip_prefix('[') {
        let (ip, suffix) = ip.split_once(']')?;
        ip.parse::<std::net::Ipv6Addr>().ok()?;
        (ip, if suffix.is_empty() { None } else { Some(suffix.strip_prefix(':')?) })
    } else {
        let (host, port) = authority.split_once(':').map_or((authority, None), |(h, p)| (h, Some(p)));
        if host.is_empty() || host.chars().any(|c| c.is_ascii() && !c.is_ascii_alphanumeric() && !matches!(c, '.' | '-' | '_')) {
            return None;
        }
        (host, port)
    };
    if let Some(port) = port {
        port.parse::<u16>().ok()?;
    }
    Some(host)
}

fn private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            ip.is_private() || ip.is_loopback() || ip.is_link_local() || a == 0 || a >= 224
                || a == 100 && (64..=127).contains(&b)
                || a == 192 && (b == 0 || b == 88 && c == 99)
                || a == 198 && (b == 18 || b == 19)
        }
        IpAddr::V6(ip) => ip.to_ipv4().map_or_else(
            || ip.is_loopback() || ip.is_unspecified() || ip.is_unique_local() || ip.is_unicast_link_local() || ip.is_multicast(),
            |ip: Ipv4Addr| private_ip(ip.into()),
        ),
    }
}

async fn browser_allowed(url: &str, override_program: bool, cancel: &mut Cancel) -> bool {
    let Some(host) = web_host(url) else { return false };
    if override_program {
        return true;
    }
    let host = host.trim_end_matches('.');
    if let Ok(ip) = host.parse::<IpAddr>() {
        return !private_ip(ip);
    }
    // Curl accepts shortened and non-decimal IPv4 syntax too.
    let numeric = |part: &str| part.bytes().all(|b| b.is_ascii_digit())
        || part.to_ascii_lowercase().strip_prefix("0x").is_some_and(|p| p.bytes().all(|b| b.is_ascii_hexdigit()));
    if !host.contains('.') || host.split('.').all(numeric) {
        return false;
    }
    let dns = tokio::net::lookup_host((host, 80));
    tokio::select! {
        _ = cancel.wait_for(|v| *v) => false,
        resolved = tokio::time::timeout(Duration::from_secs(10), dns) => {
            resolved.is_ok_and(|r| r.is_ok_and(|mut ips| {
                ips.next().is_some_and(|ip| !private_ip(ip.ip())) && ips.all(|ip| !private_ip(ip.ip()))
            }))
        }
    }
}

fn doi_path(doi: &str) -> String {
    let mut path = String::new();
    for b in doi.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'~' | b'/') {
            path.push(char::from(b));
        } else {
            path.push_str(&format!("%{b:02X}"));
        }
    }
    path
}

fn bot_check(title: &str, text: &str) -> bool {
    let first: String = text.chars().take(2_000).collect();
    [title.to_lowercase(), first.to_lowercase()].iter().any(|s| BOT_MARKERS.iter().any(|word| s.contains(word)))
}

fn tag_end(html: &str) -> Option<usize> {
    let mut quote = None;
    for (i, b) in html.bytes().enumerate() {
        match quote {
            Some(q) if q == b => quote = None,
            None if matches!(b, b'\'' | b'"') => quote = Some(b),
            None if b == b'>' => return Some(i),
            _ => {}
        }
    }
    None
}

fn closing_tag(lower: &str, name: &str, start: usize) -> Option<usize> {
    let pattern = format!("</{name}");
    lower.get(start..)?.match_indices(&pattern).map(|(i, _)| start + i).find(|&i| {
        lower.as_bytes().get(i + pattern.len()).is_some_and(|b| *b == b'>' || b.is_ascii_whitespace())
    })
}

fn decode_entity(entity: &str) -> Option<char> {
    Some(match entity {
        "amp" => '&', "lt" => '<', "gt" => '>', "quot" => '"', "apos" => '\'', "nbsp" => '\u{00a0}',
        "ndash" => '–', "mdash" => '—', "lsquo" => '‘', "rsquo" => '’', "ldquo" => '“', "rdquo" => '”',
        "hellip" => '…', "minus" => '−', "times" => '×', "deg" => '°', "plusmn" => '±', "micro" => 'µ',
        s if s.starts_with("#x") || s.starts_with("#X") => char::from_u32(u32::from_str_radix(&s[2..], 16).ok()?)?,
        s if s.starts_with('#') => char::from_u32(s[1..].parse().ok()?)?,
        _ => return None,
    })
}

fn push_html_text(out: &mut String, text: &str) {
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        out.push_str(before);
        if let Some(end) = after.as_bytes().iter().take(15).position(|b| *b == b';')
            && let Some(entity) = decode_entity(&after[..end])
        {
            out.push(entity);
            rest = &after[end + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
}

fn html_text(html: &str) -> (String, String) {
    let lower = html.to_ascii_lowercase();
    let mut text = String::new();
    let mut title = String::new();
    let mut cursor = 0;
    while let Some((before, after)) = html[cursor..].split_once('<') {
        push_html_text(&mut text, before);
        let start = cursor + before.len();
        if let Some(comment) = after.strip_prefix("!--") {
            let Some(end) = comment.find("-->") else { return (text, title) };
            cursor = start + 1 + 3 + end + 3;
            text.push(' ');
            continue;
        }
        let tag = after.trim_start_matches('/');
        if !tag.as_bytes().first().is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'!' | b'?')) {
            text.push('<');
            cursor = start + 1;
            continue;
        }
        let Some(end) = tag_end(after) else { return (text, title) };
        cursor = start + end + 2;
        let name_end = tag.bytes().take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b':').count();
        let name = tag[..name_end].to_ascii_lowercase();
        if !after.starts_with('/') && !after[..end].trim_end().ends_with('/') {
            if matches!(name.as_str(), "script" | "style" | "noscript" | "svg") {
                let Some(close) = closing_tag(&lower, &name, cursor) else { return (text, title) };
                let Some(close_end) = tag_end(&html[close..]) else { return (text, title) };
                cursor = close + close_end + 1;
            } else if name == "title" && title.is_empty()
                && let Some(close) = closing_tag(&lower, "title", cursor)
            {
                push_html_text(&mut title, &html[cursor..close]);
            }
        }
        text.push(if matches!(name.as_str(), "p" | "div" | "br" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "tr" | "section" | "article" | "table") { '\n' } else { ' ' });
    }
    push_html_text(&mut text, &html[cursor..]);
    (text.trim().into(), title)
}

#[derive(Default)]
struct Fetched {
    status: u16,
    url: String,
    content_type: String,
    body: Vec<u8>,
    text: String,
    ext: &'static str,
    words: usize,
    ok: bool,
    note: &'static str,
    fallback: bool,
    saved_at: Option<Value>,
}

fn extension(content_type: &str, body: &[u8]) -> &'static str {
    let content_type = content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    if body.starts_with(b"%PDF") || content_type == "application/pdf" { "pdf" }
    else if matches!(content_type.as_str(), "text/html" | "application/xhtml+xml") { "html" }
    else if content_type.ends_with("/json") || content_type.ends_with("+json") { "json" }
    else if content_type.ends_with("/xml") || content_type.ends_with("+xml") { "xml" }
    else if content_type.starts_with("text/") { "txt" }
    else { "bin" }
}

async fn pdf_text(folder: &Path, body: &[u8], data: &Path, cancel: &Cancel) -> Result<String> {
    fs::write(folder.join("convert.pdf"), body).await.map_err(|_| WRITE_ERROR)?;
    convert_pdf(folder, data, cancel).await
}

async fn convert_pdf(folder: &Path, data: &Path, cancel: &Cancel) -> Result<String> {
    let text = folder.join("convert.txt");
    let programs = film::which("pdftotext").into_iter().chain(
        [r"C:\Program Files\Git\ucrt64\bin\pdftotext.exe", r"C:\Program Files\Git\mingw64\bin\pdftotext.exe"]
            .into_iter().map(PathBuf::from).filter(|p| cfg!(windows) && p.is_file()),
    );
    let mut tried = BTreeSet::new();
    for path in programs.filter(|p| tried.insert(normalize_path(p, ""))) {
        for _ in 0..2 {
            cancelled(cancel)?;
            let mut cmd = Command::new(&path);
            cmd.current_dir(folder).args(["-enc", "UTF-8", "convert.pdf", "convert.txt"]);
            let result = run_program(cmd, None, None, Duration::from_secs(120), cancel.clone()).await;
            let Ok(output) = result else { break };
            if output.status.success() && let Ok(text) = fs::read_to_string(&text).await {
                return Ok(text);
            }
            // Item 4-61: Git's Windows converter can crash during startup. Retry once on that exit.
            if !cfg!(windows) || !output.status.code().is_some_and(|c| matches!(c as u32, 0xc0000005 | 0xc0000374)) {
                break;
            }
        }
    }
    // `-E` without `-I`: PyMuPDF is often a user-site package, which isolated mode hides. The
    // working folder is the server's own fetch folder, so its path entry is safe.
    // Item 4-62 stage 2: the Python 3 found on this PC (or set in the settings), not just `python`.
    let Ok(python) = super::pyfind::find_async(data).await else { return Err("PDF 글자 변환 실패".into()) };
    let mut cmd = python.command();
    cmd.args(["-E", "-c", "import sys\ntry:\n import pymupdf as pdf\nexcept ImportError:\n import fitz as pdf\nwith pdf.open(sys.argv[1]) as doc, open(sys.argv[2], 'w', encoding='utf-8') as out:\n for page in doc:\n  out.write(page.get_text() + '\\n')"])
        .current_dir(folder).args(["convert.pdf", "convert.txt"]);
    if run_program(cmd, None, None, Duration::from_secs(120), cancel.clone()).await.is_ok_and(|o| o.status.success()) {
        return fs::read_to_string(&text).await.map_err(|_| READ_ERROR.into());
    }
    Err("PDF 글자 변환 실패".into())
}

async fn convert(res: &mut Fetched, folder: &Path, secret: Option<&str>, data: &Path, cancel: &Cancel) {
    res.ext = extension(&res.content_type, &res.body);
    let mut bot = false;
    match res.ext {
        "pdf" if (200..300).contains(&res.status) => {
            // A keyed reply could embed its header in a PDF's compressed data.
            if secret.is_none() {
                match pdf_text(folder, &res.body, data, cancel).await {
                    Ok(text) => res.text = text,
                    Err(_) => res.note = "PDF 글자 변환 실패",
                }
            } else {
                res.note = "API 응답이 일반 텍스트가 아닙니다";
                res.body.clear();
            }
        }
        "html" => {
            let raw = String::from_utf8_lossy(&res.body);
            let (text, title) = html_text(&raw);
            // Normal pages often load captcha or Cloudflare scripts in <head>: judge by title and text.
            bot = bot_check(&title, &text);
            res.text = text;
        }
        "txt" | "json" | "xml" => res.text = String::from_utf8_lossy(&res.body).into_owned(),
        _ => {}
    }
    if secret.is_some_and(|s| res.text.contains(s)) {
        res.body.clear();
        res.text.clear();
        res.note = "API 응답을 저장할 수 없습니다";
    }
    res.words = res.text.split_whitespace().count();
    res.ok = (200..300).contains(&res.status) && res.note.is_empty() && !bot && res.words >= 50;
    if bot {
        res.note = "봇 확인 화면";
    } else if res.note.is_empty() && (200..300).contains(&res.status) && res.words < 50 {
        res.note = "받은 글자가 너무 적습니다";
    }
    res.fallback = matches!(res.status, 401 | 403 | 202)
        || res.note == "받은 글자가 너무 적습니다"
        || bot && res.status != 404 && res.status != 410 && res.status < 500;
}

async fn saved_guide(data: &Path, slug: &str) -> Fetched {
    let folder = data.join("journal-guides");
    let Ok(body) = fs::read(folder.join(format!("{slug}.txt"))).await else {
        return Fetched { status: 404, note: "저장된 지침 없음", ..Fetched::default() };
    };
    let metadata = fs::read(folder.join(format!("{slug}.json"))).await.ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()).unwrap_or(Value::Null);
    let text = String::from_utf8_lossy(&body).into_owned();
    let words = text.split_whitespace().count();
    let note = if metadata.get("sha256_text").is_some_and(|s| s.as_str() != Some(digest(&body).as_str())) {
        "저장된 지침 해시 불일치"
    } else if words < 50 {
        "받은 글자가 너무 적습니다"
    } else {
        ""
    };
    Fetched { status: 200, url: metadata["url"].as_str().unwrap_or_default().into(), content_type: "text/plain".into(),
        body, text, ext: "txt", words, ok: note.is_empty(), note, saved_at: metadata.get("saved_at").filter(|v| !v.is_null()).cloned(),
        ..Fetched::default() }
}

fn curl() -> Command {
    let system = Path::new(r"C:\Windows\System32\curl.exe");
    Command::new(if cfg!(windows) && system.is_file() { system } else { Path::new("curl") })
}

async fn fetch_curl(url: &str, folder: &Path, secret: Option<&str>, data: &Path, cancel: &Cancel) -> Fetched {
    let mut cmd = curl();
    // -q prevents a user curl config from changing the routing or printing request headers.
    cmd.args(["-q", "-sS", "--globoff", "--proto", "=http,https", "--proto-redir", "=http,https",
        "--max-time", "90", "--max-filesize", "104857600"]);
    let body_file = folder.join("curl-body");
    let headers = folder.join("curl-headers");
    let config = secret.map(|key| {
        cmd.args(["-K", "-", "--output", "-"]);
        format!("header = \"X-ELS-APIKey: {}\"\n", key.replace('\\', "\\\\").replace('"', "\\\""))
    });
    if secret.is_none() {
        cmd.arg("-L").arg("-o").arg(&body_file).arg("-D").arg(&headers);
    }
    cmd.args(["-w", "\n%{http_code}\n%{content_type}\n%{url_effective}", "--", url]);
    let output = run_program(cmd, config.as_deref().map(str::as_bytes), None, Duration::from_secs(92), cancel.clone()).await;
    let Ok(out) = output else {
        return Fetched { url: url.into(), note: "원문 요청 실패", ..Fetched::default() };
    };
    let mut parts = out.stdout.rsplitn(4, |b| *b == b'\n');
    let effective = String::from_utf8_lossy(parts.next().unwrap_or_default()).trim().to_owned();
    let content_type = String::from_utf8_lossy(parts.next().unwrap_or_default()).trim().to_owned();
    let code = parts.next().unwrap_or_default();
    let status = std::str::from_utf8(code).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    if !out.status.success() {
        let note = if out.status.code() == Some(63) { "원문 크기 100MB 초과" } else { "원문 요청 실패" };
        return Fetched { status, url: url.into(), note, ..Fetched::default() };
    }
    if let Some(key) = secret
        && (out.stdout.windows(key.len()).any(|part| part == key.as_bytes()) || url.contains(key))
    {
        return Fetched { status, note: "API 응답을 저장할 수 없습니다", ..Fetched::default() };
    }
    let mut res = Fetched { status, url: effective, content_type, ..Fetched::default() };
    res.body = if secret.is_some() {
        let body = parts.next().unwrap_or_default();
        if code.ends_with(b"\r") { body.strip_suffix(b"\r").unwrap_or(body).to_vec() } else { body.to_vec() }
    } else {
        fs::read(body_file).await.unwrap_or_default()
    };
    if res.body.len() > MAX_BODY {
        res.body.clear();
        res.note = "원문 크기 100MB 초과";
        return res;
    }
    if secret.is_some() && (300..400).contains(&res.status) {
        res.note = "API 주소가 이동했습니다";
    }
    convert(&mut res, folder, secret, data, cancel).await;
    res
}

async fn elsevier_key(data: &Path) -> Option<String> {
    let key = fs::read_to_string(data.join("elsevier-api-key.txt")).await.ok()?;
    key.lines().map(str::trim).find(|key| !key.is_empty())
        .filter(|key| !key.chars().any(char::is_control)).map(str::to_owned)
}

fn browser_program(override_program: Option<std::ffi::OsString>) -> Option<PathBuf> {
    if let Some(program) = override_program {
        return Some(program.into());
    }
    let installed = std::env::var_os("USERPROFILE").map(PathBuf::from)
        .map(|home| home.join(".local/share/ego/active_version_dir/ego-browser.exe"));
    installed.filter(|p| p.is_file()).or_else(|| film::which("ego-browser"))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct BrowserPage {
    ok: bool,
    title: String,
    url: String,
    text: String,
    html: String,
}

async fn fetch_browser(program: &Path, url: &str, folder: &Path, space: &str, cancel: &Cancel) -> Fetched {
    let out = folder.join("page.json");
    let literal = |s: &str| serde_json::to_string(s).unwrap();
    let output_path = literal(&out.to_string_lossy().replace('\\', "/"));
    let url_literal = literal(url);
    let space = literal(space);
    let bot_markers = json!(BOT_MARKERS);
    let script = format!(r#"const fs = await import("node:fs/promises");
const OUT = {output_path};
const task = await createTaskSpace({space});
const page = task.page("p1");
const marks = {bot_markers};
const read = () => page.evaluate(() => ({{ title: document.title, url: location.href,
    text: document.body ? document.body.innerText : "", html: document.documentElement.outerHTML }}));
let result = {{ ok: false }};
try {{
  await page.goto({url_literal});
  let info = await read();
  const opening = [info.title, Array.from(info.text).slice(0, 2000).join("")];
  if (!opening.some(text => marks.some(mark => text.toLowerCase().includes(mark)))) {{
    await page.waitForTimeout(3000);
    info = await read();
  }}
  result = {{ ok: true, ...info }};
}} catch (e) {{
  result = {{ ok: false, error: String((e && e.message) || e) }};
}}
await fs.writeFile(OUT, JSON.stringify(result), "utf8");
"#);
    let cleanup = format!("const task = await useTaskSpace({space});\nawait task.finish({{ keep: [] }});\n");
    let timeout = Duration::from_secs(120);
    let mut cmd = Command::new(program);
    cmd.arg("nodejs");
    let read = run_program(cmd, Some(script.as_bytes()), None, timeout, cancel.clone()).await;
    let mut cmd = Command::new(program);
    cmd.arg("nodejs");
    // Close the space even after a stop, so no tab stays open in the user's browser.
    let _ = run_program(cmd, Some(cleanup.as_bytes()), None, Duration::from_secs(30), watch::channel(false).1).await;
    let page = if read.is_ok_and(|o| o.status.success()) {
        fs::read(out).await.ok().and_then(|bytes| serde_json::from_slice::<BrowserPage>(&bytes).ok()).filter(|page| page.ok)
    } else {
        None
    };
    let Some(page) = page else {
        return Fetched { url: url.into(), note: "브라우저에서 열지 못했습니다", ..Fetched::default() };
    };
    let words = page.text.split_whitespace().count();
    let note = if bot_check(&page.title, &page.text) { BOT_CHECK }
        else if words < 50 { "받은 글자가 너무 적습니다" }
        else { "" };
    Fetched { status: if words > 0 { 200 } else { 0 }, url: page.url, content_type: "text/html".into(),
        body: page.html.into_bytes(), text: page.text, ext: "html", words, ok: note.is_empty(), note, ..Fetched::default() }
}

fn remember_attempt(attempts: &mut Vec<FetchAttempt>, via: &str, res: &Fetched) {
    attempts.push(FetchAttempt { via: via.into(), status: res.status, note: res.note.into() });
}

async fn fetch_source(input: &SourceInput, data: &Path, work: &Path, run_id: &str, source_id: &str,
    attempts: &mut Vec<FetchAttempt>, bot_hosts: &mut BTreeSet<String>, cancel: &Cancel) -> Result<(&'static str, Fetched)> {
    if let SourceInput::Guide(slug) = input {
        let guide = saved_guide(data, slug).await;
        remember_attempt(attempts, "user-saved", &guide);
        return Ok(("user-saved", guide));
    }
    let doi = match input {
        SourceInput::Doi(doi) => Some(doi_path(doi)),
        _ => None,
    };
    if let Some(doi) = doi.as_deref().filter(|s| s.starts_with("10.1016/"))
        && let Some(key) = elsevier_key(data).await
    {
        let base = std::env::var("LABDESK_ELSEVIER_API").unwrap_or_else(|_| "https://api.elsevier.com".into());
        if web_host(&base).is_some() && !base.contains(['?', '#']) {
            let url = format!("{}/content/article/doi/{doi}?httpAccept=text/plain", base.trim_end_matches('/'));
            let api = fetch_curl(&url, work, Some(&key), data, cancel).await;
            remember_attempt(attempts, "elsevier-api", &api);
            if api.ok {
                return Ok(("elsevier-api", api));
            }
        }
    }
    cancelled(cancel)?;
    let url = doi.map_or_else(|| input.as_str().to_owned(), |doi| format!("https://doi.org/{doi}"));
    let page = fetch_curl(&url, work, None, data, cancel).await;
    remember_attempt(attempts, "curl", &page);
    if !page.ok && page.fallback {
        let effective = if page.url.is_empty() { &url } else { &page.url };
        let host = |url: &str| web_host(url).map(|h| h.trim_end_matches('.').to_lowercase());
        let target_host = host(effective);
        if target_host.as_ref().is_some_and(|h| bot_hosts.contains(h)) {
            attempts.push(FetchAttempt { via: "browser".into(), status: 0, note: "봇 확인 화면 (이전 시도)".into() });
            return Ok(("curl", page));
        }
        let program_override = std::env::var_os("LABDESK_EGO_BROWSER");
        if browser_allowed(&url, program_override.is_some(), &mut cancel.clone()).await
            && (effective == &url || browser_allowed(effective, program_override.is_some(), &mut cancel.clone()).await)
        {
            if let Some(program) = browser_program(program_override) {
                let space = format!("labdesk paper source {run_id} {source_id} {}", random_token());
                let browser = fetch_browser(&program, effective, work, &space, cancel).await;
                remember_attempt(attempts, "browser", &browser);
                if browser.note == BOT_CHECK {
                    bot_hosts.extend(target_host);
                    bot_hosts.extend(host(&browser.url));
                }
                if browser.ok || browser.status > 0 {
                    return Ok(("browser", browser));
                }
            } else {
                let missing = Fetched { note: "브라우저 없음", ..Fetched::default() };
                remember_attempt(attempts, "browser", &missing);
            }
        }
    }
    Ok(("curl", page))
}

fn source_reply(source: &Source, evidence: &Path) -> String {
    let mut result = json!({"id": source.id, "ok": source.ok, "status": source.status, "via": source.via, "words": source.words,
        "textFile": evidence.join("sources").join(&source.id).join("text.txt")});
    if !source.ok {
        result["attempts"] = json!(source.attempts);
    }
    result.to_string()
}

async fn source(run: &PaperRun, data: &Path, evidence: &Path, input: SourceInput, cancel: &Cancel) -> Result<Completed> {
    let prior = run.sources.iter().find(|s| s.input == input.as_str());
    if let Some(s) = prior.filter(|s| s.ok) {
        return Ok(Completed { update: Update::None, reply: Ok(source_reply(s, evidence)) });
    }
    if let Some(full) = sources_full(run, prior.is_some()) {
        return Err(full.into());
    }
    let id = prior.map_or_else(|| format!("s{}", run.sources.len() + 1), |s| s.id.clone());
    let folder = evidence.join("sources").join(&id);
    let work = folder.join(format!(".fetch-{}", random_token()));
    fs::create_dir_all(&work).await.map_err(|_| WRITE_ERROR)?;
    let mut attempts = prior.map_or_else(Vec::new, |s| s.attempts.clone());
    let mut bot_hosts = run.bot_hosts.clone();
    let fetched = fetch_source(&input, data, &work, &run.id, &id, &mut attempts, &mut bot_hosts, cancel).await;
    let saved = async {
        let (via, res) = fetched?;
        cancelled(cancel)?;
        let ext = if res.ext.is_empty() { "bin" } else { res.ext };
        let body = format!("body.{ext}");
        fs::write(work.join(&body), &res.body).await.map_err(|_| WRITE_ERROR)?;
        fs::write(work.join("text.txt"), &res.text).await.map_err(|_| WRITE_ERROR)?;
        fs::rename(work.join(&body), folder.join(&body)).await.map_err(|_| WRITE_ERROR)?;
        fs::rename(work.join("text.txt"), folder.join("text.txt")).await.map_err(|_| WRITE_ERROR)?;
        for stale in ["html", "pdf", "txt", "json", "xml", "bin"].into_iter().filter(|e| *e != ext) {
            let _ = fs::remove_file(folder.join(format!("body.{stale}"))).await;
        }
        let source = Source { id, input: input.as_str().into(), via: via.into(), ok: res.ok, status: res.status,
            final_url: res.url, content_type: res.content_type, words: res.words, body_sha256: digest(&res.body),
            text_sha256: digest(res.text.as_bytes()), fetched_at: now_ms_u64(), saved_at: res.saved_at, attempts };
        let reply = source_reply(&source, evidence);
        Ok(Completed { update: Update::Source(source, bot_hosts), reply: Ok(reply) })
    }.await;
    let _ = fs::remove_dir_all(&work).await;
    saved
}

#[derive(Default)]
enum Update {
    #[default]
    None,
    Source(Source, BTreeSet<String>),
    Data(Question),
    Lock(Criteria, Option<StartDatasets>),
    Judge(String, Vec<Review>, JudgeResult),
    Check(u64, Vec<(String, Check)>),
    Submit(Submission, submission::Staging),
}

enum JudgeResult {
    Attempt(JudgeAttempt),
    Judged(Judgment),
}

pub(super) struct Completed {
    update: Update,
    reply: Reply,
}

impl Completed {
    pub(super) fn staging(&self) -> Option<submission::Staging> {
        match &self.update {
            Update::Submit(_, stage) => Some(stage.clone()),
            _ => None,
        }
    }

    pub(super) fn merge(self, run: &mut PaperRun) -> (bool, Reply) {
        match self.update {
            Update::None => return (false, self.reply),
            Update::Source(source, bot_hosts) => {
                if let Some(prior) = run.sources.iter_mut().find(|s| s.id == source.id) {
                    *prior = source;
                } else {
                    run.sources.push(source);
                }
                run.bot_hosts.extend(bot_hosts);
            }
            Update::Data(question) => {
                run.gate_datasets.extend(question.gate_datasets());
                run.questions.push(question);
            }
            Update::Lock(criteria, start_datasets) => {
                if let Some(start_datasets) = start_datasets {
                    run.start_datasets = Some(start_datasets);
                }
                for prior in run.criteria.iter_mut().filter(|c| c.status == CriteriaStatus::Locked) {
                    prior.status = CriteriaStatus::Abandoned;
                    research::set_outcome(&mut run.questions, &prior.question, "abandoned".into());
                }
                let mut row = Row::new(Kind::Criteria, criteria.claim.clone());
                row.criteria = Some(criteria.id.clone());
                row.source = Some(criteria.limit_quote.source.clone());
                row.quote = Some(criteria.limit_quote.text.clone());
                add_row(run, row);
                run.criteria.push(criteria);
            }
            Update::Judge(id, reviews, result) => {
                if let Some(criteria) = run.criteria.iter_mut().find(|c| c.id == id) {
                    criteria.reviews.extend(reviews);
                    let judgment = match result {
                        JudgeResult::Judged(judgment) => judgment,
                        JudgeResult::Attempt(attempt) => {
                            if attempt.error == HOLDOUT_CHANGED || attempt.error.starts_with(research::LEAK) {
                                research::set_outcome(&mut run.questions, &criteria.question, attempt.error.clone());
                            }
                            criteria.attempts.push(attempt);
                            return (true, self.reply);
                        }
                    };
                    research::set_outcome(&mut run.questions, &criteria.question, research::judged_outcome(&judgment));
                    if judgment.pass {
                        run.passed = true;
                    }
                    for row in run.claims.iter_mut().filter(|r| r.kind == Kind::Criteria && r.criteria.as_ref() == Some(&id)) {
                        let mut check = Check::new(judgment.pass, None);
                        check.at = judgment.at;
                        check.values.clone_from(&judgment.values);
                        check.provisional = judgment.provisional;
                        row.check = Some(check);
                    }
                    run.judged_holdouts.push(JudgedHoldout {
                        input: criteria.holdout.input.clone(), hash: criteria.holdout.hash.clone(), criteria: id,
                    });
                    criteria.status = CriteriaStatus::Judged;
                    criteria.judgment = Some(judgment);
                }
            }
            Update::Check(version, checks) => {
                for (id, check) in checks {
                    if let Some(row) = run.claims.iter_mut().find(|r| r.id == id && !r.deleted) {
                        row.check = Some(check);
                    }
                }
                run.checked_version = version;
            }
            Update::Submit(submission, _) => {
                if !submission::has_guide(run, &submission.guide) {
                    return (false, Err(submission::GUIDE_REQUIRED.into()));
                }
                run.submission = Some(submission);
            }
        }
        (true, self.reply)
    }
}

pub(super) async fn work(input: Input, run: &PaperRun, state: &Arc<AppState>, s: &Arc<Session>, evidence: &Path, cancel: &Cancel) -> Completed {
    let result = match input {
        Input::Source(input) => source(run, &state.data_dir, evidence, input, cancel).await,
        Input::Data(input) => research::data(run, input, cancel).await.map(|question| Completed {
            reply: Ok(json!(question).to_string()), update: Update::Data(question),
        }),
        Input::Lock(input) => lock(run, evidence, input, state, cancel).await.map(|(criteria, start_datasets)| Completed {
            reply: Ok(format!("{} 기준을 잠갔습니다", criteria.id)), update: Update::Lock(criteria, start_datasets),
        }),
        Input::Judge(id) => judge(run, evidence, &id, state, s, cancel).await,
        Input::Check => check_table(run, evidence, cancel).await,
        Input::Submit(input) => submission::prepare(run, evidence, input, &state.data_dir, cancel).await,
        Input::Claim(_) => unreachable!("claim edits use the step handler"),
    };
    result.unwrap_or_else(|e| Completed { update: Update::None, reply: Err(e) })
}

async fn lock(run: &PaperRun, evidence: &Path, input: LockInput, state: &AppState, cancel: &Cancel) -> Result<(Criteria, Option<StartDatasets>)> {
    for (name, quote) in [("한계 인용구 (limitQuote)", &input.limit_quote), ("보고 수치 인용구 (reportedQuote)", &input.reported_quote)] {
        match_quote(run, evidence, &quote.source, &quote.text, cancel).await.map_err(|e| format!("{name}: {e}"))?;
    }
    if !one_line(&input.question) || !one_line(&input.claim) || input.holdout.name.trim().is_empty() {
        return Err("질문, 주장, 보류 자료 이름을 확인하세요.".into());
    }
    let mut holdout = input.holdout;
    if holdout.path.as_os_str().is_empty() {
        return Err("보류 자료 경로가 없습니다.".into());
    }
    holdout.path = resolved(&run.folder.join(&holdout.path)).await.map_err(|_| "보류 자료 경로가 없습니다.")?;
    let evidence_path = resolved(evidence).await?;
    if inside(&holdout.path, &evidence_path) || inside(&evidence_path, &holdout.path) {
        return Err("근거 폴더를 보류 자료로 쓸 수 없습니다.".into());
    }
    let meta = fs::metadata(&holdout.path).await.map_err(|_| "보류 자료 경로가 없습니다.")?;
    if !meta.is_file() && !meta.is_dir() {
        return Err("보류 자료는 파일 또는 폴더여야 합니다.".into());
    }
    if !(1..=20).contains(&input.scripts.len()) {
        return Err("스크립트 파일을 1~20개 적으세요.".into());
    }
    let scripts = resolve_files(&run.folder, &input.scripts, cancel).await?;
    if !input.command.contains("{holdout}") {
        return Err("판정 명령에 {holdout}을 넣으세요.".into());
    }
    check_conditions(&input.pass)?;
    if let Some(full) = rows_full(run, 0) {
        return Err(full.into());
    }
    let id = format!("q{}", run.criteria.len() + 1);
    let (holdout, recent) = holdout_hash(holdout, &evidence_path, run.started_at, cancel).await?;
    let question = research::lock_question(run, input.question);
    let (already_used, start_datasets) = research::lock_datasets(state, run, &question, &holdout, evidence, cancel).await?;
    let parent = evidence.join("criteria");
    let work = parent.join(format!(".lock-{}", random_token()));
    fs::create_dir_all(&work).await.map_err(|_| WRITE_ERROR)?;
    let made = async {
        let script_hashes = file_hashes(&scripts, Some(&work.join("locked")), cancel).await?;
        let criteria = Criteria { id, status: CriteriaStatus::Locked, question, claim: input.claim,
            limit_quote: input.limit_quote, reported_quote: input.reported_quote, holdout, command: input.command, scripts,
            script_hashes, pass: input.pass, minutes: minutes(input.minutes), locked_at: now_ms_u64(), already_used,
            new_during_run: recent, reviews: Vec::new(), attempts: Vec::new(), judgment: None };
        let file = serde_json::to_vec_pretty(&criteria).map_err(|_| WRITE_ERROR)?;
        fs::write(work.join("criteria.json"), file).await.map_err(|_| WRITE_ERROR)?;
        cancelled(cancel)?;
        let dest = parent.join(&criteria.id);
        // A restart between the file write and the state save can leave this unused ID on disk.
        if dest.is_dir() {
            fs::remove_dir_all(&dest).await.map_err(|_| WRITE_ERROR)?;
        }
        fs::rename(&work, dest).await.map_err(|_| WRITE_ERROR)?;
        Ok((criteria, start_datasets))
    }.await;
    if made.is_err() {
        let _ = fs::remove_dir_all(&work).await;
    }
    made
}

fn judge_attempt(id: &str, error: String, script_hashes: Hashes, reviews: Vec<Review>) -> Completed {
    Completed {
        update: Update::Judge(id.into(), reviews, JudgeResult::Attempt(JudgeAttempt { at: now_ms_u64(), error: error.clone(), script_hashes })),
        reply: Err(error),
    }
}

async fn calculate(run: &PaperRun, command: &str, minutes: u64, output: &Path, pass: &[Condition], cancel: &Cancel) -> Result<(Values, String)> {
    let stdout = fs::File::create(output).await.map_err(|_| WRITE_ERROR)?.into_std().await;
    let ran = run_program(shell(command, &run.folder), None, Some(stdout), command_timeout(run, minutes), cancel.clone()).await;
    cancelled(cancel)?;
    let values = file_values(output, pass, cancel).await?;
    let error = match ran {
        Ok(out) => {
            let mut error = if out.status.success() {
                "출력에서 판정 값 이름을 찾지 못했습니다.".to_owned()
            } else {
                let code = out.status.code().map_or_else(|| "?".into(), |code| code.to_string());
                format!("판정 값 없음 (종료 코드 {code}).")
            };
            let tail = stderr_tail(&out);
            if !tail.is_empty() {
                error.push(' ');
                error.push_str(&tail);
            }
            error
        }
        Err(e) => e,
    };
    Ok((values, error))
}

async fn holdout_unchanged(criteria: &Criteria, evidence: &Path, started_at: u64, cancel: &Cancel) -> Result<bool> {
    let same_path = resolved(&criteria.holdout.input.path).await.is_ok_and(|p| p == criteria.holdout.input.path && !inside(&p, evidence));
    let same_hash = same_path && holdout_hash(criteria.holdout.input.clone(), evidence, started_at, cancel).await
        .is_ok_and(|(current, _)| current.hash == criteria.holdout.hash
            && current.files == criteria.holdout.files && current.bytes == criteria.holdout.bytes);
    cancelled(cancel)?;
    Ok(same_hash)
}

async fn judge(run: &PaperRun, evidence: &Path, id: &str, state: &Arc<AppState>, s: &Arc<Session>, cancel: &Cancel) -> Result<Completed> {
    let criteria = run.criteria.iter().find(|c| c.id == id).ok_or("판정할 수 없는 기준입니다")?;
    if let Some(judgment) = &criteria.judgment {
        // The agent may call again after a lost reply; the first judgment stays final.
        return Ok(Completed { update: Update::None, reply: Ok(judgment_reply(id, judgment, true)) });
    }
    if criteria.status != CriteriaStatus::Locked {
        return Err("판정할 수 없는 기준입니다".into());
    }
    let evidence_path = resolved(evidence).await?;
    let mut reviews: Vec<Review> = Vec::new();
    if !holdout_unchanged(criteria, &evidence_path, run.started_at, cancel).await? {
        return Ok(judge_attempt(id, HOLDOUT_CHANGED.into(), Hashes::new(), reviews));
    }
    let folder = evidence.join("criteria").join(id);
    let n = criteria.attempts.len() + 1;
    let copies = folder.join(format!("judged-{n}"));
    let mut retries = 0;
    let (script_hashes, review_missing) = loop {
        let (hashes, scripts) = match research::review_scripts(&criteria.scripts, cancel).await {
            Ok(scripts) => scripts,
            Err(e) => return Ok(judge_attempt(id, e, Hashes::new(), reviews)),
        };
        let clean = criteria.reviews.iter().chain(&reviews).rfind(|r| r.verdict() == Some(Verdict::Clean));
        let mut verdict = Some(Verdict::Clean);
        if !clean.is_some_and(|r| r.matches(&hashes)) {
            let review = research::review(state, s, run, criteria, scripts, &hashes, cancel).await;
            verdict = review.verdict();
            reviews.push(review);
        }
        if !holdout_unchanged(criteria, &evidence_path, run.started_at, cancel).await? {
            return Ok(judge_attempt(id, HOLDOUT_CHANGED.into(), Hashes::new(), reviews));
        }
        if verdict == Some(Verdict::Leak) {
            let error = format!("{} {}", research::LEAK, reviews.last().unwrap().why());
            return Ok(judge_attempt(id, error, hashes, reviews));
        }
        let current = match file_hashes(&criteria.scripts, Some(&copies), cancel).await {
            Ok(current) => current,
            Err(e) => return Ok(judge_attempt(id, e, Hashes::new(), reviews)),
        };
        if current == hashes {
            break (current, verdict.is_none());
        }
        if retries == 3 {
            return Ok(judge_attempt(id, "스크립트가 계속 바뀝니다".into(), current, reviews));
        }
        retries += 1;
    };
    let output = folder.join(format!("judge-{n}.txt"));
    let command = goal::fill_slot(&criteria.command, "holdout", &criteria.holdout.input.path.to_string_lossy());
    let (values, error) = match calculate(run, &command, criteria.minutes, &output, &criteria.pass, cancel).await {
        Ok(result) => result,
        Err(e) => return Ok(judge_attempt(id, e, script_hashes, reviews)),
    };
    if values.is_empty() {
        return Ok(judge_attempt(id, error, script_hashes, reviews));
    }
    let pass = conditions_pass(&criteria.pass, &values);
    let provisional = review_missing || (pass && !criteria.already_used.is_empty());
    let judgment = Judgment { at: now_ms_u64(), values, pass, script_hashes, output, provisional, review_missing };
    let reply = judgment_reply(id, &judgment, false);
    Ok(Completed {
        update: Update::Judge(id.into(), reviews, JudgeResult::Judged(judgment)),
        reply: Ok(reply),
    })
}

fn judgment_reply(id: &str, judgment: &Judgment, existing: bool) -> String {
    let mut reply = json!({"criteria": id, "values": judgment.values, "status": if judgment.pass { "통과" } else { "미달" }});
    if judgment.provisional { reply["provisional"] = json!(true); }
    if judgment.review_missing { reply["reviewMissing"] = json!(true); }
    if existing { reply["note"] = json!("이미 판정했습니다"); }
    reply.to_string()
}

fn add_row(run: &mut PaperRun, mut row: Row) -> String {
    row.id = format!("c{}", run.claims.len() + 1);
    let id = row.id.clone();
    run.claims.push(row);
    run.table_version += 1;
    id
}

pub(super) enum ClaimEdit {
    Add(Row),
    Delete(String),
}

pub(super) async fn prepare_claim(run: &PaperRun, evidence: &Path, input: ClaimInput, cancel: &Cancel) -> Result<ClaimEdit> {
    match input {
        ClaimInput::Delete { row } => Ok(ClaimEdit::Delete(row)),
        ClaimInput::Add { row } => {
            let row = match row {
                NewRow::Result { sentence, criteria, command, inputs, pass, minutes: timeout } => {
                    result_criteria(run, &criteria)?;
                    if command.trim().is_empty() || inputs.len() > 20 {
                        return Err("명령과 입력 파일(0~20개)을 확인하세요.".into());
                    }
                    check_conditions(&pass)?;
                    let mut row = Row::new(Kind::Result, sentence);
                    row.inputs = resolve_files(&run.folder, &inputs, cancel).await?;
                    row.input_hashes = file_hashes(&row.inputs, None, cancel).await?;
                    row.criteria = Some(criteria);
                    row.command = Some(command);
                    row.pass = pass;
                    row.minutes = Some(minutes(timeout));
                    row
                }
                NewRow::Quote { .. } | NewRow::Guide { .. } => {
                    let kind = if matches!(row, NewRow::Guide { .. }) { Kind::Guide } else { Kind::Quote };
                    let (NewRow::Quote { sentence, source, quote } | NewRow::Guide { sentence, source, quote }) = row else {
                        unreachable!();
                    };
                    match_quote(run, evidence, &source, &quote, cancel).await.map_err(|e| format!("{source} 인용구: {e}"))?;
                    let mut row = Row::new(kind, sentence);
                    row.source = Some(source);
                    row.quote = Some(quote);
                    row
                }
            };
            if !one_line(&row.sentence) {
                return Err("주장을 한 줄로 적으세요.".into());
            }
            Ok(ClaimEdit::Add(row))
        }
    }
}

fn result_criteria(run: &PaperRun, id: &str) -> Result<()> {
    if run.criteria.iter().any(|c| c.id == id && c.status == CriteriaStatus::Locked && c.judgment.is_none()) {
        Ok(())
    } else {
        Err("결과 주장 행은 판정 전에만 더할 수 있습니다".into())
    }
}

impl ClaimEdit {
    pub(super) fn merge(self, run: &mut PaperRun, reserved: bool) -> Reply {
        match self {
            Self::Add(row) => {
                if let Some(full) = rows_full(run, usize::from(reserved)) {
                    return Err(full.into());
                }
                if row.kind == Kind::Result {
                    result_criteria(run, row.criteria.as_deref().unwrap_or_default())?;
                }
                Ok(format!("{} 행을 더했습니다", add_row(run, row)))
            }
            Self::Delete(id) => {
                let row = run.claims.iter_mut().find(|r| r.id == id && !r.deleted).ok_or("지울 행이 없습니다.")?;
                if row.kind == Kind::Criteria {
                    return Err("기준 행은 지울 수 없습니다".into());
                }
                row.deleted = true;
                row.deleted_at = Some(now_ms_u64());
                run.table_version += 1;
                Ok(format!("{id} 행을 지웠습니다"))
            }
        }
    }
}

async fn check_result(run: &PaperRun, row: &Row, evidence: &Path, cancel: &Cancel) -> Result<Check> {
    let input_hashes = file_hashes(&row.inputs, None, cancel).await?;
    // A row fixes its inputs before the judgment; a later change cannot pass the check.
    let changed = row.input_hashes.iter().filter(|(path, hash)| input_hashes.get(*path) != Some(*hash)).count();
    if changed > 0 {
        return Ok(Check { at: now_ms_u64(), ok: false, values: Values::new(),
            error: Some(format!("행을 더한 뒤 입력 파일이 바뀌었습니다 ({changed}개)")), input_hashes, provisional: false });
    }
    let output = evidence.join(format!(".check-{}.tmp", random_token()));
    // `{holdout}` in a result row means its criteria's locked holdout.
    let mut command = row.command.clone().unwrap_or_default();
    if let Some(criteria) = run.criteria.iter().find(|c| row.criteria.as_ref() == Some(&c.id)) {
        command = goal::fill_slot(&command, "holdout", &criteria.holdout.input.path.to_string_lossy());
    }
    let result = calculate(run, &command, row.minutes.unwrap_or(30), &output, &row.pass, cancel).await;
    let _ = fs::remove_file(&output).await;
    let (values, error) = result.unwrap_or_else(|e| (Values::new(), e));
    let ok = conditions_pass(&row.pass, &values);
    let error = if ok { None } else if values.is_empty() { Some(error) } else { Some("판정식 미달".into()) };
    Ok(Check { at: now_ms_u64(), ok, values, error, input_hashes, provisional: false })
}

async fn check_table(run: &PaperRun, evidence: &Path, cancel: &Cancel) -> Result<Completed> {
    let mut checks = Vec::new();
    let mut reply = Vec::new();
    fs::create_dir_all(evidence).await.map_err(|_| WRITE_ERROR)?;
    for row in run.claims.iter().filter(|r| !r.deleted) {
        cancelled(cancel)?;
        let check = match row.kind {
            Kind::Result => check_result(run, row, evidence, cancel).await.unwrap_or_else(|e| Check::new(false, Some(e))),
            Kind::Criteria => {
                let criteria = run.criteria.iter().find(|c| row.criteria.as_ref() == Some(&c.id));
                // A judged miss is a valid failure record: it does not block success.
                let judged = criteria.and_then(|c| c.judgment.as_ref());
                let abandoned = criteria.is_some_and(|c| c.status == CriteriaStatus::Abandoned);
                let note = match judged {
                    None if abandoned => Some("버린 기준 (실패 기록, 성공을 막지 않습니다)".into()),
                    None => Some("판정 없음".into()),
                    Some(j) if !j.pass => Some("미달 (실패 기록, 성공을 막지 않습니다)".into()),
                    Some(_) => None,
                };
                let mut check = Check::new(judged.is_some() || abandoned, note);
                if let Some(judgment) = criteria.and_then(|c| c.judgment.as_ref()) {
                    check.values.clone_from(&judgment.values);
                    check.provisional = judgment.provisional;
                }
                check
            }
            Kind::Quote | Kind::Guide => {
                let (source, quote) = row.citation();
                let checked = match_quote(run, evidence, source, quote, cancel).await;
                Check::new(checked.is_ok(), checked.err())
            }
        };
        let mut line = json!({"id": row.id, "kind": row.kind, "ok": check.ok});
        if !check.values.is_empty() {
            line["values"] = json!(check.values);
        }
        if let Some(error) = &check.error {
            line["error"] = json!(error);
        }
        if check.provisional { line["provisional"] = json!(true); }
        reply.push(line);
        checks.push((row.id.clone(), check));
    }
    cancelled(cancel)?;
    Ok(Completed { update: Update::Check(run.table_version, checks), reply: Ok(json!(reply).to_string()) })
}

pub(super) async fn success_gate(run: &PaperRun, evidence: &Path, cancel: &Cancel) -> Result<Vec<String>> {
    cancelled(cancel)?;
    let mut blocked = Vec::new();
    let passed: BTreeSet<_> = run.criteria.iter().filter(|c| c.passed()).map(|c| c.id.as_str()).collect();
    if passed.is_empty() {
        blocked.push("보류 판정 통과 없음".into());
    }
    if run.checked_version != run.table_version {
        blocked.push("주장-근거 표 검사 안 함 (마지막 변경 뒤)".into());
    }
    let mut failed_rows = 0;
    let mut changed_inputs = BTreeSet::new();
    let mut hashes = BTreeMap::new();
    let mut guide_ready = false;
    let mut failed_quotes = 0;
    for row in run.claims.iter().filter(|r| !r.deleted) {
        cancelled(cancel)?;
        if row.kind == Kind::Result && row.criteria.as_deref().is_some_and(|id| passed.contains(id)) {
            if !row.check.as_ref().is_some_and(|c| c.ok) {
                failed_rows += 1;
            }
            if let Some(check) = &row.check {
                for input in &row.inputs {
                    if !hashes.contains_key(input) {
                        let hash = read_hash(input, None, cancel).await.ok().map(|r| r.0);
                        hashes.insert(input, hash);
                    }
                    let current = hashes.get(input).and_then(Option::as_ref);
                    if current.is_none() || current != check.input_hashes.get(input) {
                        changed_inputs.insert(input);
                    }
                }
            }
        } else if matches!(row.kind, Kind::Quote | Kind::Guide) {
            let (source, quote) = row.citation();
            let quote_ok = match_quote(run, evidence, source, quote, cancel).await.is_ok();
            failed_quotes += usize::from(!quote_ok);
            if row.kind == Kind::Guide {
                guide_ready |= run.submission.as_ref().is_none_or(|s| quote_ok && s.guide == source);
            }
        }
    }
    cancelled(cancel)?;
    if failed_rows > 0 {
        blocked.push(format!("주장-근거 표 검사 실패 {failed_rows}행"));
    }
    if !changed_inputs.is_empty() {
        blocked.push(format!("표 입력 파일 바뀜 {}개", changed_inputs.len()));
    }
    if !guide_ready {
        blocked.push("투고 지침 미확인".into());
    }
    if failed_quotes > 0 {
        blocked.push(format!("인용구 대조 실패 {failed_quotes}행"));
    }
    if let Some(submission) = &run.submission {
        let changed = submission.changed_files(evidence, cancel).await?;
        if changed > 0 {
            blocked.push(format!("투고 후보 파일 바뀜 {changed}개"));
        }
        // A draft registered before the passing judgment cannot carry its numbers.
        let judged = run.criteria.iter().filter(|c| c.passed()).filter_map(|c| c.judgment.as_ref().map(|j| j.at)).max();
        if judged.is_some_and(|at| submission.at() < at) {
            blocked.push("원고 등록이 판정보다 먼저입니다 (판정 뒤 다시 등록하세요)".into());
        }
    } else {
        blocked.push("원고 등록 없음".into());
    }
    Ok(blocked)
}

pub(super) fn has_passed(run: &PaperRun) -> bool {
    run.criteria.iter().any(Criteria::passed)
}

pub(super) async fn end_lines(run: &PaperRun, evidence: &Path, end: crate::paperrun::End) -> Vec<String> {
    use crate::paperrun::End;
    let mut lines = Vec::new();
    if let Some(submission) = &run.submission {
        let folder = submission.folder(evidence);
        match end {
            End::Success => lines.push(format!("투고 후보: {}", folder.display())),
            End::Incomplete => lines.push(format!("초안: {}", folder.display())),
            End::Failed | End::Stopped => {}
        }
    }
    lines.push("주장-근거 표 파일: evidence/claims-table.md".into());
    if !run.claims.is_empty() {
        let deleted = run.claims.iter().filter(|r| r.deleted).count();
        lines.push(format!("주장-근거 표: 남은 행 {}, 지운 행 {deleted}", run.claims.len() - deleted));
    }
    let unfetched: Vec<_> = run.sources.iter().filter(|source| !source.ok).collect();
    if !unfetched.is_empty() {
        let mut text = "# 못 받은 원문\n\n".to_owned();
        for src in &unfetched {
            let attempts: Vec<_> = src.attempts.iter().map(|a| format!("{} {} {}", a.via, a.status, a.note)).collect();
            text.push_str(&format!("- {}: {}\n", src.input, attempts.join(", ")));
        }
        let path = "unfetched-sources.md";
        if fs::write(evidence.join(path), text).await.is_ok() {
            lines.push(format!("못 받은 원문 {}개 (evidence/{path})", unfetched.len()));
        } else {
            tracing::warn!("paper run: could not save unfetched sources");
            lines.push(format!("못 받은 원문 {}개", unfetched.len()));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_safety_caps_limit_rows_and_sources() {
        let mut run = crate::paperrun::tests::run(24.0);
        fill_for_test(&mut run, 4_000, 1_000, 3_000, 1_000);
        assert_eq!(limit_full(&run), None);
        let mut full = crate::paperrun::tests::run(24.0);
        fill_for_test(&mut full, MAX_ROWS - 1, 0, 1, 0);
        assert_eq!(rows_full(&full, 0), None);
        assert_eq!(rows_full(&full, 1), Some(ROWS_FULL));
        fill_for_test(&mut full, 1, 0, 0, 0);
        assert_eq!(limit_full(&full), Some((ROWS_FULL, true)));
        let mut sources = crate::paperrun::tests::run(24.0);
        fill_for_test(&mut sources, 10, 0, MAX_SOURCES - 1, 1);
        assert_eq!(limit_full(&sources), Some((SOURCES_FULL, false)));
        // A retry of a failed source does not add a record.
        assert_eq!(sources_full(&sources, true), None);
        let before = progress_mark(&sources);
        sources.claims[0].deleted = true;
        sources.table_version += 1;
        assert!(progress_mark(&sources) > before);
    }

    #[test]
    fn citation_normalizes_whitespace_punctuation_and_ligatures() {
        assert_eq!(normalize_quote("  ﬀ ﬁ ﬂ ﬃ ﬄ ﬅ ﬆ\u{200d}  \u{feff}‘ ’ ‚ ′ “ ” „ ″\t‐ ‑ ‒ – — − \n", false),
            "ff fi fl ffi ffl st st ' ' ' ' \" \" \" \" - - - - - -");
        let source = "The con\u{00ad}clu-\r\n  sion uses state-of-\nthe-art results.";
        assert!(normalize_quote(source, false).contains("The conclusion uses"));
        assert!(normalize_quote(source, true).contains("uses state-of-the-art results."));
        assert!(!normalize_quote(source, false).contains("the conclusion uses"));
        assert_eq!(normalize_quote("A -\n word", false), "A - word");
    }

    #[test]
    fn citation_enforces_normalized_character_limits() {
        assert!(normalized_citation(&format!("  {} \u{200b}", "가".repeat(19))).is_err());
        for length in [20, 2_000] {
            assert_eq!(normalized_citation(&"가".repeat(length)).unwrap().chars().count(), length);
        }
        assert!(normalized_citation(&"가".repeat(2_001)).is_err());
    }

    #[test]
    fn html_drops_hidden_content_and_decodes_entities() {
        let html = r#"<!doctype html><TITLE>A &amp; B</TITLE><p title="a > b">C&lt;D &gt; E &quot;F&quot; &#39; &apos; &nbsp;
            &ndash;&mdash;&lsquo;&rsquo;&ldquo;&rdquo;&hellip;&minus;&times;&deg;&plusmn;&micro; &#65;&#x42;</p>
            <!-- omit one --><script>if (x < z) x = "omit two";</SCRIPT><style>omit three</style>
            <noscript>omit four</noscript><svg><text>omit five</text></svg><div>last <em>word</em></div>"#;
        let (text, title) = html_text(html);
        assert_eq!(title, "A & B");
        assert!(text.contains("C<D > E \"F\" ' ' \u{a0}"));
        assert!(text.contains("–—‘’“”…−×°±µ AB"));
        assert!(text.contains("last  word"));
        assert!(!text.contains("omit"));
    }

    #[test]
    fn detects_challenges_in_title_and_first_two_thousand_characters() {
        assert!(bot_check("Attention REQUIRED", "Ordinary content"));
        for mark in ["just a moment", "잠시만 기다리십시오", "Verify You Are Human", "CAPTCHA", "Are you a robot", "cf-challenge"] {
            assert!(bot_check("", &format!("text {mark}")));
        }
        assert!(!bot_check("", &format!("{}captcha", "가".repeat(2_000))));
    }

    #[test]
    fn uses_named_values_and_evaluates_all_comparisons() {
        let pass: Vec<Condition> = serde_json::from_value(json!([
            {"value": "a", "op": "<", "than": 3},
            {"value": "a", "op": "<=", "than": "a"},
            {"value": "b", "op": ">", "than": "a"},
            {"value": "b", "op": ">=", "than": 3},
        ])).unwrap();
        let names = pass_names(&pass);
        assert!(output_values("99", &names).is_empty());
        let values = output_values("a=1\n{\"b\":3}\na=2\n99\n", &names);
        assert_eq!(values, Values::from([("a".into(), 2.0), ("b".into(), 3.0)]));
        assert!(conditions_pass(&pass, &values));
        assert!(!conditions_pass(&pass, &Values::from([("a".into(), 3.0), ("b".into(), 3.0)])));
        assert!(!conditions_pass(&pass, &Values::from([("a".into(), 2.0)])));
    }

    #[tokio::test]
    async fn folder_digest_is_sorted_and_includes_nested_files() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target").join(format!("labdesk-paper-{}", random_token()));
        let a = base.join("a");
        let b = base.join("b");
        let evidence = base.join("evidence");
        for dir in [&a, &b] {
            fs::create_dir_all(dir.join("sub")).await.unwrap();
        }
        fs::write(a.join("z"), b"last").await.unwrap();
        fs::write(a.join("sub").join("first"), b"first").await.unwrap();
        fs::write(b.join("sub").join("first"), b"first").await.unwrap();
        fs::write(b.join("z"), b"last").await.unwrap();
        let (_sender, cancel) = watch::channel(false);
        let a = holdout_hash(HoldoutInput { path: resolved(&a).await.unwrap(), name: "a".into() }, &evidence, 0, &cancel).await;
        let b = holdout_hash(HoldoutInput { path: resolved(&b).await.unwrap(), name: "b".into() }, &evidence, 0, &cancel).await;
        fs::remove_dir_all(base).await.unwrap();
        let (a, b) = (a.unwrap().0, b.unwrap().0);
        let expected = digest(format!("sub/first\0{}\nz\0{}\n", digest(b"first"), digest(b"last")).as_bytes());
        assert_eq!((a.hash, a.files, a.bytes), (expected.clone(), 2, 9));
        assert_eq!(b.hash, expected);
    }

    #[test]
    fn restricts_web_schemes_and_credentials() {
        for url in ["file:///tmp/data", "https://user:password@example.com", "https://user@example.com",
            "https://user%40example.com", "https://[::1]@example.com", r"https://x\@example.com"] {
            assert_eq!(web_host(url), None, "{url}");
        }
        assert_eq!(web_host("http://127.0.0.1:8080/test"), Some("127.0.0.1"));
        assert_eq!(web_host("https://[::1]:8080"), Some("::1"));
        assert!(private_ip("::ffff:127.0.0.1".parse().unwrap()));
        assert!(private_ip("192.168.1.2".parse().unwrap()));
    }
}
