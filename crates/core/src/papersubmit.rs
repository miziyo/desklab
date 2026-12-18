//! Item 4-61: package the agent's manuscript and render the server's claim table.
use std::fmt::Write;

use super::*;
use crate::paperrun::End;

const FILE_MAX: u64 = 200 * 1024 * 1024;
const TOTAL_MAX: u64 = 1024 * 1024 * 1024;
const COUNT_MAX: usize = 2_000;
const FILE_SIZE: &str = "파일 하나는 200MB까지입니다.";
const TOTAL_SIZE: &str = "투고 파일 전체는 1GB까지입니다.";
pub(super) const GUIDE_REQUIRED: &str = "투고 지침 인용구 행이 없습니다 (paper_claim kind guide)";

#[derive(Deserialize)]
pub(crate) struct SubmitInput {
    journal: String,
    guide: String,
    manuscript: PathBuf,
    pdf: PathBuf,
    #[serde(default)]
    figures: Vec<PathBuf>,
    #[serde(default)]
    code: Vec<PathBuf>,
    report: PathBuf,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct Submission {
    n: u64,
    journal: String,
    pub(super) guide: String,
    files: BTreeMap<String, String>,
    at: u64,
}

impl Submission {
    pub(super) fn at(&self) -> u64 {
        self.at
    }

    pub(super) fn folder(&self, evidence: &Path) -> PathBuf {
        evidence.join("submission").join(self.n.to_string())
    }

    pub(super) async fn changed_files(&self, evidence: &Path, cancel: &Cancel) -> Result<usize> {
        let folder = self.folder(evidence);
        let base = resolved(&folder).await.ok();
        let mut changed = 0;
        for (name, hash) in &self.files {
            cancelled(cancel)?;
            let path = folder.join(name);
            let regular = fs::symlink_metadata(&path).await.is_ok_and(|m| m.is_file() && !research::is_link(&m));
            let in_package = regular && if let Some(base) = &base {
                resolved(&path).await.is_ok_and(|actual| normalize_path(&actual, "") == normalize_path(&base.join(name), ""))
            } else { false };
            let same = in_package && read_hash_prefix(&path, None, 0, Some((FILE_MAX, FILE_SIZE)), cancel).await
                .is_ok_and(|(actual, _, _)| actual == *hash);
            changed += usize::from(!same);
        }
        cancelled(cancel)?;
        Ok(changed)
    }
}

pub(super) fn has_guide(run: &PaperRun, source: &str) -> bool {
    run.sources.iter().any(|s| s.id == source && s.ok)
        && run.claims.iter().any(|r| !r.deleted && r.kind == Kind::Guide && r.citation().0 == source)
}

#[derive(Clone)]
pub(crate) struct Staging {
    work: PathBuf,
    folder: PathBuf,
}

impl Staging {
    pub(crate) async fn publish(&self) -> Result<()> {
        // A restart between the rename and state save can leave an unrecorded package.
        match fs::rename(&self.folder, self.work.join("orphan")).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(WRITE_ERROR.into()),
        }
        fs::rename(self.work.join("package"), &self.folder).await.map_err(|_| WRITE_ERROR.into())
    }

    pub(crate) async fn cleanup(&self, rollback: bool) {
        if rollback {
            let _ = fs::remove_dir_all(&self.folder).await;
        }
        let _ = fs::remove_dir_all(&self.work).await;
    }
}

#[derive(Default)]
struct Package {
    files: BTreeMap<String, PathBuf>,
    code_dirs: Vec<String>,
    bytes: u64,
}

impl Package {
    fn add(&mut self, relative: String, path: PathBuf, bytes: u64) -> Result<()> {
        if self.files.len() == COUNT_MAX {
            return Err("투고 파일은 2,000개까지입니다.".into());
        }
        if bytes > FILE_MAX {
            return Err(FILE_SIZE.into());
        }
        self.bytes += bytes;
        if self.bytes > TOTAL_MAX {
            return Err(TOTAL_SIZE.into());
        }
        if self.files.insert(relative, path).is_some() {
            return Err("투고 파일 이름이 겹칩니다.".into());
        }
        Ok(())
    }
}

