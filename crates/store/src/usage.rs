//! What helper work cost: reviews, dreaming, the journal, summaries, side chats and the like.
//! The main sessions' cost is in their turn_end events; this table holds the rest.

use super::*;

/// One helper answer and its cost (USD, from the agent's usage_update).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HelperUsage {
    pub ts: i64,
    /// review, dream, journal, film, report, improve, handoff, side.
    pub kind: String,
    /// The labdesk session the work was for, when there is one.
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub cost: f64,
}

pub(crate) fn migrate_v10(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "BEGIN;
         CREATE TABLE helper_usage (
             id INTEGER PRIMARY KEY,
             ts INTEGER NOT NULL,
             kind TEXT NOT NULL,
             session_id TEXT,
             model TEXT,
             cost REAL NOT NULL
         );
         CREATE INDEX helper_usage_ts ON helper_usage(ts);
         PRAGMA user_version = 10;
         COMMIT;",
    )?;
    Ok(())
}

impl Store {
    pub async fn add_helper_usage(&self, kind: &str, session_id: Option<&str>, model: Option<&str>, cost: f64) -> Result<()> {
        let (kind, session_id, model) = (kind.to_owned(), session_id.map(str::to_owned), model.map(str::to_owned));
        self.write_sql(move |conn| {
            conn.execute(
                "INSERT INTO helper_usage (ts, kind, session_id, model, cost) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![now_ms(), kind, session_id, model, cost],
            )?;
            Ok(())
        })
        .await
    }

    /// Helper costs from `since_ms` on, oldest first.
    pub async fn helper_usage_since(&self, since_ms: i64) -> Result<Vec<HelperUsage>> {
        self.read(move |conn| {
            let mut stmt = conn.prepare("SELECT ts, kind, session_id, model, cost FROM helper_usage WHERE ts >= ?1 ORDER BY ts")?;
            let rows = stmt
                .query_map([since_ms], |r| {
                    Ok(HelperUsage { ts: r.get(0)?, kind: r.get(1)?, session_id: r.get(2)?, model: r.get(3)?, cost: r.get(4)? })
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn helper_usage_is_kept() {
        let dir = std::env::temp_dir().join(format!("labdesk-usage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        store.add_helper_usage("review", Some("s-1"), Some("anthropic/claude-haiku-5-5"), 0.012).await.unwrap();
        store.add_helper_usage("dream", None, None, 0.5).await.unwrap();
        let rows = store.helper_usage_since(0).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, "review");
        assert_eq!(rows[0].session_id.as_deref(), Some("s-1"));
        assert!(store.helper_usage_since(now_ms() + 60_000).await.unwrap().is_empty());
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
