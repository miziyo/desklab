//! Dreaming: what labdesk read from past conversations, the memory candidates it found there,
//! and every change it made to the memories (so each one can be undone).

use super::*;

/// One finding from a conversation part, waiting for the judge (memories) or the wiki inbox.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DreamCandidate {
    pub id: i64,
    /// "memory" or "wiki".
    pub kind: String,
    /// Memories: "user" or "project". Empty for wiki events.
    pub scope: String,
    /// The project folder key (normalized path) of the session it came from.
    pub project: String,
    pub body: Value,
    pub session_id: Option<String>,
    pub created_at: i64,
}

/// A candidate to save with the reading position.
#[derive(Clone, Debug)]
pub struct NewCandidate {
    pub kind: String,
    pub scope: String,
    pub project: String,
    pub body: Value,
    pub session_id: Option<String>,
}

/// One change to the memories, as the judge decided it.
#[derive(Clone, Debug)]
pub enum MemoryOp {
    Add { scope: String, project: String, content: String, source_session: Option<String> },
    Update { id: i64, content: String },
    /// The first id keeps the merged text; the others are removed.
    Merge { ids: Vec<i64>, content: String },
    Delete { id: i64 },
    /// No change: a memory the user wrote seems out of date. Shown for the user to check.
    Flag { id: i64 },
    /// Item 64: move to the archive (kept, not given to new sessions).
    Archive { id: i64 },
    /// Item 64: back from the archive, to the front (newest).
    Unarchive { id: i64 },
}

/// A change with its reason and evidence (JSON: sessions, message numbers, quotes).
#[derive(Clone, Debug)]
pub struct JudgedOp {
    pub op: MemoryOp,
    pub reason: String,
    pub evidence: Value,
}

/// One row of the change record.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryChange {
    pub id: i64,
    /// Rows of one decision share it (a merge touches several memories).
    pub grp: i64,
    pub run_id: Option<i64>,
    pub memory_id: Option<i64>,
    pub scope: String,
    pub project: String,
    pub action: String,
    pub before: Option<String>,
    pub after: Option<String>,
    pub origin_before: Option<String>,
    pub reason: String,
    pub evidence: Value,
    pub created_at: i64,
    pub undone_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DreamRun {
    pub id: i64,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub trigger: String,
    pub summary: Value,
}

pub(crate) fn migrate_v9(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "BEGIN;
         CREATE TABLE memory_history (
             id INTEGER PRIMARY KEY,
             grp INTEGER NOT NULL DEFAULT 0,
             run_id INTEGER,
             memory_id INTEGER,
             scope TEXT NOT NULL,
             project TEXT NOT NULL DEFAULT '',
             action TEXT NOT NULL,
             before TEXT,
             after TEXT,
             origin_before TEXT,
             reason TEXT NOT NULL DEFAULT '',
             evidence TEXT NOT NULL DEFAULT '{}',
             created_at INTEGER NOT NULL,
             undone_at INTEGER
         );
         CREATE INDEX memory_history_grp ON memory_history(grp);
         CREATE TABLE dream_progress (
             key TEXT PRIMARY KEY,
             last_seq INTEGER NOT NULL,
             value TEXT,
             updated_at INTEGER NOT NULL
         );
         CREATE TABLE dream_candidates (
             id INTEGER PRIMARY KEY,
             kind TEXT NOT NULL,
             scope TEXT NOT NULL DEFAULT '',
             project TEXT NOT NULL DEFAULT '',
             body TEXT NOT NULL,
             session_id TEXT,
             created_at INTEGER NOT NULL,
             done INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE dream_runs (
             id INTEGER PRIMARY KEY,
             started_at INTEGER NOT NULL,
             ended_at INTEGER,
             trigger TEXT NOT NULL,
             summary TEXT NOT NULL DEFAULT '{}'
         );
         PRAGMA user_version = 9;
         COMMIT;",
    )?;
    Ok(())
}

