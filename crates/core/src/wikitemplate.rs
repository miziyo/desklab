//! Item 4-62 stage 2: the starter wiki.
//!
//! The user (2026-12-15): other people should be able to keep their own wiki ("다른 사람들은 다른
//! 사람들의 나름의 위키로 할 수 있게"), and agreed to a starter template ("그래 그거 좋네").
//!
//! The automatic wiki work (the keeper, adding sources, checking claims, the weekly tidy, the
//! Drive tidy) follows WIKI_RULES and runs the wiki's own `tools/`. So it is on only for a wiki
//! that has them ("full"). Any folder with `index.md` still gives search and read. An empty
//! folder chosen as the wiki gets the starter: a generic copy of the user's own wiki layout with
//! no personal content. The user's wiki already has this layout, so nothing changes there.

use std::path::Path;

use anyhow::{Result, anyhow};

/// The starter files (path in the wiki, text). `.gitignore` is kept under another name in this
/// repository so it does not apply here.
const FILES: &[(&str, &str)] = &[
    ("index.md", include_str!("../wiki-template/index.md")),
    ("README.md", include_str!("../wiki-template/README.md")),
    ("WIKI_RULES.md", include_str!("../wiki-template/WIKI_RULES.md")),
    ("log.md", include_str!("../wiki-template/log.md")),
    ("sources.csv", include_str!("../wiki-template/sources.csv")),
    ("wiki_config.json", include_str!("../wiki-template/wiki_config.json")),
    ("tests/topics.md", include_str!("../wiki-template/tests/topics.md")),
    (".gitignore", include_str!("../wiki-template/gitignore.txt")),
    (".gitattributes", "* -text\n"),
    (".wiki_lock", "free\n"),
    ("tools/wikilib.py", include_str!("../wiki-template/tools/wikilib.py")),
    ("tools/check_numbers.py", include_str!("../wiki-template/tools/check_numbers.py")),
    ("tools/check_wiki.py", include_str!("../wiki-template/tools/check_wiki.py")),
    ("tools/revision_scan.py", include_str!("../wiki-template/tools/revision_scan.py")),
    ("tools/build_sources.py", include_str!("../wiki-template/tools/build_sources.py")),
    ("tools/build_view.py", include_str!("../wiki-template/tools/build_view.py")),
    ("tools/notes_lib.py", include_str!("../wiki-template/tools/notes_lib.py")),
    ("tools/research_repo_state.py", include_str!("../wiki-template/tools/research_repo_state.py")),
    ("tools/wiki_inbox.py", include_str!("../wiki-template/tools/wiki_inbox.py")),
];

/// The files the keeper's steps need (WIKI_RULES 6절, 9절).
const NEEDED: [&str; 3] = ["WIKI_RULES.md", "tools/check_wiki.py", "tools/wiki_inbox.py"];

/// The wiki has the rules and tools the automatic work runs.
pub(crate) fn is_full(dir: &Path) -> bool {
    NEEDED.iter().all(|f| dir.join(f).is_file())
}

/// A folder the starter may fill: one that is there and empty. A missing folder is not made, so
/// a mistyped path is refused as before ("no index.md") and never becomes a new wiki.
pub(crate) fn is_empty_folder(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut it| it.next().is_none())
}

/// Put the starter into an empty folder, then make it a git folder with one
/// commit when git is there (the checks read git; without git they still run).
pub(crate) async fn fill(dir: &Path) -> Result<()> {
    if !is_empty_folder(dir) {
        return Err(anyhow!("빈 폴더가 아닙니다"));
    }
    if let Err(e) = write_files(dir) {
        // A half-made starter would block the next try ("not empty"): empty the folder again. It
        // was empty before, so nothing of the user's is in it.
        if let Ok(it) = std::fs::read_dir(dir) {
            for entry in it.flatten() {
                let p = entry.path();
                let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
            }
        }
        return Err(e.into());
    }
    let git = |args: &[&str]| {
        let mut cmd = tokio::process::Command::new("git");
        cmd.arg("-C").arg(dir).args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        cmd
    };
    if git(&["init", "-q", "-b", "main"]).status().await.is_ok_and(|s| s.success()) && git(&["add", "-A"]).status().await.is_ok_and(|s| s.success()) {
        // A PC without a git name still gets the first commit.
        let _ = git(&["-c", "user.name=labdesk", "-c", "user.email=labdesk@localhost", "commit", "-q", "-m", "wiki: labdesk 기본 틀"]).status().await;
    }
    Ok(())
}

fn write_files(dir: &Path) -> std::io::Result<()> {
    for (rel, text) in FILES {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, text)?;
    }
    for sub in ["pages", "notes", "raw_snapshot"] {
        std::fs::create_dir_all(dir.join(sub))?;
    }
    Ok(())
}

/// The keeper's tools read the inbox folder from `.wiki_local.json` (not in git). Only a wiki
/// whose `.gitignore` names that file gets it: an older wiki (the user's own) is left as it is.
pub(crate) fn write_local(dir: &Path, inbox: Option<&str>) {
    let ignored = std::fs::read_to_string(dir.join(".gitignore")).is_ok_and(|t| t.lines().any(|l| l.trim() == ".wiki_local.json"));
    if !is_full(dir) || !ignored {
        return;
    }
    let path = dir.join(".wiki_local.json");
    let body = serde_json::json!({ "inbox": inbox });
    if let Err(e) = std::fs::write(&path, serde_json::to_string_pretty(&body).unwrap_or_default()) {
        tracing::warn!("wiki: cannot write {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fills_an_empty_folder_only() {
        let d = std::env::temp_dir().join(format!("labdesk-wiki-template-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        // A missing folder is not filled.
        assert!(!is_empty_folder(&d));
        std::fs::create_dir_all(&d).unwrap();
        assert!(is_empty_folder(&d));
        fill(&d).await.unwrap();
        assert!(is_full(&d) && d.join("index.md").is_file() && d.join("pages").is_dir());
        assert_eq!(std::fs::read_to_string(d.join(".wiki_lock")).unwrap().trim(), "free");
        assert!(!is_empty_folder(&d));
        assert!(fill(&d).await.is_err());
        write_local(&d, Some("/tmp/inbox"));
        assert!(std::fs::read_to_string(d.join(".wiki_local.json")).unwrap().contains("/tmp/inbox"));
        // A wiki with only index.md is not full.
        let e = d.join("plain");
        std::fs::create_dir_all(&e).unwrap();
        std::fs::write(e.join("index.md"), "x").unwrap();
        assert!(!is_full(&e));
        let _ = std::fs::remove_dir_all(&d);
    }
}
