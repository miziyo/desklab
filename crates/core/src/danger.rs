//! Item 4-46 stage 7: which shell commands still ask before they run.
//!
//! In pi sessions shell commands run without asking, except dangerous ones (user decision
//! 2026-12-02: "진짜 그 파일 전체 삭제 뭐 그런 느낌의 것 아니면 문제 없다", "모든 pi 세션이지 위험
//! 명령에 대해서만"). Dangerous means losing many files or history at once: recursive deletes,
//! formatting a drive, and git commands that throw away work or rewrite a remote.
//!
//! The check reads the command text only, so it can be got around (a script file that deletes,
//! code built at run time). The user accepted that: commands also need to work outside the folder.

/// Words of one simple command, lower case, with quotes and brackets taken off.
fn words(segment: &str) -> Vec<String> {
    segment
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '(' | ')' | '{' | '}' | '[' | ']' | ',')).to_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

/// A program name without folder and `.exe`.
fn program(word: &str) -> &str {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
    base.strip_suffix(".exe").unwrap_or(base)
}

/// A short Unix flag group of rm's letters (`-rf`, `-R` after lower-casing) with `r`, or `--recursive`.
/// PowerShell's `-Force` is not one.
fn unix_recursive(flag: &str) -> bool {
    flag == "--recursive" || (flag.starts_with('-') && !flag.starts_with("--") && flag.len() > 1 && flag[1..].chars().all(|c| "rfivd".contains(c)) && flag.contains('r'))
}

/// A PowerShell `-Recurse` (any unambiguous abbreviation, from `-r`).
fn ps_recurse(flag: &str) -> bool {
    // `-Recurse:$true` names the switch with a value.
    let flag = flag.split(':').next().unwrap_or(flag);
    flag.len() >= 2 && "-recurse".starts_with(flag)
}

/// What one command does, starting at `w[i]`, when that word names a program.
fn dangerous_at(w: &[String], i: usize) -> bool {
    let args = &w[i + 1..];
    let has = |pred: &dyn Fn(&str) -> bool| args.iter().any(|a| pred(a));
    match program(&w[i]) {
        // bash rm, PowerShell rm/Remove-Item/ri/rmdir/rd/del/erase aliases
        "rm" => has(&|a| unix_recursive(a) || ps_recurse(a)),
        "remove-item" | "ri" => has(&|a| ps_recurse(a)),
        "rmdir" | "rd" => has(&|a| a == "/s" || ps_recurse(a)),
        "del" | "erase" => has(&|a| a == "/s" || ps_recurse(a)),
        "rimraf" => true,
        "find" => has(&|a| a == "-delete") || (has(&|a| a == "-exec") && has(&|a| a == "rm")),
        "format" => args.first().is_some_and(|a| a.len() == 2 && a.ends_with(':')),
        "format-volume" | "clear-disk" | "initialize-disk" | "diskpart" => true,
        p if p.starts_with("mkfs") => true,
        "dd" => has(&|a| a.starts_with("of=/dev/") || a.starts_with("of=\\\\.\\")),
        "git" => {
            let sub = args.iter().find(|a| !a.starts_with('-')).map(String::as_str);
            match sub {
                Some("clean") => has(&|a| a == "--force" || (a.starts_with('-') && !a.starts_with("--") && a.contains('f'))),
                Some("reset") => has(&|a| a == "--hard"),
                Some("push") => has(&|a| a == "-f" || a == "--force" || a.starts_with("--force-with-lease") || a.starts_with("--mirror") || a == "--delete" || a == "-d"),
                Some("checkout") => has(&|a| a == "--") && has(&|a| a == "."),
                _ => false,
            }
        }
        _ => false,
    }
}

/// True when the shell command may delete many files or history at once.
pub fn dangerous_command(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    // Code that deletes a whole tree, whatever runs it (python -c, node -e, a heredoc).
    if ["rmtree", "removedirs", "rm_rf", "[system.io.directory]::delete"].iter().any(|k| lower.contains(k))
        || (["rmsync(", "rmdirsync(", ".rm(", "rmdir("].iter().any(|k| lower.contains(k)) && lower.contains("recursive"))
        || (lower.contains("directory.delete(") && lower.contains("true"))
    {
        return true;
    }
    // Each simple command, and every program word inside wrappers (bash -c "...", xargs ...).
    for segment in command.split(['\n', ';', '|', '&']) {
        let w = words(segment);
        if (0..w.len()).any(|i| dangerous_at(&w, i)) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::dangerous_command as d;

    #[test]
    fn dangerous_commands_ask() {
        for c in [
            "rm -rf build",
            "rm -r data/",
            "rm -fr /c/Users/x",
            "rm --recursive old",
            "sudo rm -Rf /",
            "cd x && rm -rf *",
            "bash -c \"rm -rf out\"",
            "find . -name '*.o' | xargs rm -rf",
            "find . -type f -delete",
            "Remove-Item -Recurse -Force C:\\data",
            "Remove-Item C:\\data -Rec",
            "ri -r x",
            "Remove-Item C:\\data -Recurse:$true -Force",
            "rm -r x",
            "rmdir /s /q C:\\proj",
            "rd /s x",
            "del /s /q *.*",
            "erase /S x",
            "format D:",
            "Format-Volume -DriveLetter D",
            "diskpart",
            "mkfs.ext4 /dev/sdb1",
            "dd if=/dev/zero of=/dev/sda",
            "git clean -fdx",
            "git clean -f",
            "git reset --hard HEAD~3",
            "git push --force origin main",
            "git push -f",
            "git push --force-with-lease",
            "git checkout -- .",
            "python -c \"import shutil; shutil.rmtree('data')\"",
            "node -e \"require('fs').rmSync('x', { recursive: true })\"",
            "powershell -Command \"[System.IO.Directory]::Delete('C:\\x', $true)\"",
            "npx rimraf dist",
        ] {
            assert!(d(c), "should ask: {c}");
        }
    }

    #[test]
    fn ordinary_commands_run() {
        for c in [
            "ls -la",
            "rm -f old.log",
            "rm notes.txt",
            "Remove-Item out.txt",
            "del result.csv",
            "rmdir empty",
            "python eval.py --runs 5",
            "python -c \"print(6*7)\"",
            "git status",
            "git reset HEAD file.py",
            "git push origin main",
            "git clean -n",
            "git checkout main",
            "find . -name '*.py'",
            "grep -r format src",
            "rm -Force out.txt",
            "cargo build --release",
            "dir /s",
        ] {
            assert!(!d(c), "should run: {c}");
        }
    }
}