fn input_path(folder: &Path, path: &Path) -> Result<(PathBuf, std::fs::Metadata)> {
    if path.as_os_str().is_empty() {
        return Err("투고 파일 경로를 확인하세요.".into());
    }
    let path = std::path::absolute(folder.join(path)).map_err(|_| READ_ERROR)?;
    let meta = std::fs::symlink_metadata(&path).map_err(|_| "투고 파일 경로를 확인하세요.")?;
    if research::is_link(&meta) {
        return Err("투고 경로에 링크를 쓸 수 없습니다.".into());
    }
    Ok((path, meta))
}

fn last_name(path: &Path) -> Result<&str> {
    path.file_name().and_then(|name| name.to_str()).ok_or_else(|| "투고 파일 이름을 확인하세요.".into())
}

fn inventory(folder: &Path, input: SubmitInput, ext: &str, cancel: &Cancel) -> Result<Package> {
    let mut package = Package::default();
    let named = [(Some(format!("manuscript.{ext}")), input.manuscript),
        (Some("manuscript.pdf".into()), input.pdf), (Some("report.md".into()), input.report)];
    for (relative, path) in named.into_iter().chain(input.figures.into_iter().map(|path| (None, path))) {
        cancelled(cancel)?;
        let (path, meta) = input_path(folder, &path)?;
        if !meta.is_file() { return Err("투고 파일 경로를 확인하세요.".into()); }
        let relative = match relative { Some(name) => name, None => format!("figures/{}", last_name(&path)?) };
        package.add(relative, path, meta.len())?;
    }

    let mut code_names = BTreeSet::new();
    for path in input.code {
        cancelled(cancel)?;
        let (path, meta) = input_path(folder, &path)?;
        let name = format!("code/{}", last_name(&path)?);
        let key = if cfg!(windows) { name.to_lowercase() } else { name.clone() };
        if !code_names.insert(key) { return Err("투고 코드 이름이 겹칩니다.".into()); }
        if meta.is_file() {
            package.add(name, path, meta.len())?;
        } else if meta.is_dir() {
            package.code_dirs.push(name.clone());
            let mut added = Ok(());
            research::visit_files(&path, research::Walk::Submission, |_| false, cancel, |file, meta| {
                added = (|| {
                    let suffix = file.strip_prefix(&path).map_err(|_| READ_ERROR)?;
                    let parts = suffix.iter().map(|part| part.to_str().ok_or(READ_ERROR))
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    package.add(format!("{name}/{}", parts.join("/")), file, meta.len())
                })();
                added.is_ok()
            })?;
            added?;
        } else {
            return Err("투고 코드 경로를 확인하세요.".into());
        }
    }
    Ok(package)
}

fn check_manuscript(ext: &str, bytes: &[u8]) -> Result<()> {
    match ext {
        // Check the local ZIP signature and Word entry name without unpacking the document.
        "docx" if bytes.starts_with(b"PK\x03\x04") && bytes.windows(17).any(|s| s == b"word/document.xml") => Ok(()),
        "tex" if std::str::from_utf8(bytes).is_ok_and(|s| s.contains(r"\begin{document}")) => Ok(()),
        "docx" => Err("DOCX 파일 형식을 확인하세요.".into()),
        _ => Err("TeX 파일에 \\begin{document}가 필요합니다.".into()),
    }
}

fn check_pdf_signature(bytes: &[u8]) -> Result<()> {
    if bytes.starts_with(b"%PDF-") { Ok(()) } else { Err("PDF 파일 형식을 확인하세요.".into()) }
}

fn pdf_words(text: &str) -> Result<usize> {
    let words = text.split_whitespace().count();
    if words >= 300 { Ok(words) } else { Err(format!("PDF 글자가 너무 적습니다 ({words}단어, 최소 300단어).")) }
}

