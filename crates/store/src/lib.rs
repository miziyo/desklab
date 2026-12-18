//! Append-only event store on SQLite.
//!
//! - One writer thread owns the write connection and assigns `seq`. Nothing else writes.
//! - Secrets are redacted on the writer thread, once, before the row is written.
//! - Reads use a separate connection on the blocking pool. No call here blocks the async runtime.
//! - Unknown event kinds are stored and returned as-is, so a removed module never loses history.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use tokio::sync::oneshot;

mod dream;
mod files;
mod usage;
pub use usage::HelperUsage;
pub use files::{BackupCounts, backup_counts, gunzip_file, gzip_file};
pub use dream::{DreamCandidate, DreamRun, JudgedOp, MemoryChange, MemoryOp, NewCandidate};

const SCHEMA_VERSION: i64 = 12;

/// Event kinds whose text is searchable, and where the text is.
const SEARCH_KINDS: &str = "'user', 'assistant', 'review', 'advisor_note'";
const SEARCH_TEXT: &str = "coalesce(json_extract(body, '$.text'), json_extract(body, '$.content'))";
const SEARCH_TEXT_NEW: &str = "coalesce(json_extract(new.body, '$.text'), json_extract(new.body, '$.content'))";

/// One message that contains every search term.
#[derive(Clone, Debug)]
pub struct SearchHit {
    pub session_id: String,
    pub seq: i64,
    pub ts: i64,
    pub kind: String,
    /// The text around the first term, on one line.
    pub snippet: String,
}

/// Search terms: words split on spaces, LIKE wildcards removed, at most 5.
fn search_terms(query: &str) -> Vec<String> {
    query
        .replace(['%', '_', '\\'], " ")
        .split_whitespace()
        .take(5)
        .map(str::to_owned)
        .collect()
}

/// About `before` characters before the first match of `term` and `after` after it, newlines
/// folded to spaces.
fn snippet(text: &str, term: &str, before: usize, after: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    let needle: Vec<char> = term.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect();
    let at = if needle.is_empty() { None } else { lower.windows(needle.len()).position(|w| w == needle.as_slice()) };
    let at = at.unwrap_or(0);
    let start = at.saturating_sub(before);
    let end = (at + needle.len() + after).min(chars.len());
    let mut out: String = chars[start..end].iter().map(|c| if c.is_whitespace() { ' ' } else { *c }).collect();
    out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 {
        out.insert(0, '…');
    }
    if end < chars.len() {
        out.push('…');
    }
    out
}

/// One remembered fact: about the user (`scope` "user", `project` empty) or about one research
/// project (`scope` "project", `project` = normalized folder path).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Memory {
    pub id: i64,
    pub scope: String,
    pub project: String,
    pub content: String,
    /// "user" (written or edited in the app), "agent" (saved by the agent's tool) or "dream"
    /// (saved or changed by dreaming).
    pub origin: String,
    pub source_session: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    /// Item 64: when it was moved to the archive. Archived memories are not given to new
    /// sessions; the agent finds them with search_memories.
    pub archived_at: Option<i64>,
}

/// The duplicate key of a memory: same text ignoring case and outer spaces.
fn memory_key(content: &str) -> String {
    content.trim().split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

#[derive(Clone, Debug)]
pub struct StoredEvent {
    pub seq: i64,
    pub ts: i64,
    pub kind: String,
    pub client_id: Option<String>,
    pub body: Value,
}

impl StoredEvent {
    /// JSON shape sent to clients.
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "seq": self.seq,
            "ts": self.ts,
            "kind": self.kind,
            "clientId": self.client_id,
            "body": self.body,
        })
    }
}

#[derive(Clone, Debug)]
pub struct AppendResult {
    pub seq: i64,
    /// True when a user event with the same client id already existed. Nothing was written.
    pub duplicate: bool,
    /// The body as written (after redaction). Null for duplicates.
    pub body: Value,
}

pub struct DebateProgress {
    pub session: String,
    pub body: Value,
    pub auto_retried: bool,
}

#[derive(Clone, Debug)]
pub struct SessionRow {
    pub id: String,
    pub agent: String,
    pub agent_session_id: Option<String>,
    pub cwd: String,
    pub title: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    /// Model chosen for this session, applied each time it attaches to the agent.
    pub model: Option<String>,
    /// Per-session settings as a JSON object (e.g. reviewer options). None when never set.
    pub options: Option<String>,
}

