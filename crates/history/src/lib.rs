//! File history: a snapshot of a project folder before and after each agent turn, kept in a
//! separate ("shadow") git repository inside labdesk's data folder.
//!
//! - The project's own `.git` and the user's git settings are never read or changed: every git
//!   call runs with an empty global config, no system config, no hooks and no signing.
//! - Snapshots never change the project folder. Only `add`, `write-tree`, `commit-tree`,
//!   `update-ref` and read commands run here.
//! - Bytes are kept exactly: line-ending and filter conversions are switched off in the shadow
//!   repository's `info/attributes`, which outranks the project's `.gitattributes`.
//! - Not recorded (and reported as such): files over the size limit, nested git repositories,
//!   files the project's `.gitignore` lists, and a few heavy tool folders.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

/// Folders skipped everywhere: package and cache folders that are large and rebuilt by tools.
const DEFAULT_EXCLUDES: &[&str] = &["node_modules/", ".venv/", "venv/", "__pycache__/", ".ipynb_checkpoints/", "*.pyc", ".omp/", "labdesk-films/", "labdesk-instrument/", "labdesk-candidates/", "labdesk-runs/", "labdesk-journal.md"];
/// A walk that meets more entries than this gives up: the folder is too big to snapshot.
const MAX_ENTRIES: usize = 200_000;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Skipped {
    pub path: String,
    /// "big" (over the size limit) or "repo" (a nested git repository).
    pub why: &'static str,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub commit: String,
    pub skipped: Vec<Skipped>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Change {
    pub path: String,
    /// A (added), M (modified), D (deleted), or another git status letter.
    pub status: String,
    /// Lines added and removed; None for binary files.
    pub added: Option<u64>,
    pub removed: Option<u64>,
}

/// What a restore did: the folder's snapshot just before it and just after it.
#[derive(Clone, Debug)]
pub struct Restore {
    pub current: String,
    pub restored: String,
    pub files: Vec<Change>,
}

/// A restore was refused: these files changed after the turn.
#[derive(Debug)]
pub struct RestoreConflict(pub Vec<String>);

impl std::fmt::Display for RestoreConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "files changed after that turn: {}", self.0.join(", "))
    }
}

impl std::error::Error for RestoreConflict {}

pub struct History {
    root: PathBuf,
    max_file_bytes: u64,
    /// Above this many bytes of history for one project, its history starts over.
    max_repo_bytes: u64,
    locks: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
    /// Per project: the last snapshot's (commit, tree) and how many snapshots since the size check.
    last: Mutex<HashMap<PathBuf, (String, String, u32)>>,
}