async fn copy_and_check(work: &Path, package: Package, ext: &'static str, data: &Path, cancel: &Cancel) -> Result<(BTreeMap<String, String>, usize)> {
    let dest = work.join("package");
    let mut files = BTreeMap::new();
    let mut bytes = 0;
    for dir in package.code_dirs {
        fs::create_dir_all(dest.join(dir)).await.map_err(|_| WRITE_ERROR)?;
    }
    for (relative, input) in package.files {
        cancelled(cancel)?;
        if !fs::symlink_metadata(&input).await.is_ok_and(|m| m.is_file() && !research::is_link(&m)) {
            return Err(READ_ERROR.into());
        }
        let is_pdf = relative == "manuscript.pdf";
        // Run the converter in the server's scratch directory, away from the copied agent files.
        let file = if is_pdf { work.join("convert.pdf") } else { dest.join(&relative) };
        fs::create_dir_all(file.parent().unwrap()).await.map_err(|_| WRITE_ERROR)?;
        let remaining = TOTAL_MAX - bytes;
        let limit = if remaining < FILE_MAX { (remaining, TOTAL_SIZE) } else { (FILE_MAX, FILE_SIZE) };
        let (hash, count, prefix) = read_hash_prefix(&input, Some(&file), if is_pdf { 5 } else { 0 }, Some(limit), cancel).await?;
        if is_pdf { check_pdf_signature(&prefix)?; }
        bytes += count;
        files.insert(relative, hash);
    }
    let editable = dest.join(format!("manuscript.{ext}"));
    let report = dest.join("report.md");
    let validation = tokio::task::spawn_blocking(move || -> Result<()> {
        check_manuscript(ext, &std::fs::read(editable).map_err(|_| READ_ERROR)?)?;
        let report = std::fs::read_to_string(report).map_err(|_| "보고서는 UTF-8로 쓰세요.")?;
        if report.chars().take(200).count() < 200 { return Err("보고서는 200자 이상 쓰세요.".into()); }
        Ok(())
    });
    let mut stopped = cancel.clone();
    tokio::select! {
        biased;
        _ = stopped.wait_for(|v| *v) => return Err(STOPPED.into()),
        res = validation => res.map_err(|_| READ_ERROR)??,
    }
    let text = convert_pdf(work, data, cancel).await;
    cancelled(cancel)?;
    let words = pdf_words(&text?)?;
    fs::rename(work.join("convert.pdf"), dest.join("manuscript.pdf")).await.map_err(|_| WRITE_ERROR)?;
    Ok((files, words))
}

pub(super) async fn prepare(run: &PaperRun, evidence: &Path, input: SubmitInput, data: &Path, cancel: &Cancel) -> Result<Completed> {
    if !has_guide(run, &input.guide) { return Err(GUIDE_REQUIRED.into()); }
    if !one_line(&input.journal) || input.figures.len() > 50 || input.code.len() > 20 {
        return Err("학술지 이름 한 줄, 그림 0~50개, 코드 0~20개를 확인하세요.".into());
    }
    let ext = match input.manuscript.extension().and_then(|s| s.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("docx") => "docx",
        Some("tex") => "tex",
        _ => return Err("원고는 .docx 또는 .tex여야 합니다.".into()),
    };
    let n = run.submission.as_ref().map_or(1, |record| record.n + 1);
    let journal = input.journal.trim().to_owned();
    let guide = input.guide.clone();
    let folder = run.folder.clone();
    let walk_cancel = cancel.clone();
    let package = tokio::task::spawn_blocking(move || inventory(&folder, input, ext, &walk_cancel)).await.map_err(|_| READ_ERROR)??;
    cancelled(cancel)?;
    let work = evidence.join(format!(".submit-{}", random_token()));
    fs::create_dir_all(&work).await.map_err(|_| WRITE_ERROR)?;
    let made = async {
        let (files, words) = copy_and_check(&work, package, ext, data, cancel).await?;
        cancelled(cancel)?;
        let record = Submission { n, journal, guide, files, at: now_ms_u64() };
        let folder = record.folder(evidence);
        fs::create_dir_all(folder.parent().unwrap()).await.map_err(|_| WRITE_ERROR)?;
        let reply = format!("투고 후보 폴더: {} · 파일 {}개 · PDF {words}단어", folder.display(), record.files.len());
        Ok(Completed { update: Update::Submit(record, Staging { work: work.clone(), folder }), reply: Ok(reply) })
    }.await;
    if made.is_err() { let _ = fs::remove_dir_all(work).await; }
    made
}