#[derive(Clone, Debug)]
pub struct TurnUsage {
    pub session_id: String,
    pub ts: i64,
    /// Cumulative cost of the agent session at this turn end.
    pub cost: Option<f64>,
    pub used: Option<i64>,
    pub size: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct SessionListItem {
    pub row: SessionRow,
    /// Time of the last event in ms, or the creation time.
    pub last_activity: i64,
    /// Its bulky events are archived (they come back when it is opened or written to).
    pub archived: bool,
}

/// Event kinds an archive takes: they hold almost all the bytes, and no search, list or usage
/// view needs them.
const ARCHIVE_KINDS: &str = "'tool_call', 'tool_update', 'thought'";

/// One archived session: (session id, events, bytes before, bytes after).
pub type ArchiveResult = (String, usize, usize, usize);

/// Compress a session's bulky events into `archived` and delete them from `events`.
fn archive_tx(conn: &Connection, session_id: &str) -> Result<Option<ArchiveResult>> {
    use std::io::Write;
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if tx.query_row("SELECT 1 FROM archived WHERE session_id = ?1", [session_id], |_| Ok(())).optional()?.is_some() {
        return Ok(None);
    }
    let mut lines = String::new();
    let mut n = 0usize;
    {
        let mut stmt = tx.prepare(&format!(
            "SELECT seq, ts, kind, client_id, body FROM events WHERE session_id = ?1 AND kind IN ({ARCHIVE_KINDS}) ORDER BY seq"
        ))?;
        let mut rows = stmt.query([session_id])?;
        while let Some(r) = rows.next()? {
            let (seq, ts, kind, cid, body): (i64, i64, String, Option<String>, String) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
            lines.push_str(&serde_json::json!([seq, ts, kind, cid, body]).to_string());
            lines.push('\n');
            n += 1;
        }
    }
    if n == 0 {
        return Ok(None);
    }
    let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(lines.as_bytes())?;
    let data = enc.finish()?;
    tx.execute(
        "INSERT INTO archived (session_id, data, events, raw_bytes, archived_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![session_id, data, n as i64, lines.len() as i64, now_ms()],
    )?;
    tx.execute(&format!("DELETE FROM events WHERE session_id = ?1 AND kind IN ({ARCHIVE_KINDS})"), [session_id])?;
    tx.commit()?;
    Ok(Some((session_id.to_owned(), n, lines.len(), data.len())))
}

/// Put an archived session's events back. Returns whether it was archived. Runs on the writer
/// thread before any append, so seqs never clash with archived ones.
fn unarchive_tx(conn: &Connection, session_id: &str) -> Result<bool> {
    use std::io::Read;
    let data: Option<Vec<u8>> = conn
        .prepare_cached("SELECT data FROM archived WHERE session_id = ?1")?
        .query_row([session_id], |r| r.get(0))
        .optional()?;
    let Some(data) = data else { return Ok(false) };
    let mut text = String::new();
    flate2::read::DeflateDecoder::new(data.as_slice()).read_to_string(&mut text)?;
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    {
        let mut insert = tx.prepare("INSERT OR IGNORE INTO events (session_id, seq, ts, kind, client_id, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
        for line in text.lines().filter(|l| !l.is_empty()) {
            let v: Value = serde_json::from_str(line)?;
            insert.execute(params![session_id, v[0].as_i64(), v[1].as_i64(), v[2].as_str(), v[3].as_str(), v[4].as_str()])?;
        }
    }
    tx.execute("DELETE FROM archived WHERE session_id = ?1", [session_id])?;
    tx.commit()?;
    Ok(true)
}

enum WriteCmd {
    /// Any other write, run on the writer thread. The closure sends its own reply.
    Run(Box<dyn FnOnce(&Connection) + Send>),
    Append {
        session_id: String,
        kind: String,
        client_id: Option<String>,
        body: Value,
        finish_debate: bool,
        reply: oneshot::Sender<Result<AppendResult>>,
    },
    EnsureSession {
        id: String,
        agent: String,
        cwd: String,
        reply: oneshot::Sender<Result<SessionRow>>,
    },
    SetAgentSession {
        id: String,
        agent_session_id: Option<String>,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Bulk insert for imports and tests: one transaction, redaction applied.
    AppendBatch {
        session_id: String,
        events: Vec<BatchEvent>,
        /// Rewrite events whose id exists and whose kind or body changed (re-import).
        update: bool,
        reply: oneshot::Sender<Result<BatchResult>>,
    },
    SetTitle {
        id: String,
        title: String,
        reply: oneshot::Sender<Result<()>>,
    },
    SetAgent {
        id: String,
        agent: String,
        reply: oneshot::Sender<Result<()>>,
    },
    SetCwd {
        id: String,
        cwd: String,
        reply: oneshot::Sender<Result<()>>,
    },
    SetModel {
        id: String,
        model: Option<String>,
        reply: oneshot::Sender<Result<()>>,
    },
    SetOptions {
        id: String,
        options: String,
        reply: oneshot::Sender<Result<()>>,
    },
}

/// One event for `Store::append_batch`.
pub struct BatchEvent {
    pub kind: String,
    /// Stable id. An event whose id already exists in the session is skipped, so imports can be
    /// re-run safely.
    pub client_id: Option<String>,
    /// Original time in ms. Defaults to now.
    pub ts: Option<i64>,
    pub body: Value,
}

impl BatchEvent {
    pub fn new(kind: &str, body: Value) -> Self {
        Self { kind: kind.to_owned(), client_id: None, ts: None, body }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BatchResult {
    pub inserted: i64,
    pub skipped: i64,
    /// Existing events rewritten by `upsert_batch` because the import now reads more.
    pub updated: i64,
    /// Strings changed by secret redaction.
    pub redacted: i64,
}

#[derive(Clone)]
pub struct Store {
    tx: mpsc::Sender<WriteCmd>,
    read: Arc<Mutex<Connection>>,
    path: PathBuf,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn configure(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(())
}

fn migrate(conn: &Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(anyhow!("database schema {version} is newer than this app ({SCHEMA_VERSION})"));
    }
    if version < 1 {
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE sessions (
                 id TEXT PRIMARY KEY,
                 agent TEXT NOT NULL,
                 agent_session_id TEXT,
                 cwd TEXT NOT NULL,
                 title TEXT,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE TABLE events (
                 session_id TEXT NOT NULL REFERENCES sessions(id),
                 seq INTEGER NOT NULL,
                 ts INTEGER NOT NULL,
                 kind TEXT NOT NULL,
                 client_id TEXT,
                 body TEXT NOT NULL,
                 PRIMARY KEY (session_id, seq)
             ) WITHOUT ROWID;
             CREATE UNIQUE INDEX events_client_id ON events(session_id, client_id) WHERE client_id IS NOT NULL;
             PRAGMA user_version = 1;
             COMMIT;",
        )?;
    }
    if version < 2 {
        conn.execute_batch(
            "BEGIN;
             ALTER TABLE sessions ADD COLUMN model TEXT;
             PRAGMA user_version = 2;
             COMMIT;",
        )?;
    }
    if version < 3 {
        conn.execute_batch(
            "BEGIN;
             ALTER TABLE sessions ADD COLUMN options TEXT;
             PRAGMA user_version = 3;
             COMMIT;",
        )?;
    }
    if version < 4 {
        // Full-text search over messages. The trigram tokenizer matches any substring of three
        // or more characters, so Korean words match without their particles ("한국어" in
        // "한국어로"). Shorter queries still work through a scan. A trigger keeps it current,
        // whoever inserts the event.
        conn.execute_batch(&format!(
            "BEGIN;
             CREATE VIRTUAL TABLE search USING fts5(text, session_id UNINDEXED, seq UNINDEXED, tokenize = 'trigram');
             CREATE TRIGGER events_search AFTER INSERT ON events WHEN new.kind IN ({SEARCH_KINDS}) BEGIN
                 INSERT INTO search (text, session_id, seq)
                 SELECT t, new.session_id, new.seq FROM (SELECT {SEARCH_TEXT_NEW} AS t) WHERE t IS NOT NULL AND t <> '';
             END;
             INSERT INTO search (text, session_id, seq)
                 SELECT t, session_id, seq FROM (SELECT {SEARCH_TEXT} AS t, session_id, seq FROM events WHERE kind IN ({SEARCH_KINDS}))
                 WHERE t IS NOT NULL AND t <> '';
             PRAGMA user_version = 4;
             COMMIT;"
        ))?;
    }
    if version < 5 {
        // Item 4-55: Scheduled send no longer uses this table. Session deletion clears legacy rows.
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE scheduled (
                 id INTEGER PRIMARY KEY,
                 session_id TEXT NOT NULL REFERENCES sessions(id),
                 text TEXT NOT NULL,
                 run_at INTEGER NOT NULL,
                 created_at INTEGER NOT NULL,
                 sent_at INTEGER
             );
             CREATE INDEX scheduled_due ON scheduled(run_at) WHERE sent_at IS NULL;
             PRAGMA user_version = 5;
             COMMIT;",
        )?;
    }
    if version < 6 {
        // Archived sessions: their bulky events (tool calls, tool results, thoughts), compressed.
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE archived (
                 session_id TEXT PRIMARY KEY REFERENCES sessions(id),
                 data BLOB NOT NULL,
                 events INTEGER NOT NULL,
                 raw_bytes INTEGER NOT NULL,
                 archived_at INTEGER NOT NULL
             );
             PRAGMA user_version = 6;
             COMMIT;",
        )?;
    }
    if version < 7 {
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE memories (
                 id INTEGER PRIMARY KEY,
                 scope TEXT NOT NULL,
                 project TEXT NOT NULL DEFAULT '',
                 content TEXT NOT NULL,
                 content_key TEXT NOT NULL,
                 origin TEXT NOT NULL,
                 source_session TEXT,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 UNIQUE (scope, project, content_key)
             );
             PRAGMA user_version = 7;
             COMMIT;",
        )?;
    }
    if version < 8 {
        // Research journal: one entry per local day. Events get a time index for day queries.
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE journal (
                 day TEXT PRIMARY KEY,
                 text TEXT NOT NULL,
                 sessions INTEGER NOT NULL,
                 model TEXT,
                 created_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS events_ts ON events(ts);
             PRAGMA user_version = 8;
             COMMIT;",
        )?;
    }
    if version < 9 {
        // Dreaming: reading positions, candidates, runs, and a record of every memory change.
        dream::migrate_v9(conn)?;
    }
    if version < 10 {
        // What helper work (reviews, dreaming, journal, summaries, side chats) cost.
        usage::migrate_v10(conn)?;
    }
    if version < 11 {
        // Item 64: memories moved to the archive are kept but not given to new sessions.
        conn.execute_batch(
            "BEGIN;
             ALTER TABLE memories ADD COLUMN archived_at INTEGER;
             PRAGMA user_version = 11;
             COMMIT;",
        )?;
    }
    if version < 12 {
        // Item 4-59: a debate checkpoint belongs to the session and dies with it.
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE debate_progress (
                 session TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
                 body TEXT NOT NULL,
                 auto_retried INTEGER NOT NULL DEFAULT 0,
                 updated_at INTEGER NOT NULL
             );
             PRAGMA user_version = 12;
             COMMIT;",
        )?;
    }
    Ok(())
}

/// `YYYY-MM-DD` with a real month and day.
pub fn valid_day(day: &str) -> bool {
    let b = day.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && day.chars().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
        && (1..=12).contains(&day[5..7].parse::<u32>().unwrap_or(0))
        && (1..=31).contains(&day[8..10].parse::<u32>().unwrap_or(0))
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let writer = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        configure(&writer)?;
        migrate(&writer)?;
        let reader = Connection::open(path)?;
        configure(&reader)?;

        let (tx, rx) = mpsc::channel::<WriteCmd>();
        std::thread::Builder::new()
            .name("labdesk-store-writer".into())
            .spawn(move || writer_loop(writer, rx))?;
        Ok(Self { tx, read: Arc::new(Mutex::new(reader)), path: path.to_owned() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn send(&self, cmd: WriteCmd) -> Result<()> {
        self.tx.send(cmd).map_err(|_| anyhow!("store writer stopped"))
    }

    /// Append one event. For `client_id`, a second append with the same id is a no-op that
    /// returns the original `seq` with `duplicate = true`.
    pub async fn append(&self, session_id: &str, kind: &str, client_id: Option<&str>, body: Value) -> Result<AppendResult> {
        self.append_event(session_id, kind, client_id, body, false).await
    }

    /// Has this client message already been stored in this session?
    pub async fn has_client_event(&self, session_id: &str, client_id: &str) -> Result<bool> {
        let (session_id, client_id) = (session_id.to_owned(), client_id.to_owned());
        self.read(move |conn| Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE session_id = ?1 AND client_id = ?2)",
            [session_id, client_id],
            |r| r.get(0),
        )?)).await
    }

