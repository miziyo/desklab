//! Backup file helpers: compress, uncompress, and count what a backup database holds.

use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};

/// What a backup database holds, to compare a restored copy with the original.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupCounts {
    pub sessions: i64,
    pub events: i64,
    pub memories: i64,
    pub schema: i64,
    /// SQLite's `PRAGMA integrity_check` answer ("ok" when sound).
    pub integrity: String,
}

/// Open a database file read-only (never migrated or changed) and count its rows.
pub fn backup_counts(path: &Path) -> Result<BackupCounts> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("open {}", path.display()))?;
    let integrity: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    let count = |table: &str| -> Result<i64> {
        let exists: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1", [table], |r| r.get(0))?;
        if exists == 0 {
            return Ok(0);
        }
        Ok(conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?)
    };
    Ok(BackupCounts {
        sessions: count("sessions")?,
        events: count("events")?,
        memories: count("memories")?,
        schema: conn.query_row("PRAGMA user_version", [], |r| r.get(0))?,
        integrity,
    })
}

/// Copy `src` to `dest` compressed with gzip. Returns the compressed size.
pub fn gzip_file(src: &Path, dest: &Path) -> Result<u64> {
    let mut input = std::fs::File::open(src).with_context(|| format!("open {}", src.display()))?;
    let out = std::fs::File::create(dest).with_context(|| format!("create {}", dest.display()))?;
    let mut gz = flate2::write::GzEncoder::new(std::io::BufWriter::new(out), flate2::Compression::default());
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        gz.write_all(&buf[..n])?;
    }
    let mut w = gz.finish()?;
    w.flush()?;
    let file = w.into_inner().map_err(|e| anyhow::anyhow!("flush {}: {}", dest.display(), e.error()))?;
    file.sync_all()?;
    Ok(std::fs::metadata(dest)?.len())
}

/// Uncompress a gzip file to `dest`.
pub fn gunzip_file(src: &Path, dest: &Path) -> Result<u64> {
    let input = std::fs::File::open(src).with_context(|| format!("open {}", src.display()))?;
    let mut gz = flate2::read::GzDecoder::new(std::io::BufReader::new(input));
    let mut out = std::io::BufWriter::new(std::fs::File::create(dest).with_context(|| format!("create {}", dest.display()))?);
    let n = std::io::copy(&mut gz, &mut out).with_context(|| format!("uncompress {}", src.display()))?;
    out.flush()?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn compress_restore_and_count() {
        let dir = std::env::temp_dir().join(format!("labdesk-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::Store::open(&dir.join("live.db")).unwrap();
        store.ensure_session("s1", "fake", "C:/p").await.unwrap();
        store.append("s1", "user", Some("c1"), serde_json::json!({ "text": "hi" })).await.unwrap();
        store.add_memory("user", "", "likes tea", "user", None).await.unwrap();
        store.backup_to(dir.join("b.db")).await.unwrap();
        let c = backup_counts(&dir.join("b.db")).unwrap();
        assert_eq!((c.sessions, c.events, c.memories, c.integrity.as_str()), (1, 1, 1, "ok"));
        assert!(c.schema >= 9);
        let gz = gzip_file(&dir.join("b.db"), &dir.join("b.db.gz")).unwrap();
        assert!(gz > 0);
        gunzip_file(&dir.join("b.db.gz"), &dir.join("r.db")).unwrap();
        assert_eq!(backup_counts(&dir.join("r.db")).unwrap(), c);
        // A damaged file does not open or fails its check.
        let mut bytes = std::fs::read(dir.join("b.db.gz")).unwrap();
        let mid = bytes.len() / 2;
        bytes.truncate(mid);
        std::fs::write(dir.join("bad.gz"), bytes).unwrap();
        assert!(gunzip_file(&dir.join("bad.gz"), &dir.join("bad.db")).is_err());
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}