fn cell(text: &str) -> String {
    const MAX: usize = 2_000;
    let mut result = String::new();
    let mut count = 0;
    for ch in text.chars() {
        let escaped = match ch {
            '&' => "&amp;", '<' => "&lt;", '>' => "&gt;", '|' => "&#124;", '\\' => "&#92;",
            '`' => "&#96;", '*' => "&#42;", '_' => "&#95;", '[' => "&#91;", ']' => "&#93;",
            c if c.is_control() || c.is_whitespace() => " ",
            _ => "",
        };
        let width = escaped.len().max(1);
        if count + width > MAX { break; }
        if escaped.is_empty() { result.push(ch); } else { result.push_str(escaped); }
        count += width;
    }
    result
}

/// Readable time for the claims table (UTC: the table is written without the app's time zone).
fn utc_time(ms: u64) -> String {
    let secs = ms / 1000;
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC", rest / 3600, rest % 3600 / 60, rest % 60)
}

fn row_cells(row: &Row, criteria: &[Criteria]) -> Vec<String> {
    let kind = match row.kind { Kind::Criteria => "criteria", Kind::Result => "result", Kind::Quote => "quote", Kind::Guide => "guide" };
    let (source, quote) = row.citation();
    let mut columns = vec![row.id.clone(), kind.into(), row.sentence.clone(), source.into(), quote.into()];
    let criteria = (row.kind == Kind::Criteria).then(|| criteria.iter().find(|c| row.criteria.as_ref() == Some(&c.id))).flatten();
    let reported = criteria.map(|c| format!("{}: {}", c.reported_quote.source, c.reported_quote.text)).unwrap_or_default();
    let check = row.check.as_ref().map_or_else(|| "검사 없음".into(), |c| {
        format!("정상: {} · 시각: {} · 오류: {} · 값: {}", c.ok, utc_time(c.at), c.error.as_deref().unwrap_or("없음"), json!(c.values))
    });
    columns.extend([reported, row.command.clone().unwrap_or_default(),
        row.inputs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "), check]);
    let judgment = criteria.and_then(|c| c.judgment.as_ref()).map(|j| {
        format!("통과: {} · 잠정: {} · 검토 없음: {} · 시각: {} · 값: {}", j.pass, j.provisional, j.review_missing, utc_time(j.at), json!(j.values))
    }).unwrap_or_else(|| if criteria.is_some() { "판정 없음".into() } else { String::new() });
    let reviews = criteria.map(|c| c.reviews.iter().map(Review::summary).collect::<Vec<_>>().join(" · ")).unwrap_or_default();
    let data = criteria.map(|c| {
        let mut reasons = c.already_used.join(", ");
        if c.new_during_run {
            if !reasons.is_empty() { reasons.push_str(" · "); }
            reasons.push_str("이번 실행 중 생긴 자료");
        }
        reasons
    }).unwrap_or_default();
    columns.extend([judgment, reviews, data]);
    columns
}

fn claims_table(run: &PaperRun, end: End, provisional: bool) -> String {
    let mut md = format!("# {}{}\n", end.notice(), if provisional { " (잠정)" } else { "" });
    for (deleted, title) in [(false, "주장-근거 표"), (true, "지운 행")] {
        let _ = write!(md, "\n## {title}\n\n| ID | 종류 | 주장 (에이전트의 말) | 원문 ID | 인용구 | 보고 수치 인용구 | 명령 | 입력 파일 | 서버 마지막 검사 | 판정 | 자료 흐름 검토 | 보류 자료 기록 |");
        if deleted { md.push_str(" 삭제 시각 |"); }
        md.push('\n');
        for _ in 0..12 + usize::from(deleted) { md.push_str("| --- "); }
        md.push_str("|\n");
        for row in run.claims.iter().filter(|r| r.deleted == deleted) {
            let mut values = row_cells(row, &run.criteria);
            if deleted { values.push(row.deleted_at.map(utc_time).unwrap_or_default()); }
            for value in values { let _ = write!(md, "| {} ", cell(&value)); }
            md.push_str("|\n");
        }
    }
    md
}

pub(crate) async fn write_claims_table(run: &PaperRun, evidence: &Path, end: End, provisional: bool) -> std::io::Result<()> {
    fs::create_dir_all(evidence).await?;
    fs::write(evidence.join("claims-table.md"), claims_table(run, end, provisional)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editable_manuscript_signatures() {
        assert!(check_manuscript("docx", b"PK\x03\x04...word/document.xml").is_ok());
        assert!(check_manuscript("docx", b"junk...word/document.xml").is_err());
        assert!(check_manuscript("docx", b"PK\x03\x04...word/styles.xml").is_err());
        assert!(check_manuscript("tex", br"\documentclass{article}\begin{document}\end{document}").is_ok());
        assert!(check_manuscript("tex", br"\documentclass{article}\end{document}").is_err());
        assert!(check_manuscript("tex", b"\xff\\begin{document}").is_err());
    }

    #[test]
    fn pdf_signature_and_word_threshold() {
        assert!(check_pdf_signature(b"%PDF-1.4").is_ok());
        for bytes in [b"%PDF".as_slice(), b"garbage%PDF-1.4"] {
            assert!(check_pdf_signature(bytes).is_err());
        }
        assert_eq!(pdf_words(&"단어\t".repeat(300)), Ok(300));
        assert!(pdf_words(&"word\n".repeat(299)).unwrap_err().contains("299단어"));
    }

    #[tokio::test]
    async fn end_gate_rechecks_the_registered_guide_source() {
        let mut run = crate::paperrun::tests::run(1.0);
        let evidence = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target").join(format!("paper-guide-{}", random_token()));
        let quote = "Include a caption below every separately numbered figure.";
        for id in ["s1", "s2"] {
            let source = evidence.join("sources").join(id);
            fs::create_dir_all(&source).await.unwrap();
            fs::write(source.join("text.txt"), quote).await.unwrap();
            run.sources.push(Source { id: id.into(), input: id.into(), via: "user-saved".into(), ok: true, status: 200,
                final_url: String::new(), content_type: "text/plain".into(), words: 9, body_sha256: digest(quote.as_bytes()),
                text_sha256: digest(quote.as_bytes()), fetched_at: 1, saved_at: None, attempts: Vec::new() });
            let mut row = Row::new(Kind::Guide, "Figure requirements".into());
            row.source = Some(id.into());
            row.quote = Some(quote.into());
            row.check = Some(Check::new(true, None));
            add_row(&mut run, row);
        }
        run.submission = Some(Submission { n: 1, journal: "Journal".into(), guide: "s1".into(), files: BTreeMap::new(), at: 2 });
        let (_send, cancel) = watch::channel(false);
        let verified = success_gate(&run, &evidence, &cancel).await.unwrap();
        fs::write(evidence.join("sources/s1/text.txt"), "changed").await.unwrap();
        let changed = success_gate(&run, &evidence, &cancel).await.unwrap();
        run.claims[0].deleted = true;
        let deleted = success_gate(&run, &evidence, &cancel).await.unwrap();
        fs::remove_dir_all(evidence).await.unwrap();
        let guide_issues = |issues: &[String]| issues.iter().filter(|s| s.as_str() == "투고 지침 미확인").count();
        assert_eq!(guide_issues(&verified), 0);
        assert_eq!(guide_issues(&changed), 1);
        assert!(changed.contains(&"인용구 대조 실패 1행".into()));
        assert_eq!(guide_issues(&deleted), 1);
        assert!(!deleted.iter().any(|s| s.starts_with("인용구 대조 실패")));
    }

    #[test]
    fn claim_table_labels_caps_and_orders_rows() {
        let mut run = crate::paperrun::tests::run(1.0);
        let criteria: Criteria = serde_json::from_value(json!({
            "id": "q1", "status": "judged", "question": "question", "claim": "claim",
            "limitQuote": { "source": "s1", "text": "Limit quote" },
            "reportedQuote": { "source": "s2", "text": "Number quote" },
            "holdout": { "name": "data", "path": "data.csv", "hash": "abc", "files": 1, "bytes": 10 },
            "command": "measure", "scripts": [], "scriptHashes": {}, "pass": [], "minutes": 1,
            "lockedAt": 1, "alreadyUsed": ["이전에 사용"], "newDuringRun": true, "attempts": [],
            "judgment": { "at": 2, "values": {"score": 1}, "pass": true, "output": "judge.txt",
                "scriptHashes": {}, "provisional": true, "reviewMissing": true },
            "reviews": [{ "at": 2, "model": "fixture-model", "verdict": "clean", "why": "model text", "scriptHashes": {} }]
        })).unwrap();
        run.criteria.push(criteria);
        let mut locked = Row::new(Kind::Criteria, "에이전트 | 문장".into());
        locked.criteria = Some("q1".into());
        locked.source = Some("s1".into());
        locked.quote = Some("Limit quote".into());
        locked.check = Some(Check::new(true, None));
        add_row(&mut run, locked);
        let mut deleted = Row::new(Kind::Result, format!("{}beyond", "가".repeat(2_001)));
        deleted.deleted = true;
        deleted.deleted_at = Some(12345);
        deleted.command = Some("run-script".into());
        deleted.inputs.push("input.csv".into());
        deleted.check = Some(Check::new(false, Some("last error".into())));
        add_row(&mut run, deleted);
        let mut guide = Row::new(Kind::Guide, "guide sentence".into());
        guide.source = Some("s3".into());
        guide.quote = Some("Guide quote".into());
        add_row(&mut run, guide);
        let table = claims_table(&run, End::Success, true);
        assert!(table.starts_with("# 🔬 자동 연구 끝: 성공 (잠정)\n"));
        let (live, deleted) = table.split_once("## 지운 행").unwrap();
        assert!(live.find("| c1 |").unwrap() < live.find("| c3 |").unwrap());
        assert!(!live.contains("| c2 |") && deleted.contains("| c2 |"));
        for text in ["주장 (에이전트의 말)", "에이전트 &#124; 문장", "s1 | Limit quote", "s2: Number quote", "s3 | Guide quote",
            "통과: true", "잠정: true", "검토 없음: true", r#"{"score":1.0}"#, "fixture-model", "이전에 사용", "이번 실행 중 생긴 자료"] {
            assert!(live.contains(text), "{text}: {live}");
        }
        for text in ["삭제 시각", "1970-01-01 00:00:12 UTC", "run-script", "input.csv", "last error", "정상: false"] {
            assert!(deleted.contains(text), "{text}");
        }
        assert!(deleted.contains(&format!("| {} |", "가".repeat(2_000))));
        assert_eq!(utc_time(1_797_153_838_955), "2026-12-13 09:23:58 UTC");
        assert!(!deleted.contains("beyond") && !live.contains("model text"));
        assert!(cell(&"&".repeat(2_001)).chars().count() <= 2_000);
    }
}