    /// Store the debate's terminal event and clear its checkpoint together.
    pub async fn finish_debate(&self, session_id: &str, kind: &str, body: Value) -> Result<AppendResult> {
        self.append_event(session_id, kind, None, body, true).await
    }

    async fn append_event(&self, session_id: &str, kind: &str, client_id: Option<&str>, body: Value, finish_debate: bool) -> Result<AppendResult> {
        let (reply, rx) = oneshot::channel();
        self.send(WriteCmd::Append {
            session_id: session_id.to_owned(),
            kind: kind.to_owned(),
            client_id: client_id.map(str::to_owned),
            body,
            finish_debate,
            reply,
        })?;
        rx.await.map_err(|_| anyhow!("store writer dropped reply"))?
    }

    pub async fn append_batch(&self, session_id: &str, events: Vec<BatchEvent>) -> Result<BatchResult> {
        let (reply, rx) = oneshot::channel();
        self.send(WriteCmd::AppendBatch { session_id: session_id.to_owned(), events, update: false, reply })?;
        rx.await.map_err(|_| anyhow!("store writer dropped reply"))?
    }

    /// Like `append_batch`, but an event whose id exists is rewritten in place (same seq and
    /// time) when its kind or body differs. Its search entry is rebuilt.
    pub async fn upsert_batch(&self, session_id: &str, events: Vec<BatchEvent>) -> Result<BatchResult> {
        let (reply, rx) = oneshot::channel();
        self.send(WriteCmd::AppendBatch { session_id: session_id.to_owned(), events, update: true, reply })?;
        rx.await.map_err(|_| anyhow!("store writer dropped reply"))?
    }

    pub async fn ensure_session(&self, id: &str, agent: &str, cwd: &str) -> Result<SessionRow> {
        let (reply, rx) = oneshot::channel();
        self.send(WriteCmd::EnsureSession { id: id.to_owned(), agent: agent.to_owned(), cwd: cwd.to_owned(), reply })?;
        rx.await.map_err(|_| anyhow!("store writer dropped reply"))?
    }