fn history_row(r: &rusqlite::Row) -> rusqlite::Result<MemoryChange> {
    let evidence: String = r.get(11)?;
    Ok(MemoryChange {
        id: r.get(0)?,
        grp: r.get(1)?,
        run_id: r.get(2)?,
        memory_id: r.get(3)?,
        scope: r.get(4)?,
        project: r.get(5)?,
        action: r.get(6)?,
        before: r.get(7)?,
        after: r.get(8)?,
        origin_before: r.get(9)?,
        reason: r.get(10)?,
        evidence: serde_json::from_str(&evidence).unwrap_or(Value::Null),
        created_at: r.get(12)?,
        undone_at: r.get(13)?,
    })
}

const HISTORY_COLS: &str = "id, grp, run_id, memory_id, scope, project, action, before, after, origin_before, reason, evidence, created_at, undone_at";

struct Row {
    scope: String,
    project: String,
    content: String,
    origin: String,
    archived: bool,
}

fn memory_row(conn: &Connection, id: i64) -> rusqlite::Result<Option<Row>> {
    conn.query_row("SELECT scope, project, content, origin, archived_at FROM memories WHERE id = ?1", [id], |r| {
        Ok(Row { scope: r.get(0)?, project: r.get(1)?, content: r.get(2)?, origin: r.get(3)?, archived: r.get::<_, Option<i64>>(4)?.is_some() })
    })
    .optional()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record(
    conn: &Connection,
    grp: i64,
    run_id: Option<i64>,
    memory_id: Option<i64>,
    scope: &str,
    project: &str,
    action: &str,
    before: Option<&str>,
    after: Option<&str>,
    origin_before: Option<&str>,
    reason: &str,
    evidence: &Value,
    ts: i64,
) -> rusqlite::Result<i64> {
    conn.execute(
        "INSERT INTO memory_history (grp, run_id, memory_id, scope, project, action, before, after, origin_before, reason, evidence, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![grp, run_id, memory_id, scope, project, action, before, after, origin_before, reason, evidence.to_string(), ts],
    )?;
    let id = conn.last_insert_rowid();
    if grp == 0 {
        conn.execute("UPDATE memory_history SET grp = ?1 WHERE id = ?1", [id])?;
    }
    Ok(id)
}

impl Store {
    /// Now in local time with its offset, as the wiki inbox writes it: `2026-11-18T21:40+09:00`.
    pub async fn local_iso_now(&self) -> Result<String> {
        self.read(|conn| {
            let (stamp, offset): (String, i64) = conn.query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M', 'now', 'localtime'),
                        CAST(ROUND((julianday('now', 'localtime') - julianday('now')) * 1440) AS INTEGER)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let sign = if offset < 0 { '-' } else { '+' };
            let m = offset.abs();
            Ok(format!("{stamp}{sign}{:02}:{:02}", m / 60, m % 60))
        })
        .await
    }

    /// The start of a local day (`2026-11-17`) in ms since 1970.
    pub async fn local_day_start_ms(&self, day: &str) -> Result<i64> {
        if !valid_day(day) {
            return Err(anyhow!("날짜 형식이 아닙니다: {day}"));
        }
        let day = format!("{day} 00:00:00");
        self.read(move |conn| {
            Ok(conn.query_row("SELECT CAST(ROUND((julianday(?1, 'utc') - 2440587.5) * 86400000) AS INTEGER)", [day], |r| r.get(0))?)
        })
        .await
    }

    /// The reading position stored under `key` (a session id, or `wiki:<path>`), with its value.
    pub async fn dream_progress(&self, key: &str) -> Result<Option<(i64, Option<String>)>> {
        let key = key.to_owned();
        self.read(move |conn| {
            Ok(conn
                .query_row("SELECT last_seq, value FROM dream_progress WHERE key = ?1", [key], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?)
        })
        .await
    }

    /// Every reading position, by key.
    pub async fn dream_progress_all(&self) -> Result<std::collections::HashMap<String, i64>> {
        self.read(|conn| {
            let mut stmt = conn.prepare("SELECT key, last_seq FROM dream_progress")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .await
    }

    /// Sessions with events newer than `since` (ms), with their last seq.
    pub async fn sessions_with_events_since(&self, since: i64) -> Result<Vec<(String, i64)>> {
        self.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT session_id, MAX(seq) FROM events WHERE ts >= ?1 AND kind IN ('user', 'assistant') GROUP BY session_id ORDER BY MIN(ts)",
            )?;
            let rows = stmt.query_map([since], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .await
    }

    /// Up to `limit` events with `seq > after` and `ts >= since`, of these kinds, oldest first.
    pub async fn events_after(&self, session_id: &str, after: i64, since: i64, kinds: &[&str], limit: usize) -> Result<Vec<StoredEvent>> {
        let session_id = session_id.to_owned();
        let kinds: Vec<String> = kinds.iter().map(|k| format!("'{}'", k.replace('\'', "''"))).collect();
        self.read(move |conn| {
            let sql = format!(
                "SELECT seq, ts, kind, client_id, body FROM events
                 WHERE session_id = ?1 AND seq > ?2 AND ts >= ?3 AND kind IN ({}) ORDER BY seq LIMIT ?4",
                kinds.join(",")
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt
                .query_map(params![session_id, after, since, limit as i64], |r| {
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
            Ok(rows)
        })
        .await
    }

    /// Save what one conversation part gave and move the reading position past it, in one
    /// transaction: a part is never read twice and never lost.
    pub async fn save_dream_part(&self, key: &str, last_seq: i64, value: Option<&str>, found: Vec<NewCandidate>) -> Result<()> {
        let (key, value) = (key.to_owned(), value.map(str::to_owned));
        self.write_sql(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let ts = now_ms();
            for c in &found {
                tx.execute(
                    "INSERT INTO dream_candidates (kind, scope, project, body, session_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![c.kind, c.scope, c.project, c.body.to_string(), c.session_id, ts],
                )?;
            }
            tx.execute(
                "INSERT INTO dream_progress (key, last_seq, value, updated_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(key) DO UPDATE SET last_seq = excluded.last_seq, value = excluded.value, updated_at = excluded.updated_at",
                params![key, last_seq, value, ts],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Candidates not yet judged or written, oldest first.
    pub async fn pending_candidates(&self, kind: &str) -> Result<Vec<DreamCandidate>> {
        let kind = kind.to_owned();
        self.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, kind, scope, project, body, session_id, created_at FROM dream_candidates WHERE done = 0 AND kind = ?1 ORDER BY id",
            )?;
            let rows = stmt
                .query_map([kind], |r| {
                    let body: String = r.get(4)?;
                    Ok(DreamCandidate {
                        id: r.get(0)?,
                        kind: r.get(1)?,
                        scope: r.get(2)?,
                        project: r.get(3)?,
                        body: serde_json::from_str(&body).unwrap_or(Value::Null),
                        session_id: r.get(5)?,
                        created_at: r.get(6)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .await
    }

    pub async fn finish_candidates(&self, ids: Vec<i64>) -> Result<()> {
        self.write_sql(move |conn| {
            let tx = conn.unchecked_transaction()?;
            for id in ids {
                tx.execute("UPDATE dream_candidates SET done = 1 WHERE id = ?1", [id])?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn start_dream_run(&self, trigger: &str) -> Result<i64> {
        let trigger = trigger.to_owned();
        self.write_sql(move |conn| {
            conn.execute("INSERT INTO dream_runs (started_at, trigger) VALUES (?1, ?2)", params![now_ms(), trigger])?;
            Ok(conn.last_insert_rowid())
        })
        .await
    }

    pub async fn end_dream_run(&self, id: i64, summary: Value) -> Result<()> {
        self.write_sql(move |conn| {
            conn.execute("UPDATE dream_runs SET ended_at = ?2, summary = ?3 WHERE id = ?1", params![id, now_ms(), summary.to_string()])?;
            Ok(())
        })
        .await
    }

    pub async fn dream_runs(&self, limit: usize) -> Result<Vec<DreamRun>> {
        self.read(move |conn| {
            let mut stmt = conn.prepare("SELECT id, started_at, ended_at, trigger, summary FROM dream_runs ORDER BY id DESC LIMIT ?1")?;
            let rows = stmt
                .query_map([limit as i64], |r| {
                    let summary: String = r.get(4)?;
                    Ok(DreamRun {
                        id: r.get(0)?,
                        started_at: r.get(1)?,
                        ended_at: r.get(2)?,
                        trigger: r.get(3)?,
                        summary: serde_json::from_str(&summary).unwrap_or(Value::Null),
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .await
    }

    /// Apply the judge's changes in one transaction, each with a record. A change whose memory is
    /// gone, or whose text is already saved, is skipped. Returns the record groups written.
    pub async fn apply_memory_ops(&self, run_id: Option<i64>, ops: Vec<JudgedOp>, origin: &str) -> Result<Vec<i64>> {
        let origin = origin.to_owned();
        self.write_sql(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let ts = now_ms();
            let mut groups = Vec::new();
            for j in ops {
                let (reason, ev) = (j.reason.as_str(), &j.evidence);
                match j.op {
                    MemoryOp::Add { scope, project, content, source_session } => {
                        let key = memory_key(&content);
                        let exists: Option<i64> = tx
                            .query_row("SELECT id FROM memories WHERE scope = ?1 AND project = ?2 AND content_key = ?3", params![scope, project, key], |r| r.get(0))
                            .optional()?;
                        if exists.is_some() {
                            continue;
                        }
                        tx.execute(
                            "INSERT INTO memories (scope, project, content, content_key, origin, source_session, created_at, updated_at)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                            params![scope, project, content.trim(), key, origin, source_session, ts],
                        )?;
                        let id = tx.last_insert_rowid();
                        groups.push(record(&tx, 0, run_id, Some(id), &scope, &project, "add", None, Some(content.trim()), None, reason, ev, ts)?);
                    }
                    MemoryOp::Update { id, content } => {
                        let Some(row) = memory_row(&tx, id)? else { continue };
                        let n = tx.execute(
                            "UPDATE OR IGNORE memories SET content = ?2, content_key = ?3, origin = ?4, updated_at = ?5 WHERE id = ?1",
                            params![id, content.trim(), memory_key(&content), origin, ts],
                        )?;
                        if n == 0 {
                            continue;
                        }
                        groups.push(record(&tx, 0, run_id, Some(id), &row.scope, &row.project, "update", Some(&row.content), Some(content.trim()), Some(&row.origin), reason, ev, ts)?);
                    }
                    MemoryOp::Merge { ids, content } => {
                        let rows: Vec<(i64, Row)> = ids.iter().filter_map(|id| memory_row(&tx, *id).ok().flatten().map(|r| (*id, r))).collect();
                        if rows.len() < 2 {
                            continue;
                        }
                        let (keep, keep_row) = (&rows[0].0, &rows[0].1);
                        // The others go first, so the merged text cannot collide with one of them.
                        let mut grp = 0;
                        for (id, row) in &rows[1..] {
                            tx.execute("DELETE FROM memories WHERE id = ?1", [id])?;
                            let r = record(&tx, grp, run_id, Some(*id), &row.scope, &row.project, "merge", Some(&row.content), None, Some(&row.origin), reason, ev, ts)?;
                            if grp == 0 {
                                grp = r;
                            }
                        }
                        let n = tx.execute(
                            "UPDATE OR IGNORE memories SET content = ?2, content_key = ?3, origin = ?4, updated_at = ?5 WHERE id = ?1",
                            params![keep, content.trim(), memory_key(&content), origin, ts],
                        )?;
                        if n == 0 {
                            // The merged text already exists as another memory: keep that one.
                            tx.execute("DELETE FROM memories WHERE id = ?1", [keep])?;
                            record(&tx, grp, run_id, Some(*keep), &keep_row.scope, &keep_row.project, "merge", Some(&keep_row.content), None, Some(&keep_row.origin), reason, ev, ts)?;
                        } else {
                            record(&tx, grp, run_id, Some(*keep), &keep_row.scope, &keep_row.project, "merge", Some(&keep_row.content), Some(content.trim()), Some(&keep_row.origin), reason, ev, ts)?;
                        }
                        groups.push(grp);
                    }
                    MemoryOp::Delete { id } => {
                        let Some(row) = memory_row(&tx, id)? else { continue };
                        tx.execute("DELETE FROM memories WHERE id = ?1", [id])?;
                        groups.push(record(&tx, 0, run_id, Some(id), &row.scope, &row.project, "delete", Some(&row.content), None, Some(&row.origin), reason, ev, ts)?);
                    }
                    MemoryOp::Flag { id } => {
                        let Some(row) = memory_row(&tx, id)? else { continue };
                        groups.push(record(&tx, 0, run_id, Some(id), &row.scope, &row.project, "flag", Some(&row.content), None, Some(&row.origin), reason, ev, ts)?);
                    }
                    MemoryOp::Archive { id } => {
                        let Some(row) = memory_row(&tx, id)? else { continue };
                        if row.archived {
                            continue;
                        }
                        // updated_at stays: the archive is ordered by when a memory last changed.
                        tx.execute("UPDATE memories SET archived_at = ?2 WHERE id = ?1", params![id, ts])?;
                        groups.push(record(&tx, 0, run_id, Some(id), &row.scope, &row.project, "archive", Some(&row.content), Some(&row.content), Some(&row.origin), reason, ev, ts)?);
                    }
                    MemoryOp::Unarchive { id } => {
                        let Some(row) = memory_row(&tx, id)? else { continue };
                        if !row.archived {
                            continue;
                        }
                        tx.execute("UPDATE memories SET archived_at = NULL, updated_at = ?2 WHERE id = ?1", params![id, ts])?;
                        groups.push(record(&tx, 0, run_id, Some(id), &row.scope, &row.project, "unarchive", Some(&row.content), Some(&row.content), Some(&row.origin), reason, ev, ts)?);
                    }
                }
            }
            tx.commit()?;
            Ok(groups)
        })
        .await
    }

    /// The newest records, newest first.
    pub async fn memory_history(&self, limit: usize) -> Result<Vec<MemoryChange>> {
        self.read(move |conn| {
            let mut stmt = conn.prepare(&format!("SELECT {HISTORY_COLS} FROM memory_history ORDER BY id DESC LIMIT ?1"))?;
            let rows = stmt.query_map([limit as i64], history_row)?.collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .await
    }

    /// Undo one decision (all records of a group): adds come out, changed and removed memories
    /// come back with their old text and origin. Err when a memory changed again since.
    pub async fn undo_memory_change(&self, grp: i64) -> Result<bool> {
        self.write_sql(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let mut stmt = tx.prepare(&format!("SELECT {HISTORY_COLS} FROM memory_history WHERE grp = ?1 AND undone_at IS NULL ORDER BY id DESC"))?;
            let rows: Vec<MemoryChange> = stmt.query_map([grp], history_row)?.collect::<rusqlite::Result<_>>()?;
            drop(stmt);
            if rows.is_empty() {
                return Ok(false);
            }
            let ts = now_ms();
            for c in &rows {
                let Some(mid) = c.memory_id else { continue };
                let now = memory_row(&tx, mid)?;
                match c.action.as_str() {
                    "add" => {
                        if now.as_ref().is_some_and(|r| Some(&r.content) != c.after.as_ref()) {
                            return Err(anyhow!("그 뒤에 이 기억이 다시 바뀌어 되돌리지 않았습니다"));
                        }
                        tx.execute("DELETE FROM memories WHERE id = ?1", [mid])?;
                    }
                    "archive" | "unarchive" => {
                        if now.is_none() {
                            return Err(anyhow!("이 기억은 그 뒤에 지워져 되돌리지 않았습니다"));
                        }
                        let at = if c.action == "archive" { None } else { Some(ts) };
                        tx.execute("UPDATE memories SET archived_at = ?2 WHERE id = ?1", params![mid, at])?;
                    }
                    "update" | "merge" | "delete" => {
                        if let Some(after) = &c.after {
                            if now.as_ref().map(|r| &r.content) != Some(after) {
                                return Err(anyhow!("그 뒤에 이 기억이 다시 바뀌어 되돌리지 않았습니다"));
                            }
                        }
                        let before = c.before.clone().unwrap_or_default();
                        let origin = c.origin_before.clone().unwrap_or_else(|| "agent".into());
                        if now.is_some() {
                            tx.execute(
                                "UPDATE memories SET content = ?2, content_key = ?3, origin = ?4, updated_at = ?5 WHERE id = ?1",
                                params![mid, before, memory_key(&before), origin, ts],
                            )?;
                        } else {
                            let key = memory_key(&before);
                            let clash: Option<i64> = tx
                                .query_row("SELECT id FROM memories WHERE scope = ?1 AND project = ?2 AND content_key = ?3", params![c.scope, c.project, key], |r| r.get(0))
                                .optional()?;
                            if clash.is_none() {
                                tx.execute(
                                    "INSERT INTO memories (id, scope, project, content, content_key, origin, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                                    params![mid, c.scope, c.project, before, key, origin, ts],
                                )?;
                            }
                        }
                    }
                    _ => {}
                }
            }
            tx.execute("UPDATE memory_history SET undone_at = ?2 WHERE grp = ?1", params![grp, ts])?;
            tx.commit()?;
            Ok(true)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("labdesk-dream-{name}-{}", now_ms()));
        Store::open(&dir.join("t.db")).unwrap()
    }

    fn op(op: MemoryOp) -> JudgedOp {
        JudgedOp { op, reason: "r".into(), evidence: serde_json::json!({ "seq": 1 }) }
    }

    #[tokio::test]
    async fn local_times() {
        let store = db("time");
        let now = store.local_iso_now().await.unwrap();
        assert_eq!(now.len(), 22, "{now}");
        assert!(now[16..].starts_with('+') || now[16..].starts_with('-'));
        let a = store.local_day_start_ms("2026-11-17").await.unwrap();
        let b = store.local_day_start_ms("2026-11-18").await.unwrap();
        assert_eq!(b - a, 86_400_000);
        assert!(store.local_day_start_ms("17-11-2026").await.is_err());
    }

    #[tokio::test]
    async fn progress_and_candidates_move_together() {
        let store = db("progress");
        assert!(store.dream_progress("s1").await.unwrap().is_none());
        let c = NewCandidate { kind: "memory".into(), scope: "user".into(), project: String::new(), body: serde_json::json!({ "text": "a" }), session_id: Some("s1".into()) };
        store.save_dream_part("s1", 7, None, vec![c.clone(), c]).await.unwrap();
        assert_eq!(store.dream_progress("s1").await.unwrap(), Some((7, None)));
        store.save_dream_part("s1", 9, Some("v"), vec![]).await.unwrap();
        assert_eq!(store.dream_progress("s1").await.unwrap(), Some((9, Some("v".into()))));
        let p = store.pending_candidates("memory").await.unwrap();
        assert_eq!(p.len(), 2);
        assert!(store.pending_candidates("wiki").await.unwrap().is_empty());
        store.finish_candidates(vec![p[0].id]).await.unwrap();
        assert_eq!(store.pending_candidates("memory").await.unwrap().len(), 1);
        assert_eq!(store.dream_progress_all().await.unwrap().get("s1"), Some(&9));
    }

    #[tokio::test]
    async fn events_after_reads_past_the_position() {
        let store = db("after");
        store.ensure_session("s1", "fake", "C:/p").await.unwrap();
        for i in 0..5 {
            store.append("s1", "user", Some(&format!("c{i}")), serde_json::json!({ "text": format!("m{i}") })).await.unwrap();
            store.append("s1", "tool_call", None, serde_json::json!({})).await.unwrap();
        }
        let ev = store.events_after("s1", 3, 0, &["user"], 10).await.unwrap();
        assert_eq!(ev.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![5, 7, 9]);
        assert_eq!(store.events_after("s1", 0, 0, &["user"], 2).await.unwrap().len(), 2);
        assert!(store.events_after("s1", 0, i64::MAX, &["user"], 10).await.unwrap().is_empty());
        assert_eq!(store.sessions_with_events_since(0).await.unwrap(), vec![("s1".to_owned(), 9)]);
    }

    #[tokio::test]
    async fn changes_are_recorded_and_undone() {
        let store = db("ops");
        let (a, _) = store.add_memory("user", "", "likes tea", "agent", None).await.unwrap();
        let (b, _) = store.add_memory("user", "", "likes green tea", "agent", None).await.unwrap();
        let (c, _) = store.add_memory("user", "", "uses R", "user", None).await.unwrap();
        let run = store.start_dream_run("test").await.unwrap();
        let groups = store
            .apply_memory_ops(
                Some(run),
                vec![
                    op(MemoryOp::Add { scope: "user".into(), project: String::new(), content: "answers in Korean".into(), source_session: Some("s1".into()) }),
                    // Same text as an existing memory: skipped.
                    op(MemoryOp::Add { scope: "user".into(), project: String::new(), content: "USES r".into(), source_session: None }),
                    op(MemoryOp::Merge { ids: vec![b, a], content: "likes green tea best".into() }),
                    op(MemoryOp::Flag { id: c }),
                ],
                "dream",
            )
            .await
            .unwrap();
        assert_eq!(groups.len(), 3);
        let now: Vec<String> = store.list_memories("user", None).await.unwrap().into_iter().map(|m| m.content).collect();
        assert!(now.contains(&"answers in Korean".to_owned()) && now.contains(&"likes green tea best".to_owned()) && now.contains(&"uses R".to_owned()));
        assert_eq!(now.len(), 3);
        let hist = store.memory_history(10).await.unwrap();
        assert_eq!(hist.iter().filter(|h| h.action == "merge").count(), 2);
        // Undo the merge: both old memories come back with their old text.
        let merge_grp = hist.iter().find(|h| h.action == "merge").unwrap().grp;
        assert!(store.undo_memory_change(merge_grp).await.unwrap());
        assert!(!store.undo_memory_change(merge_grp).await.unwrap());
        let now: Vec<String> = store.list_memories("user", None).await.unwrap().into_iter().map(|m| m.content).collect();
        assert!(now.contains(&"likes tea".to_owned()) && now.contains(&"likes green tea".to_owned()));
        assert!(!now.contains(&"likes green tea best".to_owned()));
        // Undo an add; then a change after the record blocks its undo.
        let add_grp = hist.iter().find(|h| h.action == "add").unwrap().grp;
        let g = store.apply_memory_ops(None, vec![op(MemoryOp::Update { id: c, content: "uses R and Python".into() })], "dream").await.unwrap();
        assert_eq!(store.list_memories("user", None).await.unwrap().iter().find(|m| m.id == c).unwrap().origin, "dream");
        assert!(store.undo_memory_change(add_grp).await.unwrap());
        assert!(store.update_memory(c, "uses Julia").await.unwrap());
        assert!(store.undo_memory_change(g[0]).await.is_err());
        // Delete and undo brings the memory back with its id and origin.
        let g = store.apply_memory_ops(None, vec![op(MemoryOp::Delete { id: a })], "dream").await.unwrap();
        assert!(store.list_memories("user", None).await.unwrap().iter().all(|m| m.id != a));
        assert!(store.undo_memory_change(g[0]).await.unwrap());
        let back = store.list_memories("user", None).await.unwrap().into_iter().find(|m| m.id == a).unwrap();
        assert_eq!((back.content.as_str(), back.origin.as_str()), ("likes tea", "agent"));
        store.end_dream_run(run, serde_json::json!({ "added": 1 })).await.unwrap();
        assert_eq!(store.dream_runs(5).await.unwrap()[0].summary["added"], 1);
    }

    #[tokio::test]
    async fn archive_and_back_are_recorded_and_undone() {
        let store = db("archive");
        let (a, _) = store.add_memory("project", "c:/p", "data in data/raw", "agent", None).await.unwrap();
        let before = store.list_memories("project", Some("c:/p")).await.unwrap()[0].updated_at;
        let g = store.apply_memory_ops(None, vec![op(MemoryOp::Archive { id: a })], "dream").await.unwrap();
        let m = store.list_memories("project", Some("c:/p")).await.unwrap().remove(0);
        assert!(m.archived_at.is_some());
        assert_eq!(m.updated_at, before, "archiving keeps the change time");
        // Archiving twice records nothing.
        assert!(store.apply_memory_ops(None, vec![op(MemoryOp::Archive { id: a })], "dream").await.unwrap().is_empty());
        assert_eq!(store.memory_history(5).await.unwrap()[0].action, "archive");
        assert!(store.undo_memory_change(g[0]).await.unwrap());
        assert!(store.list_memories("project", Some("c:/p")).await.unwrap()[0].archived_at.is_none());
        // Back from the archive comes to the front.
        store.apply_memory_ops(None, vec![op(MemoryOp::Archive { id: a })], "dream").await.unwrap();
        let g = store.apply_memory_ops(None, vec![op(MemoryOp::Unarchive { id: a })], "dream").await.unwrap();
        assert!(store.list_memories("project", Some("c:/p")).await.unwrap()[0].archived_at.is_none());
        assert!(store.undo_memory_change(g[0]).await.unwrap());
        assert!(store.list_memories("project", Some("c:/p")).await.unwrap()[0].archived_at.is_some());
        // Saving the same text again brings it back.
        let (b, again) = store.add_memory("project", "c:/p", "data in data/raw", "agent", None).await.unwrap();
        assert!(again && b == a);
        assert!(store.list_memories("project", Some("c:/p")).await.unwrap()[0].archived_at.is_none());
        // ...and that move is recorded too, so it can be undone.
        let h = store.memory_history(1).await.unwrap().remove(0);
        assert_eq!((h.action.as_str(), h.memory_id), ("unarchive", Some(a)));
        assert!(store.undo_memory_change(h.grp).await.unwrap());
        assert!(store.list_memories("project", Some("c:/p")).await.unwrap()[0].archived_at.is_some());
        assert_eq!(store.memory_scope(a).await.unwrap(), Some(("project".into(), "c:/p".into())));
    }
}

/// Migrate a copy of a real database (path in LABDESK_MIGRATE_COPY) and check it. Run with
/// `cargo test -p labdesk-store migrate_a_copy -- --ignored`.
#[cfg(test)]
#[tokio::test]
#[ignore]
async fn migrate_a_copy() {
    let path = std::path::PathBuf::from(std::env::var("LABDESK_MIGRATE_COPY").expect("LABDESK_MIGRATE_COPY"));
    let before = crate::backup_counts(&path).unwrap();
    let store = Store::open(&path).unwrap();
    store.dream_progress_all().await.unwrap();
    store.memory_history(5).await.unwrap();
    store.list_sessions().await.unwrap();
    drop(store);
    let after = crate::backup_counts(&path).unwrap();
    println!("before {before:?}
after  {after:?}");
    assert_eq!(after.schema, 11);
    assert_eq!(after.integrity, "ok");
    assert_eq!((after.sessions, after.events, after.memories), (before.sessions, before.events, before.memories));
}