/// While held, no other snapshot of that project runs. Get it with [`History::hold`].
pub struct Held(#[allow(dead_code)] tokio::sync::OwnedMutexGuard<()>);

impl History {
    /// Returns None when git is not installed (the feature is then off).
    pub fn new(data_dir: &Path) -> Option<Self> {
        let mut cmd = std::process::Command::new("git");
        cmd.arg("--version").stdout(Stdio::null()).stderr(Stdio::null());
        no_window(&mut cmd);
        if !cmd.status().map(|s| s.success()).unwrap_or(false) {
            return None;
        }
        let root = data_dir.join("history");
        std::fs::create_dir_all(root.join("hooks")).ok()?;
        let empty = root.join("empty.gitconfig");
        if !empty.exists() {
            std::fs::write(&empty, "").ok()?;
        }
        Some(Self {
            root,
            max_file_bytes: 5 << 20,
            max_repo_bytes: 2 << 30,
            locks: Mutex::new(HashMap::new()),
            last: Mutex::new(HashMap::new()),
        })
    }

    pub fn with_limits(mut self, max_file_bytes: u64, max_repo_bytes: u64) -> Self {
        self.max_file_bytes = max_file_bytes;
        self.max_repo_bytes = max_repo_bytes;
        self
    }

    /// The shadow repository for a project folder.
    fn repo(&self, project: &Path) -> PathBuf {
        // FNV-1a over the case-folded path: stable, and different folders get different repos.
        let key = project.to_string_lossy().replace('/', "\\").to_lowercase();
        let mut h: u64 = 0xcbf29ce484222325;
        for b in key.trim_end_matches('\\').bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        self.root.join(format!("{h:016x}.git"))
    }

    /// Reserve the project's next snapshot slot. Snapshots of one project run in the order their
    /// slots were taken.
    pub async fn hold(&self, project: &Path) -> Held {
        let lock = self.locks.lock().unwrap().entry(project.to_owned()).or_default().clone();
        Held(lock.lock_owned().await)
    }

    async fn git(&self, project: &Path, args: &[&str], stdin: Option<&[u8]>, timeout: Duration) -> Result<Vec<u8>> {
        let repo = self.repo(project);
        let mut cmd = tokio::process::Command::new("git");
        cmd.env("GIT_CONFIG_GLOBAL", self.root.join("empty.gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .args(["-c", "core.autocrlf=false", "-c", "core.safecrlf=false", "-c", "core.quotepath=false"])
            .args(["-c", "core.longpaths=true", "-c", "commit.gpgsign=false", "-c", "gc.autoDetach=false"])
            .arg("-c")
            .arg(format!("core.hooksPath={}", self.root.join("hooks").display()))
            .args(["-c", "user.name=labdesk", "-c", "user.email=labdesk@localhost"])
            .arg(format!("--git-dir={}", repo.display()))
            .arg(format!("--work-tree={}", project.display()))
            .args(args)
            .current_dir(project)
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        let mut child = cmd.spawn().context("run git")?;
        if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
            use tokio::io::AsyncWriteExt;
            pipe.write_all(data).await?;
        }
        let out = tokio::time::timeout(timeout, child.wait_with_output())
            .await
            .map_err(|_| anyhow!("git {} took too long", args.first().unwrap_or(&"")))??;
        if !out.status.success() {
            bail!("git {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(out.stdout)
    }

    async fn ensure_repo(&self, project: &Path) -> Result<()> {
        let repo = self.repo(project);
        if !repo.join("HEAD").exists() {
            self.git(project, &["init", "-q"], None, Duration::from_secs(20)).await?;
        }
        let info = repo.join("info");
        std::fs::create_dir_all(&info)?;
        // Keep bytes as they are on disk, whatever the project's .gitattributes says.
        std::fs::write(info.join("attributes"), "* -text -filter -ident -eol -working-tree-encoding\n")?;
        Ok(())
    }

    /// Record the project folder now. Returns the snapshot's commit (the previous one when
    /// nothing changed) and what was left out.
    pub async fn snapshot(&self, project: &Path, label: &str, timeout: Duration) -> Result<Snapshot> {
        let held = self.hold(project).await;
        self.snapshot_held(held, project, label, timeout).await
    }

    /// [`Self::snapshot`] with a slot taken earlier.
    pub async fn snapshot_held(&self, _held: Held, project: &Path, label: &str, timeout: Duration) -> Result<Snapshot> {
        let result = self.snapshot_inner(project, label, timeout).await;
        if result.is_err() {
            // The repository may have changed under us; read it again next time.
            self.last.lock().unwrap().remove(project);
        }
        result
    }

    async fn snapshot_inner(&self, project: &Path, label: &str, timeout: Duration) -> Result<Snapshot> {
        let deadline = tokio::time::Instant::now() + timeout;
        let left = || deadline.saturating_duration_since(tokio::time::Instant::now()).max(Duration::from_millis(1));

        let cached = self.last.lock().unwrap().get(project).cloned();
        if cached.is_none() {
            self.ensure_repo(project).await?;
        }
        // A git killed by a time limit can leave its lock files behind, which would fail every
        // later snapshot. Only labdesk uses this repository and its calls are serialized (we hold
        // the project's slot), so any lock here is stale.
        let repo = self.repo(project);
        for lock in [repo.join("index.lock"), repo.join("refs").join("heads").join("main.lock")] {
            if lock.exists() {
                let _ = std::fs::remove_file(&lock);
            }
        }
        // The size check costs a git call; do it on the first snapshot and every 25th.
        if cached.as_ref().is_none_or(|c| c.2 >= 25) {
            if self.repo_bytes(project).await.unwrap_or(0) > self.max_repo_bytes {
                // Too much history for this folder: start over rather than fill the disk.
                tracing::warn!("file history for {} is over its limit; starting over", project.display());
                std::fs::remove_dir_all(self.repo(project)).ok();
                self.last.lock().unwrap().remove(project);
                self.ensure_repo(project).await?;
            }
        }

        let root = project.to_owned();
        let max = self.max_file_bytes;
        let skipped = tokio::task::spawn_blocking(move || scan(&root, max)).await??;
        let mut exclude: String = DEFAULT_EXCLUDES.iter().map(|e| format!("{e}\n")).collect();
        for s in &skipped {
            exclude.push_str(&format!("/{}{}\n", escape_pattern(&s.path), if s.why == "repo" { "/" } else { "" }));
        }
        std::fs::write(self.repo(project).join("info").join("exclude"), exclude)?;

        self.git(project, &["add", "-A", "--", "."], None, left()).await?;
        let tree = text(self.git(project, &["write-tree"], None, left()).await?);
        // The previous snapshot: from memory, or from the repository the first time.
        let prev = match self.last.lock().unwrap().get(project).cloned() {
            Some((c, t, _)) => Some((c, t)),
            None => None,
        };
        let prev = match prev {
            Some(p) => Some(p),
            None => match self.git(project, &["rev-parse", "-q", "--verify", "refs/heads/main^{commit}"], None, left()).await {
                Ok(out) => {
                    let c = text(out);
                    let t = text(self.git(project, &["rev-parse", &format!("{c}^{{tree}}")], None, left()).await?);
                    Some((c, t))
                }
                Err(_) => None,
            },
        };
        let count = cached.as_ref().map(|c| if c.2 >= 25 { 0 } else { c.2 + 1 }).unwrap_or(1);
        if let Some((c, t)) = &prev {
            if *t == tree {
                self.last.lock().unwrap().insert(project.to_owned(), (c.clone(), t.clone(), count));
                return Ok(Snapshot { commit: c.clone(), skipped });
            }
        }
        let prev = prev.map(|p| p.0);
        let mut args = vec!["commit-tree", tree.as_str(), "-m", label];
        if let Some(prev) = &prev {
            args.extend(["-p", prev.as_str()]);
        }
        let commit = text(self.git(project, &args, None, left()).await?);
        self.git(project, &["update-ref", "refs/heads/main", &commit], None, left()).await?;
        self.last.lock().unwrap().insert(project.to_owned(), (commit.clone(), tree, count));
        Ok(Snapshot { commit, skipped })
    }

    async fn repo_bytes(&self, project: &Path) -> Result<u64> {
        let out = text(self.git(project, &["count-objects", "-v"], None, Duration::from_secs(10)).await?);
        let kb: u64 = out
            .lines()
            .filter_map(|l| l.split_once(": "))
            .filter(|(k, _)| *k == "size" || *k == "size-pack")
            .filter_map(|(_, v)| v.trim().parse::<u64>().ok())
            .sum();
        Ok(kb * 1024)
    }

    /// Files that differ between two snapshots.
    pub async fn changes(&self, project: &Path, before: &str, after: &str) -> Result<Vec<Change>> {
        check_commit(before)?;
        check_commit(after)?;
        let t = Duration::from_secs(20);
        let names = self.git(project, &["diff", "--no-renames", "--name-status", "-z", before, after], None, t).await?;
        let nums = self.git(project, &["diff", "--no-renames", "--numstat", "-z", before, after], None, t).await?;
        let mut counts: HashMap<String, (Option<u64>, Option<u64>)> = HashMap::new();
        for rec in nums.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let line = String::from_utf8_lossy(rec);
            let mut parts = line.splitn(3, '\t');
            let (a, d, p) = (parts.next(), parts.next(), parts.next());
            if let (Some(a), Some(d), Some(p)) = (a, d, p) {
                counts.insert(p.to_owned(), (a.parse().ok(), d.parse().ok()));
            }
        }
        let fields: Vec<String> = names.split(|b| *b == 0).map(|f| String::from_utf8_lossy(f).into_owned()).collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i + 1 < fields.len() {
            let status = fields[i].clone();
            let path = fields[i + 1].clone();
            i += 2;
            if status.is_empty() {
                continue;
            }
            let (added, removed) = counts.get(&path).cloned().unwrap_or((None, None));
            out.push(Change { path, status: status[..1].to_owned(), added, removed });
        }
        Ok(out)
    }

    /// path -> blob id for every file in a snapshot.
    async fn tree_files(&self, project: &Path, commit: &str) -> Result<HashMap<String, String>> {
        let out = self.git(project, &["ls-tree", "-r", "-z", "--full-tree", commit], None, Duration::from_secs(30)).await?;
        let mut map = HashMap::new();
        for rec in out.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let line = String::from_utf8_lossy(rec);
            // "<mode> blob <id>\t<path>"
            if let Some((meta, path)) = line.split_once('\t') {
                if let Some(id) = meta.split(' ').nth(2) {
                    map.insert(path.to_owned(), id.to_owned());
                }
            }
        }
        Ok(map)
    }

    /// Put `paths` back the way they were in `before`, provided each one is now exactly as it
    /// was in `after` (otherwise nothing is changed and the conflicting paths are returned as
    /// the error). Files that `before` did not have are deleted. The folder is recorded just
    /// before (so the restore can be undone) and just after.
    pub async fn restore(&self, project: &Path, before: &str, after: &str, paths: &[String], timeout: Duration) -> Result<Restore> {
        check_commit(before)?;
        check_commit(after)?;
        if paths.is_empty() {
            bail!("no files given");
        }
        for p in paths {
            let bad = p.is_empty()
                || p.starts_with('/')
                || p.contains('\\')
                || p.contains(':')
                || p.split('/').any(|c| c.is_empty() || c == "." || c == "..");
            if bad {
                bail!("bad path: {p}");
            }
        }
        let held = self.hold(project).await;
        let current = self.snapshot_held_ref(project, "before restore", timeout).await?;
        let (cur, aft, bef) = (
            self.tree_files(project, &current.commit).await?,
            self.tree_files(project, after).await?,
            self.tree_files(project, before).await?,
        );
        let conflicts: Vec<String> = paths.iter().filter(|p| cur.get(*p) != aft.get(*p)).cloned().collect();
        if !conflicts.is_empty() {
            drop(held);
            return Err(anyhow!(RestoreConflict(conflicts)));
        }
        for p in paths {
            if !bef.contains_key(p) && !aft.contains_key(p) {
                bail!("not in these snapshots: {p}");
            }
        }
        for p in paths {
            let file = p.split('/').fold(project.to_owned(), |acc, c| acc.join(c));
            match bef.get(p) {
                None => {
                    if file.is_file() {
                        std::fs::remove_file(&file).with_context(|| format!("delete {p}"))?;
                        // Folders the deleted file leaves empty go too: a folder the turn made
                        // would otherwise stay behind (an evaluation that reads every folder
                        // then fails on the empty one).
                        remove_empty_parents(project, &file);
                    }
                }
                Some(id) => {
                    let bytes = self.git(project, &["cat-file", "blob", id], None, Duration::from_secs(60)).await?;
                    if let Some(dir) = file.parent() {
                        std::fs::create_dir_all(dir)?;
                    }
                    std::fs::write(&file, bytes).with_context(|| format!("write {p}"))?;
                }
            }
        }
        let restored = self.snapshot_held_ref(project, "after restore", timeout).await?;
        let files = self.changes(project, &current.commit, &restored.commit).await?;
        drop(held);
        Ok(Restore { current: current.commit, restored: restored.commit, files })
    }

    /// A snapshot while the caller already holds the project's slot.
    async fn snapshot_held_ref(&self, project: &Path, label: &str, timeout: Duration) -> Result<Snapshot> {
        let result = self.snapshot_inner(project, label, timeout).await;
        if result.is_err() {
            self.last.lock().unwrap().remove(project);
        }
        result
    }

    /// The text diff of one file between two snapshots, at most `max_bytes`.
    pub async fn diff(&self, project: &Path, before: &str, after: &str, path: &str, max_bytes: usize) -> Result<(String, bool)> {
        check_commit(before)?;
        check_commit(after)?;
        if path.is_empty() || path.contains('\0') {
            bail!("bad path");
        }
        let spec = format!(":(literal){path}");
        let out = self
            .git(project, &["diff", "--no-color", "--no-ext-diff", "--no-renames", before, after, "--", &spec], None, Duration::from_secs(20))
            .await?;
        let cut = out.len() > max_bytes;
        let mut text = String::from_utf8_lossy(&out[..out.len().min(max_bytes)]).into_owned();
        if cut {
            // Do not end inside a multi-byte character's replacement mess: cut at a line end.
            if let Some(i) = text.rfind('\n') {
                text.truncate(i + 1);
            }
        }
        Ok((text, cut))
    }
}

/// Remove the folders above `file` that are empty, up to (not including) `root`.
pub fn remove_empty_parents(root: &Path, file: &Path) {
    let mut dir = file.parent();
    while let Some(d) = dir {
        if d == root || !d.starts_with(root) {
            break;
        }
        // remove_dir fails on a folder that still holds something: that ends the walk.
        if std::fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}

fn no_window(_cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        _cmd.creation_flags(0x0800_0000);
    }
}

fn text(out: Vec<u8>) -> String {
    String::from_utf8_lossy(&out).trim().to_owned()
}

fn check_commit(id: &str) -> Result<()> {
    if id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        bail!("bad snapshot id")
    }
}

/// Escape a path for a gitignore pattern.
fn escape_pattern(p: &str) -> String {
    let mut out = String::new();
    for c in p.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\' | '!' | '#') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Walk the project: nested git repositories and files over `max` bytes, as paths relative to
/// the project with `/` separators. Does not enter `.git` folders, nested repositories or the
/// default excluded folders.
fn scan(root: &Path, max: u64) -> Result<Vec<Skipped>> {
    let skip_dirs: Vec<&str> = DEFAULT_EXCLUDES.iter().filter_map(|e| e.strip_suffix('/')).collect();
    let mut out = Vec::new();
    let mut stack = vec![root.to_owned()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES {
                bail!("too many files in the project folder (over {MAX_ENTRIES})");
            }
            let Ok(ft) = e.file_type() else { continue };
            let path = e.path();
            let rel = || path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            let name = e.file_name();
            let name = name.to_string_lossy();
            if ft.is_dir() {
                if name == ".git" || skip_dirs.contains(&name.as_ref()) {
                    continue;
                }
                if path.join(".git").exists() {
                    out.push(Skipped { path: rel(), why: "repo" });
                    continue;
                }
                stack.push(path);
            } else if ft.is_file() && e.metadata().map(|m| m.len() > max).unwrap_or(false) {
                out.push(Skipped { path: rel(), why: "big" });
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("labdesk-hist-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn repo_dir(h: &History, project: &Path) -> PathBuf {
        h.repo(project)
    }

    fn sh(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    #[tokio::test]
    async fn snapshots_and_changes() {
        let data = temp("data");
        let proj = temp("proj");
        let h = History::new(&data).expect("git installed").with_limits(1000, 1 << 30);
        std::fs::write(proj.join("crlf.txt"), "a\r\nb\r\n").unwrap();
        std::fs::write(proj.join("gone.txt"), "x\n").unwrap();
        std::fs::write(proj.join(".gitattributes"), "* text=auto\n").unwrap();
        std::fs::write(proj.join(".gitignore"), "data/\n").unwrap();
        std::fs::create_dir_all(proj.join("data")).unwrap();
        std::fs::write(proj.join("data/out.csv"), "1\n").unwrap();
        std::fs::create_dir_all(proj.join("한글 폴더")).unwrap();
        std::fs::write(proj.join("한글 폴더/메모.txt"), "가\n").unwrap();
        std::fs::write(proj.join("big.bin"), vec![0u8; 2000]).unwrap();
        // A nested repository without a commit makes a plain `git add` fail; it must be skipped.
        std::fs::create_dir_all(proj.join("empty-repo")).unwrap();
        sh(&proj.join("empty-repo"), &["init", "-q"]);
        std::fs::write(proj.join("empty-repo/f.txt"), "y").unwrap();
        // The project's own repository is left alone.
        sh(&proj, &["init", "-q"]);

        let a = h.snapshot(&proj, "before", Duration::from_secs(30)).await.unwrap();
        assert_eq!(a.skipped, vec![Skipped { path: "big.bin".into(), why: "big" }, Skipped { path: "empty-repo".into(), why: "repo" }]);
        let again = h.snapshot(&proj, "same", Duration::from_secs(30)).await.unwrap();
        assert_eq!(again.commit, a.commit, "nothing changed: same snapshot");

        std::fs::write(proj.join("crlf.txt"), "a\r\nCHANGED\r\n").unwrap();
        std::fs::remove_file(proj.join("gone.txt")).unwrap();
        std::fs::write(proj.join("한글 폴더/새 파일.txt"), "나\n").unwrap();
        std::fs::write(proj.join("data/out.csv"), "2\n").unwrap();
        let b = h.snapshot(&proj, "after", Duration::from_secs(30)).await.unwrap();
        assert_ne!(a.commit, b.commit);

        let ch = h.changes(&proj, &a.commit, &b.commit).await.unwrap();
        let summary: Vec<(String, String, Option<u64>)> = ch.iter().map(|c| (c.path.clone(), c.status.clone(), c.added)).collect();
        assert_eq!(
            summary,
            vec![
                ("crlf.txt".into(), "M".into(), Some(1)),
                ("gone.txt".into(), "D".into(), Some(0)),
                ("한글 폴더/새 파일.txt".into(), "A".into(), Some(1)),
            ],
            "ignored data/ is not recorded"
        );
        let (d, cut) = h.diff(&proj, &a.commit, &b.commit, "crlf.txt", 10_000).await.unwrap();
        assert!(d.contains("-b\r\n") && d.contains("+CHANGED\r\n") && !cut, "bytes kept, CRLF included: {d:?}");
        assert!(h.diff(&proj, "nope", &b.commit, "crlf.txt", 100).await.is_err());

        // Restore: put the turn's changes back, then undo the restore.
        let r = h.restore(&proj, &a.commit, &b.commit, &["crlf.txt".into(), "gone.txt".into(), "한글 폴더/새 파일.txt".into()], Duration::from_secs(30)).await.unwrap();
        assert_eq!(std::fs::read(proj.join("crlf.txt")).unwrap(), b"a\r\nb\r\n", "bytes as before");
        assert_eq!(std::fs::read_to_string(proj.join("gone.txt")).unwrap(), "x\n", "deleted file is back");
        assert!(!proj.join("한글 폴더/새 파일.txt").exists(), "file the turn added is gone");
        assert!(proj.join("한글 폴더").is_dir(), "a folder that still holds a file stays");
        assert_eq!(r.files.len(), 3);
        h.restore(&proj, &r.current, &r.restored, &["crlf.txt".into(), "gone.txt".into(), "한글 폴더/새 파일.txt".into()], Duration::from_secs(30)).await.unwrap();
        assert_eq!(std::fs::read(proj.join("crlf.txt")).unwrap(), b"a\r\nCHANGED\r\n", "undo of the restore");
        assert!(proj.join("한글 폴더/새 파일.txt").exists());

        // Folders a turn made for its new file go with the file (an empty folder stays otherwise).
        let before_runs = h.snapshot(&proj, "before runs", Duration::from_secs(30)).await.unwrap();
        std::fs::create_dir_all(proj.join("runs/c2/1")).unwrap();
        std::fs::write(proj.join("runs/c2/1/run.json"), "{}").unwrap();
        let with_runs = h.snapshot(&proj, "with runs", Duration::from_secs(30)).await.unwrap();
        h.restore(&proj, &before_runs.commit, &with_runs.commit, &["runs/c2/1/run.json".into()], Duration::from_secs(30)).await.unwrap();
        assert!(!proj.join("runs").exists(), "empty folders removed up to the project");
        assert!(proj.is_dir());

        // A file changed after the turn is never overwritten.
        std::fs::write(proj.join("crlf.txt"), "edited by hand\n").unwrap();
        let err = h.restore(&proj, &a.commit, &b.commit, &["crlf.txt".into(), "gone.txt".into()], Duration::from_secs(30)).await.unwrap_err();
        let conflict = err.downcast_ref::<RestoreConflict>().expect("conflict error");
        assert_eq!(conflict.0, vec!["crlf.txt".to_owned()]);
        assert_eq!(std::fs::read_to_string(proj.join("crlf.txt")).unwrap(), "edited by hand\n");
        assert!(!proj.join("gone.txt").exists(), "nothing changed when one file conflicts");
        for bad in ["../x", "/etc/x", "a/../b", "C:/x", "a\\b"] {
            assert!(h.restore(&proj, &a.commit, &b.commit, &[bad.into()], Duration::from_secs(30)).await.is_err(), "{bad}");
        }

        // A snapshot killed by its time limit must not break the next one (git may leave
        // index.lock behind when it is killed).
        std::fs::write(proj.join("timeout.txt"), "t").unwrap();
        let mut timed_out = 0;
        for ms in [1, 5, 20, 50] {
            if h.snapshot(&proj, "short", Duration::from_millis(ms)).await.is_err() {
                timed_out += 1;
            }
        }
        assert!(timed_out > 0, "at least one short snapshot timed out");
        std::fs::write(repo_dir(&h, &proj).join("index.lock"), "").unwrap();
        let ok = h.snapshot(&proj, "after timeouts", Duration::from_secs(30)).await;
        assert!(ok.is_ok(), "next snapshot works after a timeout and a stale lock: {ok:?}");

        // The project's own .git saw nothing.
        let st = std::process::Command::new("git").args(["log", "--oneline"]).current_dir(&proj).output().unwrap();
        assert!(!st.status.success() || st.stdout.is_empty(), "project repo has no commits");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&proj);
    }
}