    pub async fn set_title(&self, id: &str, title: &str) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(WriteCmd::SetTitle { id: id.to_owned(), title: title.to_owned(), reply })?;
        rx.await.map_err(|_| anyhow!("store writer dropped reply"))?
    }

    /// Item 4-51: the harness a session runs on ("pi", "agy", or the main agent's name).
    pub async fn set_agent(&self, id: &str, agent: &str) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(WriteCmd::SetAgent { id: id.to_owned(), agent: agent.to_owned(), reply })?;
        rx.await.map_err(|_| anyhow!("store writer dropped reply"))?
    }

    pub async fn set_cwd(&self, id: &str, cwd: &str) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(WriteCmd::SetCwd { id: id.to_owned(), cwd: cwd.to_owned(), reply })?;
        rx.await.map_err(|_| anyhow!("store writer dropped reply"))?
    }

    /// Replace the session's settings object (JSON text).
    pub async fn set_options(&self, id: &str, options: &str) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(WriteCmd::SetOptions { id: id.to_owned(), options: options.to_owned(), reply })?;
        rx.await.map_err(|_| anyhow!("store writer dropped reply"))?
    }

    pub async fn set_model(&self, id: &str, model: Option<&str>) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(WriteCmd::SetModel { id: id.to_owned(), model: model.map(str::to_owned), reply })?;
        rx.await.map_err(|_| anyhow!("store writer dropped reply"))?
    }

    pub async fn set_agent_session(&self, id: &str, agent_session_id: Option<&str>) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.send(WriteCmd::SetAgentSession {
            id: id.to_owned(),
            agent_session_id: agent_session_id.map(str::to_owned),
            reply,
        })?;
        rx.await.map_err(|_| anyhow!("store writer dropped reply"))?
    }

    async fn write_sql<T: Send + 'static>(&self, f: impl FnOnce(&Connection) -> Result<T> + Send + 'static) -> Result<T> {
        let (tx, rx) = oneshot::channel();
        self.send(WriteCmd::Run(Box::new(move |conn| {
            let _ = tx.send(f(conn));
        })))?;
        rx.await.map_err(|_| anyhow!("store writer stopped"))?
    }

    async fn read<T: Send + 'static>(&self, f: impl FnOnce(&Connection) -> Result<T> + Send + 'static) -> Result<T> {
        let read = self.read.clone();
        tokio::task::spawn_blocking(move || {
            let conn = read.lock().map_err(|_| anyhow!("read connection poisoned"))?;
            f(&conn)
        })
        .await?
    }

    pub async fn save_debate_progress(&self, session: &str, mut body: Value, auto_retried: bool) -> Result<()> {
        let session = session.to_owned();
        self.write_sql(move |conn| {
            labdesk_redaction::redact_json(&mut body);
            conn.execute(
                "INSERT INTO debate_progress (session, body, auto_retried, updated_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(session) DO UPDATE SET body = excluded.body, auto_retried = excluded.auto_retried, updated_at = excluded.updated_at",
                params![session, body.to_string(), auto_retried, now_ms()],
            )?;
            Ok(())
        }).await
    }

    pub async fn list_debate_progress(&self) -> Result<Vec<DebateProgress>> {
        self.read(|conn| {
            let mut stmt = conn.prepare("SELECT session, body, auto_retried FROM debate_progress")?;
            let rows = stmt.query_map([], |r| {
                let body: String = r.get(1)?;
                Ok(DebateProgress {
                    session: r.get(0)?,
                    body: serde_json::from_str(&body).unwrap_or(Value::String(body)),
                    auto_retried: r.get(2)?,
                })
            })?.collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        }).await
    }

    pub async fn delete_debate_progress(&self, session: &str) -> Result<()> {
        let session = session.to_owned();
        self.write_sql(move |conn| {
            conn.execute("DELETE FROM debate_progress WHERE session = ?1", [session])?;
            Ok(())
        }).await
    }

    pub async fn debate_was_resumed(&self, session: &str, seq: i64) -> Result<bool> {
        let session = session.to_owned();
        self.read(move |conn| {
            Ok(conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM events WHERE session_id = ?1 AND seq > ?2
                 AND kind = 'debate' AND json_extract(body, '$.resumes') = ?2)",
                params![session, seq], |r| r.get(0),
            )?)
        }).await
    }

    /// The newest `limit` events in ascending order, plus whether older events exist.
    pub async fn recent(&self, session_id: &str, limit: usize) -> Result<(Vec<StoredEvent>, bool)> {
        self.page(session_id, i64::MAX, limit).await
    }

    /// Up to `limit` events with `seq < before`, in ascending order, plus whether more exist.
    pub async fn page(&self, session_id: &str, before: i64, limit: usize) -> Result<(Vec<StoredEvent>, bool)> {
        let session_id = session_id.to_owned();
        self.read(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT seq, ts, kind, client_id, body FROM events
                 WHERE session_id = ?1 AND seq < ?2 ORDER BY seq DESC LIMIT ?3",
            )?;
            let mut rows: Vec<StoredEvent> = stmt
                .query_map(params![session_id, before, (limit + 1) as i64], |r| {
                    let body: String = r.get(4)?;
                    Ok(StoredEvent {
                        seq: r.get(0)?,
                        ts: r.get(1)?,
                        kind: r.get(2)?,
                        client_id: r.get(3)?,
                        body: serde_json::from_str(&body).unwrap_or(Value::String(body)),
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            let has_more = rows.len() > limit;
            rows.truncate(limit);
            rows.reverse();
            Ok((rows, has_more))
        })
        .await
    }

    /// The events of a session with one of `kinds`, oldest first, at most `limit` (the newest).
    /// `like` filters the body text (SQL LIKE pattern) for the kinds in `like_kinds`.
    pub async fn events_of_kinds(
        &self,
        session_id: &str,
        kinds: &[&str],
        like_kinds: &[&str],
        like: &str,
        limit: usize,
    ) -> Result<Vec<StoredEvent>> {
        let session_id = session_id.to_owned();
        let kinds: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
        let like_kinds: Vec<String> = like_kinds.iter().map(|k| k.to_string()).collect();
        let like = like.to_owned();
        self.read(move |conn| {
            let list = |v: &[String]| v.iter().map(|k| format!("'{}'", k.replace('\'', "''"))).collect::<Vec<_>>().join(",");
            let like_kinds_sql = if like_kinds.is_empty() { "''".to_owned() } else { list(&like_kinds) };
            let sql = format!(
                "SELECT seq, ts, kind, client_id, body FROM events
                 WHERE session_id = ?1 AND kind IN ({}) AND (kind NOT IN ({like_kinds_sql}) OR body LIKE ?2)
                 ORDER BY seq DESC LIMIT ?3",
                list(&kinds)
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut rows: Vec<StoredEvent> = stmt
                .query_map(params![session_id, like, limit as i64], |r| {
                    let body: String = r.get(4)?;
                    Ok(StoredEvent {
                        seq: r.get(0)?,
                        ts: r.get(1)?,
                        kind: r.get(2)?,
                        client_id: r.get(3)?,
                        body: serde_json::from_str(&body).unwrap_or(Value::String(body)),
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            rows.reverse();
            Ok(rows)
        })
        .await
    }

    pub async fn get_session(&self, id: &str) -> Result<Option<SessionRow>> {
        let id = id.to_owned();
        self.read(move |conn| Ok(read_session(conn, &id)?)).await
    }

    /// Every session, most recent activity first. Activity is the time of the session's last event
    /// (imported sessions keep their original times), or its creation time when it has none.
    pub async fn list_sessions(&self) -> Result<Vec<SessionListItem>> {
        self.read(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, agent, agent_session_id, cwd, title, created_at, updated_at, last_ts, model, options, archived FROM (
                     SELECT s.*, (SELECT ts FROM events e WHERE e.session_id = s.id ORDER BY seq DESC LIMIT 1) AS last_ts,
                            EXISTS (SELECT 1 FROM archived a WHERE a.session_id = s.id) AS archived
                     FROM sessions s)
                 ORDER BY COALESCE(last_ts, created_at) DESC, created_at DESC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    let created_at: i64 = r.get(5)?;
                    Ok(SessionListItem {
                        row: SessionRow {
                            id: r.get(0)?,
                            agent: r.get(1)?,
                            agent_session_id: r.get(2)?,
                            cwd: r.get(3)?,
                            title: r.get(4)?,
                            created_at,
                            updated_at: r.get(6)?,
                            model: r.get(8)?,
                            options: r.get(9)?,
                        },
                        last_activity: r.get::<_, Option<i64>>(7)?.unwrap_or(created_at),
                        archived: r.get(10)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .await
    }

    /// Usage recorded at each turn end, oldest first per session:
    /// (session id, time, cumulative cost, context tokens used, context size).
    pub async fn turn_usages(&self) -> Result<Vec<TurnUsage>> {
        self.read(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT session_id, ts,
                        json_extract(body, '$.usage.cost.amount'),
                        json_extract(body, '$.usage.used'),
                        json_extract(body, '$.usage.size')
                 FROM events WHERE kind = 'turn_end' ORDER BY session_id, seq",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(TurnUsage {
                        session_id: r.get(0)?,
                        ts: r.get(1)?,
                        cost: r.get::<_, Option<f64>>(2)?,
                        used: r.get::<_, Option<i64>>(3)?,
                        size: r.get::<_, Option<i64>>(4)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .await
    }

    /// Messages that contain every term of `query` (case-insensitive substrings), newest first.
    pub async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let terms = search_terms(query);
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        self.read(move |conn| {
            let cond = (1..=terms.len()).map(|i| format!("s.text LIKE ?{i}")).collect::<Vec<_>>().join(" AND ");
            let sql = format!(
                "SELECT s.session_id, s.seq, e.ts, e.kind, s.text FROM search s
                 JOIN events e ON e.session_id = s.session_id AND e.seq = s.seq
                 WHERE {cond} ORDER BY e.ts DESC, s.rowid DESC LIMIT {limit}"
            );
            let patterns: Vec<String> = terms.iter().map(|t| format!("%{t}%")).collect();
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(patterns.iter()), |r| {
                    let text: String = r.get(4)?;
                    Ok(SearchHit {
                        session_id: r.get(0)?,
                        seq: r.get(1)?,
                        ts: r.get(2)?,
                        kind: r.get(3)?,
                        snippet: snippet(&text, &terms[0], 40, 120),
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .await
    }

    /// Write a consistent, compacted copy of the database to `dest` (which must not exist). Uses
    /// its own connection, so reads and writes go on meanwhile.
    pub async fn backup_to(&self, dest: PathBuf) -> Result<()> {
        let src = self.path.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let conn = Connection::open_with_flags(&src, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            conn.busy_timeout(std::time::Duration::from_secs(10))?;
            conn.execute("VACUUM INTO ?1", [dest.to_string_lossy()])?;
            Ok(())
        })
        .await?
    }

    /// The local time as `YYYYMMDD-HHMMSS`, from SQLite (it knows the time zone).
    pub async fn local_stamp(&self) -> Result<String> {
        self.read(|conn| Ok(conn.query_row("SELECT strftime('%Y%m%d-%H%M%S', 'now', 'localtime')", [], |r| r.get(0))?))
            .await
    }

    /// Item 4-61: format the two paper run deadlines in the local time zone.
    pub async fn paper_run_times(&self, ends_at: u64, loop_ends_at: u64) -> Result<(String, String)> {
        self.read(move |conn| {
            Ok(conn.query_row(
                "SELECT strftime('%m-%d %H:%M', ?1, 'unixepoch', 'localtime'),
                        strftime('%m-%d %H:%M', ?2, 'unixepoch', 'localtime')",
                [(ends_at / 1000) as i64, (loop_ends_at / 1000) as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        }).await
    }

    /// Archive every session whose last event is older than `before` (ms) and that has bulky
    /// events, except those in `skip`. One transaction per session.
    pub async fn archive_idle(&self, before: i64, skip: Vec<String>) -> Result<Vec<ArchiveResult>> {
        let candidates: Vec<String> = self
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT s.id FROM sessions s
                     WHERE NOT EXISTS (SELECT 1 FROM archived a WHERE a.session_id = s.id)
                       AND COALESCE((SELECT MAX(ts) FROM events e WHERE e.session_id = s.id), s.created_at) < ?1",
                )?;
                let ids = stmt.query_map([before], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(ids)
            })
            .await?;
        let mut out = Vec::new();
        for id in candidates.into_iter().filter(|id| !skip.contains(id)) {
            let done = self.write_sql(move |conn| archive_tx(conn, &id)).await?;
            out.extend(done);
        }
        Ok(out)
    }

    /// Bring an archived session's events back (no-op when it is not archived).
    pub async fn unarchive(&self, session_id: &str) -> Result<bool> {
        let id = session_id.to_owned();
        self.write_sql(move |conn| unarchive_tx(conn, &id)).await
    }

    /// Remove a session with its events, search rows and archive.
    /// Returns false when there was no such session.
    pub async fn delete_session(&self, session_id: &str) -> Result<bool> {
        let id = session_id.to_owned();
        self.write_sql(move |conn| {
            let tx = conn.unchecked_transaction()?;
            tx.execute("DELETE FROM search WHERE session_id = ?1", [&id])?;
            tx.execute("DELETE FROM events WHERE session_id = ?1", [&id])?;
            tx.execute("DELETE FROM scheduled WHERE session_id = ?1", [&id])?;
            tx.execute("DELETE FROM archived WHERE session_id = ?1", [&id])?;
            let n = tx.execute("DELETE FROM sessions WHERE id = ?1", [&id])?;
            tx.commit()?;
            Ok(n > 0)
        })
        .await
    }

    /// Sessions with no live or archived events.
    pub async fn empty_sessions(&self) -> Result<Vec<String>> {
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id FROM sessions s
                 WHERE NOT EXISTS (SELECT 1 FROM events e WHERE e.session_id = s.id)
                   AND NOT EXISTS (SELECT 1 FROM archived a WHERE a.session_id = s.id)",
            )?;
            let ids = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
            Ok(ids)
        })
        .await
    }

    /// Save a memory. Returns its id and whether the same text was already saved.
    pub async fn add_memory(&self, scope: &str, project: &str, content: &str, origin: &str, source_session: Option<&str>) -> Result<(i64, bool)> {
        let (scope, project, content, origin) = (scope.to_owned(), project.to_owned(), content.trim().to_owned(), origin.to_owned());
        let source = source_session.map(str::to_owned);
        self.write_sql(move |conn| {
            let key = memory_key(&content);
            if let Some((id, archived)) = conn
                .query_row("SELECT id, archived_at FROM memories WHERE scope = ?1 AND project = ?2 AND content_key = ?3", params![scope, project, key], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?))
                })
                .optional()?
            {
                // Saved again: an archived copy is needed again, so it comes back to the front,
                // recorded like any other move so it shows and can be undone.
                if archived.is_some() {
                    let ts = now_ms();
                    conn.execute("UPDATE memories SET archived_at = NULL, updated_at = ?2 WHERE id = ?1", params![id, ts])?;
                    let ev = serde_json::json!({ "savedAgain": true });
                    dream::record(conn, 0, None, Some(id), &scope, &project, "unarchive", Some(&content), Some(&content), Some(&origin), "같은 기억이 다시 저장됨", &ev, ts)?;
                }
                return Ok((id, true));
            }
            let ts = now_ms();
            conn.execute(
                "INSERT INTO memories (scope, project, content, content_key, origin, source_session, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                params![scope, project, content, key, origin, source, ts],
            )?;
            Ok((conn.last_insert_rowid(), false))
        })
        .await
    }

    /// Memories of one scope, newest first. `project` limits project memories to one folder.
    pub async fn list_memories(&self, scope: &str, project: Option<&str>) -> Result<Vec<Memory>> {
        let (scope, project) = (scope.to_owned(), project.map(str::to_owned));
        self.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, scope, project, content, origin, source_session, created_at, updated_at, archived_at FROM memories
                 WHERE scope = ?1 AND (?2 IS NULL OR project = ?2) ORDER BY updated_at DESC, id DESC",
            )?;
            let rows = stmt
                .query_map(params![scope, project], |r| {
                    Ok(Memory {
                        id: r.get(0)?,
                        scope: r.get(1)?,
                        project: r.get(2)?,
                        content: r.get(3)?,
                        origin: r.get(4)?,
                        source_session: r.get(5)?,
                        created_at: r.get(6)?,
                        updated_at: r.get(7)?,
                        archived_at: r.get(8)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
    }

    /// Change a memory's text in the app. The memory counts as the user's own from then on.
    /// False when there is no such memory or the text is already saved.
    pub async fn update_memory(&self, id: i64, content: &str) -> Result<bool> {
        let content = content.trim().to_owned();
        self.write_sql(move |conn| {
            let key = memory_key(&content);
            let n = conn.execute(
                "UPDATE OR IGNORE memories SET content = ?2, content_key = ?3, origin = 'user', updated_at = ?4 WHERE id = ?1",
                params![id, content, key, now_ms()],
            )?;
            Ok(n > 0)
        })
        .await
    }

    /// A memory's scope and project folder.
    pub async fn memory_scope(&self, id: i64) -> Result<Option<(String, String)>> {
        self.read(move |conn| Ok(conn.query_row("SELECT scope, project FROM memories WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?))
            .await
    }

    pub async fn delete_memory(&self, id: i64) -> Result<bool> {
        self.write_sql(move |conn| Ok(conn.execute("DELETE FROM memories WHERE id = ?1", [id])? > 0)).await
    }

    /// Every project folder that has memories, with their counts.
    pub async fn memory_projects(&self) -> Result<Vec<(String, i64)>> {
        self.read(|conn| {
            let mut stmt = conn.prepare("SELECT project, COUNT(*) FROM memories WHERE scope = 'project' GROUP BY project ORDER BY project")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
    }

    pub async fn event_count(&self, session_id: &str) -> Result<i64> {
        let session_id = session_id.to_owned();
        self.read(move |conn| Ok(conn.query_row("SELECT COUNT(*) FROM events WHERE session_id = ?1", [session_id], |r| r.get(0))?))
            .await
    }
}

fn read_session(conn: &Connection, id: &str) -> rusqlite::Result<Option<SessionRow>> {
    conn.query_row(
        "SELECT id, agent, agent_session_id, cwd, title, created_at, updated_at, model, options FROM sessions WHERE id = ?1",
        [id],
        |r| {
            Ok(SessionRow {
                id: r.get(0)?,
                agent: r.get(1)?,
                agent_session_id: r.get(2)?,
                cwd: r.get(3)?,
                title: r.get(4)?,
                created_at: r.get(5)?,
                updated_at: r.get(6)?,
                model: r.get(7)?,
                options: r.get(8)?,
            })
        },
    )
    .optional()
}

/// Next `seq` for a session. The writer thread is the only caller, so the cache stays exact.
fn next_seq_for(cache: &mut HashMap<String, i64>, conn: &Connection, session_id: &str) -> rusqlite::Result<i64> {
    if let Some(s) = cache.get_mut(session_id) {
        let v = *s;
        *s += 1;
        return Ok(v);
    }
    let max: Option<i64> =
        conn.query_row("SELECT MAX(seq) FROM events WHERE session_id = ?1", [session_id], |r| r.get(0))?;
    let v = max.unwrap_or(0) + 1;
    cache.insert(session_id.to_owned(), v + 1);
    Ok(v)
}

fn writer_loop(conn: Connection, rx: mpsc::Receiver<WriteCmd>) {
    let mut next_seq: HashMap<String, i64> = HashMap::new();

    while let Ok(cmd) = rx.recv() {
        match cmd {
            WriteCmd::Run(f) => f(&conn),
            WriteCmd::Append { session_id, kind, client_id, mut body, finish_debate, reply } => {
                let result = (|| -> Result<AppendResult> {
                    if unarchive_tx(&conn, &session_id)? {
                        next_seq.remove(&session_id);
                    }
                    if let Some(cid) = &client_id {
                        let existing: Option<i64> = conn
                            .query_row(
                                "SELECT seq FROM events WHERE session_id = ?1 AND client_id = ?2",
                                params![session_id, cid],
                                |r| r.get(0),
                            )
                            .optional()?;
                        if let Some(seq) = existing {
                            return Ok(AppendResult { seq, duplicate: true, body: Value::Null });
                        }
                    }
                    labdesk_redaction::redact_json(&mut body);
                    let seq = next_seq_for(&mut next_seq, &conn, &session_id)?;
                    let ts = now_ms();
                    let tx = finish_debate.then(|| conn.unchecked_transaction()).transpose()?;
                    conn.prepare_cached(
                        "INSERT INTO events (session_id, seq, ts, kind, client_id, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    )?
                    .execute(params![session_id, seq, ts, kind, client_id, body.to_string()])?;
                    conn.prepare_cached("UPDATE sessions SET updated_at = ?2 WHERE id = ?1")?
                        .execute(params![session_id, ts])?;
                    if let Some(tx) = tx {
                        tx.execute("DELETE FROM debate_progress WHERE session = ?1", [&session_id])?;
                        tx.commit()?;
                    }
                    Ok(AppendResult { seq, duplicate: false, body })
                })();
                if result.is_err() {
                    // The cached counter may be ahead of the table now; reload it next time.
                    next_seq.remove(&session_id);
                }
                let _ = reply.send(result);
            }
            WriteCmd::AppendBatch { session_id, events, update, reply } => {
                let result = (|| -> Result<BatchResult> {
                    if unarchive_tx(&conn, &session_id)? {
                        next_seq.remove(&session_id);
                    }
                    // IMMEDIATE takes the write lock up front, so another process writing in between cannot
                    // invalidate this transaction's snapshot (SQLITE_BUSY_SNAPSHOT).
                    let tx = rusqlite::Transaction::new_unchecked(&conn, rusqlite::TransactionBehavior::Immediate)?;
                    let mut out = BatchResult::default();
                    {
                        let mut exists = tx.prepare_cached(
                            "SELECT seq, kind, body FROM events WHERE session_id = ?1 AND client_id = ?2",
                        )?;
                        let mut insert = tx.prepare_cached(
                            "INSERT INTO events (session_id, seq, ts, kind, client_id, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        )?;
                        for mut ev in events {
                            if let Some(cid) = &ev.client_id {
                                let found: Option<(i64, String, String)> = exists
                                    .query_row(params![session_id, cid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                                    .optional()?;
                                if let Some((seq, kind, body)) = found {
                                    if update {
                                        let n = labdesk_redaction::redact_json(&mut ev.body) as i64;
                                        let new_body = ev.body.to_string();
                                        if kind != ev.kind || body != new_body {
                                            tx.execute(
                                                "UPDATE events SET kind = ?3, body = ?4 WHERE session_id = ?1 AND seq = ?2",
                                                params![session_id, seq, ev.kind, new_body],
                                            )?;
                                            tx.execute("DELETE FROM search WHERE session_id = ?1 AND seq = ?2", params![session_id, seq])?;
                                            tx.execute(
                                                &format!(
                                                    "INSERT INTO search (text, session_id, seq)
                                                     SELECT t, session_id, seq FROM (SELECT {SEARCH_TEXT} AS t, session_id, seq FROM events
                                                         WHERE session_id = ?1 AND seq = ?2 AND kind IN ({SEARCH_KINDS}))
                                                     WHERE t IS NOT NULL AND t <> ''"
                                                ),
                                                params![session_id, seq],
                                            )?;
                                            out.updated += 1;
                                            out.redacted += n;
                                            continue;
                                        }
                                    }
                                    out.skipped += 1;
                                    continue;
                                }
                            }
                            out.redacted += labdesk_redaction::redact_json(&mut ev.body) as i64;
                            let seq = next_seq_for(&mut next_seq, &tx, &session_id)?;
                            insert.execute(params![
                                session_id,
                                seq,
                                ev.ts.unwrap_or_else(now_ms),
                                ev.kind,
                                ev.client_id,
                                ev.body.to_string()
                            ])?;
                            out.inserted += 1;
                        }
                    }
                    tx.commit()?;
                    Ok(out)
                })();
                if result.is_err() {
                    next_seq.remove(&session_id);
                }
                let _ = reply.send(result);
            }
            WriteCmd::SetTitle { id, title, reply } => {
                let result = conn
                    .execute("UPDATE sessions SET title = ?2 WHERE id = ?1", params![id, title])
                    .map(|_| ())
                    .map_err(Into::into);
                let _ = reply.send(result);
            }
            WriteCmd::SetOptions { id, options, reply } => {
                let result = conn
                    .execute("UPDATE sessions SET options = ?2 WHERE id = ?1", params![id, options])
                    .map(|_| ())
                    .map_err(Into::into);
                let _ = reply.send(result);
            }
            WriteCmd::SetModel { id, model, reply } => {
                let result = conn
                    .execute("UPDATE sessions SET model = ?2 WHERE id = ?1", params![id, model])
                    .map(|_| ())
                    .map_err(Into::into);
                let _ = reply.send(result);
            }
            WriteCmd::SetAgent { id, agent, reply } => {
                let result = conn
                    .execute("UPDATE sessions SET agent = ?2 WHERE id = ?1", params![id, agent])
                    .map(|_| ())
                    .map_err(Into::into);
                let _ = reply.send(result);
            }
            WriteCmd::SetCwd { id, cwd, reply } => {
                let result = conn
                    .execute("UPDATE sessions SET cwd = ?2 WHERE id = ?1", params![id, cwd])
                    .map(|_| ())
                    .map_err(Into::into);
                let _ = reply.send(result);
            }
            WriteCmd::EnsureSession { id, agent, cwd, reply } => {
                let result = (|| -> Result<SessionRow> {
                    let ts = now_ms();
                    conn.execute(
                        "INSERT OR IGNORE INTO sessions (id, agent, cwd, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
                        params![id, agent, cwd, ts],
                    )?;
                    read_session(&conn, &id)?.ok_or_else(|| anyhow!("session {id} missing after insert"))
                })();
                let _ = reply.send(result);
            }
            WriteCmd::SetAgentSession { id, agent_session_id, reply } => {
                let result = conn
                    .execute(
                        "UPDATE sessions SET agent_session_id = ?2, updated_at = ?3 WHERE id = ?1",
                        params![id, agent_session_id, now_ms()],
                    )
                    .map(|_| ())
                    .map_err(Into::into);
                let _ = reply.send(result);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_db(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("labdesk-store-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("test.db")
    }

    #[test]
    fn days_are_checked() {
        assert!(valid_day("2026-11-18"));
        assert!(!valid_day("2026-13-01"));
        assert!(!valid_day("2026-11-1"));
        assert!(!valid_day("2026-11-18' OR 1=1"));
        assert!(!valid_day("abcd-ef-gh"));
    }

    #[tokio::test]
    async fn memories_dedupe_list_update_delete() {
        let store = Store::open(&temp_db("memory")).unwrap();
        let (a, dup) = store.add_memory("user", "", "Prefers answers in Korean", "agent", Some("s-1")).await.unwrap();
        assert!(!dup);
        let (b, dup) = store.add_memory("user", "", "  prefers answers   in korean ", "user", None).await.unwrap();
        assert!(dup && a == b);
        store.add_memory("project", "c:/p1", "Data is in data/raw", "agent", None).await.unwrap();
        store.add_memory("project", "c:/p2", "Uses R", "user", None).await.unwrap();
        assert_eq!(store.list_memories("user", None).await.unwrap().len(), 1);
        assert_eq!(store.list_memories("project", Some("c:/p1")).await.unwrap()[0].content, "Data is in data/raw");
        assert_eq!(store.memory_projects().await.unwrap(), vec![("c:/p1".to_owned(), 1), ("c:/p2".to_owned(), 1)]);
        assert!(store.update_memory(a, "Prefers short answers in Korean").await.unwrap());
        assert_eq!(store.list_memories("user", None).await.unwrap()[0].content, "Prefers short answers in Korean");
        assert!(store.delete_memory(a).await.unwrap());
        assert!(store.list_memories("user", None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn upsert_rewrites_changed_events() {
        let store = Store::open(&temp_db("upsert")).unwrap();
        store.ensure_session("os-1", "omp", "C:/x").await.unwrap();
        let ev = |kind: &str, id: &str, text: &str| BatchEvent { kind: kind.into(), client_id: Some(id.into()), ts: Some(1), body: json!({ "text": text }) };
        store.append_batch("os-1", vec![ev("user", "m1", ""), ev("assistant", "m2", "답변"), ev("user", "m3", "app made")]).await.unwrap();
        let r = store
            .upsert_batch("os-1", vec![ev("user", "m1", "메모 내용 복구"), ev("assistant", "m2", "답변"), ev("system", "m3", "app made"), ev("user", "m4", "new")])
            .await
            .unwrap();
        assert_eq!((r.updated, r.skipped, r.inserted), (2, 1, 1));
        let (events, _) = store.recent("os-1", 10).await.unwrap();
        assert_eq!(events.iter().map(|e| (e.seq, e.kind.as_str())).collect::<Vec<_>>(), vec![(1, "user"), (2, "assistant"), (3, "system"), (4, "user")]);
        assert_eq!(events[0].body["text"], "메모 내용 복구");
        assert_eq!(store.search("메모 내용", 10).await.unwrap().len(), 1);
        assert!(store.search("app made", 10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn debate_progress_overwrites_and_is_cleared_with_the_result_or_session() {
        let store = Store::open(&temp_db("debate-progress")).unwrap();
        store.ensure_session("a", "omp", "C:/x").await.unwrap();
        let turns = json!({ "turns": [[{ "text": "first" }]], "phase": "turns" });
        store.save_debate_progress("a", turns.clone(), false).await.unwrap();
        let rows = store.list_debate_progress().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session, "a");
        assert_eq!(rows[0].body, turns);
        assert!(!rows[0].auto_retried);

        let judge = json!({ "turns": turns["turns"], "phase": "judge" });
        store.save_debate_progress("a", judge.clone(), true).await.unwrap();
        let rows = store.list_debate_progress().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].body, judge);
        assert!(rows[0].auto_retried);
        store.delete_debate_progress("a").await.unwrap();
        assert!(store.list_debate_progress().await.unwrap().is_empty());

        store.save_debate_progress("a", judge.clone(), true).await.unwrap();
        let saved = store.finish_debate("a", "debate", judge.clone()).await.unwrap();
        assert_eq!(store.recent("a", 1).await.unwrap().0[0].seq, saved.seq);
        assert!(store.list_debate_progress().await.unwrap().is_empty());

        store.save_debate_progress("a", judge, true).await.unwrap();
        store.delete_session("a").await.unwrap();
        assert!(store.list_debate_progress().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn delete_and_empty_sessions() {
        let store = Store::open(&temp_db("delete")).unwrap();
        store.ensure_session("a", "omp", "C:/x").await.unwrap();
        store.ensure_session("b", "omp", "C:/x").await.unwrap();
        store.append("a", "user", Some("c1"), json!({"text": "검색되는 문장"})).await.unwrap();
        assert_eq!(store.empty_sessions().await.unwrap(), vec!["b".to_owned()]);
        assert_eq!(store.search("검색되는", 10).await.unwrap().len(), 1);
        assert!(store.delete_session("a").await.unwrap());
        assert!(store.get_session("a").await.unwrap().is_none());
        assert_eq!(store.event_count("a").await.unwrap(), 0);
        assert!(store.search("검색되는", 10).await.unwrap().is_empty());
        assert!(!store.delete_session("a").await.unwrap());
    }

    #[tokio::test]
    async fn append_dedupe_page_and_redact() {
        let store = Store::open(&temp_db("basic")).unwrap();
        store.ensure_session("s1", "omp", "C:/x").await.unwrap();
        let a = store.append("s1", "user", Some("c1"), json!({"text": "hi"})).await.unwrap();
        let b = store.append("s1", "user", Some("c1"), json!({"text": "hi again"})).await.unwrap();
        assert_eq!(a.seq, 1);
        assert!(b.duplicate);
        assert_eq!(b.seq, 1);
        let c = store
            .append("s1", "assistant", None, json!({"text": "key sk-ant-api03-abcdefghijklmnopqrstuvwx"}))
            .await
            .unwrap();
        assert_eq!(c.seq, 2);
        for i in 0..10 {
            store.append("s1", "assistant", None, json!({ "text": format!("m{i}") })).await.unwrap();
        }
        let (recent, more) = store.recent("s1", 5).await.unwrap();
        assert!(more);
        assert_eq!(recent.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![8, 9, 10, 11, 12]);
        let (older, _) = store.page("s1", 8, 100).await.unwrap();
        assert_eq!(older.first().unwrap().seq, 1);
        let redacted = &older[1];
        assert!(redacted.body.to_string().contains(labdesk_redaction::MASK));
        assert!(!redacted.body.to_string().contains("abcdefghijklmnopqrstuvwx"));
    }

    #[tokio::test]
    async fn seq_survives_reopen() {
        let path = temp_db("reopen");
        {
            let store = Store::open(&path).unwrap();
            store.ensure_session("s", "omp", ".").await.unwrap();
            store.append("s", "user", None, json!({})).await.unwrap();
            store.append("s", "user", None, json!({})).await.unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        let store = Store::open(&path).unwrap();
        let r = store.append("s", "user", None, json!({})).await.unwrap();
        assert_eq!(r.seq, 3);
    }

    #[tokio::test]
    async fn search_finds_substrings_and_new_events() {
        let path = temp_db("search");
        let store = Store::open(&path).unwrap();
        store.ensure_session("a", "fake", "/tmp").await.unwrap();
        store.ensure_session("b", "fake", "/tmp").await.unwrap();
        store.append("a", "user", Some("u1"), json!({ "text": "답은 한국어로 써 주세요" })).await.unwrap();
        store.append("a", "assistant", None, json!({ "text": "Okay, I will answer in Korean." })).await.unwrap();
        store.append("b", "tool_call", None, json!({ "text": "한국어 tool text is not indexed" })).await.unwrap();
        store.append("b", "advisor_note", None, json!({ "content": "Check the KOREAN output" })).await.unwrap();

        let hits = store.search("한국어", 10).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].session_id.as_str(), hits[0].seq), ("a", 1));
        let hits = store.search("korean", 10).await.unwrap();
        assert_eq!(hits.len(), 2, "case-insensitive, advisor content included");
        assert_eq!(hits[0].kind, "advisor_note", "newest first");
        assert_eq!(store.search("answer korean", 10).await.unwrap().len(), 1, "every term must match");
        assert_eq!(store.search("주세", 10).await.unwrap().len(), 1, "two-character terms work");
        assert!(store.search("  %_ ", 10).await.unwrap().is_empty());
        drop(store);

        // Reopening keeps the index; a database from before search gets it filled.
        let store = Store::open(&path).unwrap();
        assert_eq!(store.search("한국어", 10).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn backup_copies_everything() {
        let path = temp_db("backup");
        let store = Store::open(&path).unwrap();
        store.ensure_session("a", "fake", "/tmp").await.unwrap();
        store.append("a", "user", None, json!({ "text": "검색되는 백업" })).await.unwrap();
        let dest = path.with_extension("copy.db");
        let _ = std::fs::remove_file(&dest);
        store.backup_to(dest.clone()).await.unwrap();
        assert!(store.backup_to(dest.clone()).await.is_err(), "never overwrites");
        let copy = Store::open(&dest).unwrap();
        assert_eq!(copy.event_count("a").await.unwrap(), 1);
        assert_eq!(copy.search("백업", 5).await.unwrap().len(), 1, "search index comes along");
        assert_eq!(store.local_stamp().await.unwrap().len(), 15);
    }

    #[tokio::test]
    async fn archive_and_restore() {
        let path = temp_db("archive");
        let store = Store::open(&path).unwrap();
        store.ensure_session("a", "fake", "/tmp").await.unwrap();
        store.append("a", "user", Some("u1"), json!({ "text": "보관 시험" })).await.unwrap();
        for i in 0..20 {
            store.append("a", "tool_update", None, json!({ "content": "x".repeat(500), "i": i })).await.unwrap();
        }
        store.append("a", "assistant", None, json!({ "text": "끝" })).await.unwrap();
        let last = store.append("a", "tool_call", None, json!({ "title": "last one" })).await.unwrap().seq;
        let before: Vec<(i64, String)> = store.recent("a", 100).await.unwrap().0.iter().map(|e| (e.seq, e.body.to_string())).collect();

        let skipped = store.archive_idle(i64::MAX, vec!["a".into()]).await.unwrap();
        assert!(skipped.is_empty(), "skip list honoured");
        let done = store.archive_idle(i64::MAX, vec![]).await.unwrap();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].1, 21, "20 tool updates and the tool call");
        assert!(done[0].3 < done[0].2 / 5, "compressed: {:?}", done[0]);
        assert_eq!(store.event_count("a").await.unwrap(), 2, "user and assistant stay");
        assert_eq!(store.search("보관", 5).await.unwrap().len(), 1, "search still finds it");
        assert!(store.list_sessions().await.unwrap()[0].archived);
        assert!(store.archive_idle(i64::MAX, vec![]).await.unwrap().is_empty(), "archived once");

        // Writing to it brings everything back first, and seqs continue after the archived ones.
        let next = store.append("a", "user", Some("u2"), json!({ "text": "again" })).await.unwrap().seq;
        assert_eq!(next, last + 1);
        assert!(!store.list_sessions().await.unwrap()[0].archived);
        let after: Vec<(i64, String)> = store.recent("a", 100).await.unwrap().0.iter().map(|e| (e.seq, e.body.to_string())).collect();
        assert_eq!(after[..after.len() - 1], before[..], "every event back, unchanged");

        // Explicit restore (opening a session).
        store.archive_idle(i64::MAX, vec![]).await.unwrap();
        assert!(store.unarchive("a").await.unwrap());
        assert!(!store.unarchive("a").await.unwrap());
        assert_eq!(store.event_count("a").await.unwrap(), 24);
    }

    #[test]
    fn snippet_centers_on_the_term() {
        let text = format!("{}needle{}", "a".repeat(100), "b\nc".repeat(100));
        let s = snippet(&text, "NEEDLE", 5, 6);
        assert_eq!(s, "…aaaaaneedleb cb c…");
        assert_eq!(snippet("short", "zz", 5, 5), "short");
    }

    #[tokio::test]
    async fn list_orders_by_last_event() {
        let store = Store::open(&temp_db("list")).unwrap();
        store.ensure_session("old", "omp", ".").await.unwrap();
        store.ensure_session("empty", "omp", ".").await.unwrap();
        let mut ev = BatchEvent::new("user", json!({}));
        ev.ts = Some(1);
        store.append_batch("old", vec![ev]).await.unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        store.ensure_session("new", "omp", ".").await.unwrap();
        store.append("new", "user", None, json!({})).await.unwrap();
        let ids: Vec<_> = store.list_sessions().await.unwrap().into_iter().map(|s| s.row.id).collect();
        assert_eq!(ids.first().map(String::as_str), Some("new"));
        assert_eq!(ids.last().map(String::as_str), Some("old"));
        store.set_model("new", Some("m/x")).await.unwrap();
        assert_eq!(store.get_session("new").await.unwrap().unwrap().model.as_deref(), Some("m/x"));
        store.set_options("new", r#"{"autoReview":true}"#).await.unwrap();
        store.append("new", "turn_end", None, json!({ "usage": { "cost": { "amount": 0.5 }, "used": 10, "size": 100 } })).await.unwrap();
        let u = store.turn_usages().await.unwrap();
        assert_eq!(u.len(), 1);
        assert_eq!((u[0].cost, u[0].used, u[0].size), (Some(0.5), Some(10), Some(100)));
        assert_eq!(store.get_session("new").await.unwrap().unwrap().options.as_deref(), Some(r#"{"autoReview":true}"#));
    }
}
