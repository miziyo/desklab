//! Opening files the session talked about: `GET /file/{session}?p=PATH`.
//!
//! Without `raw` the answer is JSON for the page's file viewer: name, size, time, a kind
//! (md, table, code, text, notebook, image, pdf, media, sheet, binary) and, for text kinds,
//! the text (first 2 MB) or, for spreadsheets, the first rows of each sheet.
//! With `raw=1` the file itself is sent (`dl=1`: as a download).
//!
//! Same safety rules as pictures (`/fileimg`): never labdesk's or OMP's folders, never key
//! files, and only a file whose name appears in the session's record (agent answers, tools,
//! file changes, the user's uploads) or in a file opened that way (`from`).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{ConnectInfo, Path as UrlPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AppState, absolute_path, authorized, header_str, inside, known_host, normalize_path, protected_dirs};

/// Text shown in the viewer: at most this much of a file.
pub const VIEW_TEXT_MAX: u64 = 2 << 20;
/// A notebook is read whole (its pictures are inside), up to this size.
pub const NOTEBOOK_MAX: u64 = 20 << 20;
/// Spreadsheets larger than this are not opened as tables (download only).
pub const SHEET_MAX: u64 = 30 << 20;
/// Rows and columns of each sheet sent to the viewer.
pub const SHEET_ROWS: usize = 1000;
pub const SHEET_COLS: usize = 60;
pub const SHEET_COUNT: usize = 12;
/// Largest file sent as is (it is streamed).
pub const RAW_MAX: u64 = 2 << 30;

#[derive(Deserialize)]
pub struct FileQuery {
    p: String,
    #[serde(default)]
    raw: Option<u8>,
    #[serde(default)]
    dl: Option<u8>,
    /// The viewer's open file, for a link inside it (relative to it, and allowed by it).
    #[serde(default)]
    from: Option<String>,
    /// Item 52: run an HTML file as a page, in a sandbox with no network (step 3 of the
    /// explanation ladder).
    #[serde(default)]
    page: Option<u8>,
    /// Item 62: a PowerPoint file's slides: "info" (elements, JSON) or "pdf" (the look).
    #[serde(default)]
    slides: Option<String>,
}

/// An HTML page from the PC runs in a sandbox: an opaque origin (no labdesk cookies, no labdesk
/// API), inline scripts and styles only, no network at all.
pub const PAGE_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; form-action 'none'; base-uri 'none'; sandbox allow-scripts";

pub fn is_page(name: &str) -> bool {
    matches!(ext_of(name).as_str(), "html" | "htm")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Md,
    Table,
    Code,
    Text,
    Notebook,
    Image,
    Pdf,
    Media,
    Sheet,
    /// Item 62: PowerPoint, shown as slides.
    Slides,
    Binary,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Md => "md",
            Kind::Table => "table",
            Kind::Code => "code",
            Kind::Text => "text",
            Kind::Notebook => "notebook",
            Kind::Image => "image",
            Kind::Pdf => "pdf",
            Kind::Media => "media",
            Kind::Sheet => "sheet",
            Kind::Slides => "slides",
            Kind::Binary => "binary",
        }
    }
    fn is_text(self) -> bool {
        matches!(self, Kind::Md | Kind::Table | Kind::Code | Kind::Text | Kind::Notebook)
    }
}

fn ext_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// The kind of a file by its extension. `None`: unknown, decided by looking at the bytes.
pub fn kind_by_ext(name: &str) -> Option<Kind> {
    Some(match ext_of(name).as_str() {
        "md" | "markdown" => Kind::Md,
        "csv" | "tsv" => Kind::Table,
        "ipynb" => Kind::Notebook,
        "py" | "pyw" | "m" | "rs" | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "c" | "cc" | "cpp" | "cxx" | "h" | "hpp" | "cs"
        | "java" | "kt" | "go" | "rb" | "php" | "swift" | "sh" | "bash" | "zsh" | "ps1" | "psm1" | "bat" | "cmd" | "r" | "jl"
        | "lua" | "pl" | "tex" | "bib" | "sty" | "cls" | "html" | "htm" | "css" | "scss" | "sql" | "vue" | "svelte" | "dart"
        | "scala" | "f" | "f90" | "asm" | "v" | "vhd" | "mat_txt" | "gp" | "plt" | "do" | "sas" | "ino" | "proto" => Kind::Code,
        "txt" | "log" | "json" | "jsonl" | "ndjson" | "yaml" | "yml" | "toml" | "ini" | "cfg" | "conf" | "xml" | "rst" | "properties"
        | "out" | "err" | "dat" | "srt" | "vtt" => Kind::Text,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" => Kind::Image,
        "pdf" => Kind::Pdf,
        "mp3" | "wav" | "ogg" | "oga" | "m4a" | "flac" | "aac" | "opus" | "mp4" | "webm" | "mov" | "m4v" => Kind::Media,
        "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" => Kind::Sheet,
        "pptx" | "ppt" | "odp" => Kind::Slides,
        "docx" | "doc" | "hwp" | "hwpx" | "zip" | "7z" | "gz" | "tar" | "mat" | "h5" | "hdf5" | "npy" | "npz"
        | "pkl" | "pt" | "pth" | "onnx" | "exe" | "dll" | "bin" | "slx" | "mlx" | "fig" | "parquet" | "feather" | "db" | "sqlite"
        | "step" | "stp" | "stl" | "3mf" | "dxf" | "glb" => Kind::Binary,
        _ => return None,
    })
}

/// The `Content-Type` of a file sent as is.
pub fn raw_mime(name: &str, kind: Kind) -> &'static str {
    match ext_of(name).as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "pdf" => "application/pdf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "m4a" | "aac" => "audio/mp4",
        "flac" => "audio/flac",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        // Never let a browser draw an HTML file from the PC: it would run with labdesk's address.
        _ if kind.is_text() => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Key and secret files are never opened, whatever the agent said.
pub fn secret_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == ".env"
        || n.starts_with(".env.")
        || n.starts_with("id_rsa")
        || n.starts_with("id_ed25519")
        || n.starts_with("id_ecdsa")
        || n.starts_with("id_dsa")
        || n == ".npmrc"
        || n == ".pypirc"
        || n == ".netrc"
        || n == "credentials"
        || n == "credentials.json"
        || n == "push.json"
        || [".pem", ".key", ".pfx", ".p12", ".jks", ".keystore", ".kdbx", ".ppk", ".gpg", ".asc"].iter().any(|e| n.ends_with(e))
}

/// Text from bytes: UTF-8 (BOM removed), UTF-16 with a BOM, or Korean Windows text (EUC-KR/CP949).
/// `cut`: the bytes are the start of a longer file (a broken last character is dropped).
pub fn decode_text(bytes: &[u8], cut: bool) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return encoding_rs::UTF_16LE.decode_with_bom_removal(bytes).0.into_owned();
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return encoding_rs::UTF_16BE.decode_with_bom_removal(bytes).0.into_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(t) => return t.to_owned(),
        Err(e) if cut && e.error_len().is_none() => return String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned(),
        Err(_) => {}
    }
    let (text, _, bad) = encoding_rs::EUC_KR.decode(bytes);
    if !bad {
        return text.into_owned();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Bytes that look like text: no NUL byte, and readable as UTF-8 or Korean text.
pub fn looks_like_text(bytes: &[u8]) -> bool {
    if bytes.contains(&0) {
        return false;
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(e) if e.error_len().is_none() => true,
        Err(_) => !encoding_rs::EUC_KR.decode_without_bom_handling_and_without_replacement(bytes).is_none(),
    }
}

/// An Excel date number as `YYYY-MM-DD` or `YYYY-MM-DD HH:MM[:SS]` (1900 date system).
pub fn excel_date(v: f64) -> String {
    if !(0.0..2_958_466.0).contains(&v) {
        return v.to_string();
    }
    let days = v.floor() as i64;
    let secs = ((v - v.floor()) * 86_400.0).round() as i64;
    // Day 0 is 1899-12-30 in this system (it counts the false 1900-02-29).
    let (y, m, d) = civil_from_days(days - 25_569);
    let date = format!("{y:04}-{m:02}-{d:02}");
    if secs == 0 {
        return date;
    }
    let (h, mi, s) = (secs / 3600 % 24, secs / 60 % 60, secs % 60);
    if s == 0 { format!("{date} {h:02}:{mi:02}") } else { format!("{date} {h:02}:{mi:02}:{s:02}") }
}

/// Days since 1970-01-01 to a calendar date (Howard Hinnant's method).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn cell_text(c: &calamine::Data) -> String {
    use calamine::Data;
    match c {
        Data::DateTime(d) if d.is_datetime() => excel_date(d.as_f64()),
        Data::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", *f as i64),
        other => other.to_string(),
    }
}

/// The first rows of each sheet of a spreadsheet.
pub fn read_sheets(path: &Path) -> Result<Vec<Value>, String> {
    use calamine::Reader;
    let mut book = calamine::open_workbook_auto(path).map_err(|e| format!("표 파일을 읽지 못했습니다: {e}"))?;
    let names = book.sheet_names();
    let mut out = Vec::new();
    for name in names.iter().take(SHEET_COUNT) {
        let Ok(range) = book.worksheet_range(name) else { continue };
        let (height, width) = range.get_size();
        let rows: Vec<Vec<String>> = range.rows().take(SHEET_ROWS).map(|r| r.iter().take(SHEET_COLS).map(cell_text).collect()).collect();
        out.push(json!({ "name": name, "rows": rows, "height": height, "width": width }));
    }
    if out.is_empty() {
        return Err("읽을 수 있는 시트가 없습니다".into());
    }
    if names.len() > SHEET_COUNT {
        out.push(json!({ "name": format!("… 외 {}개 시트", names.len() - SHEET_COUNT), "rows": [], "height": 0, "width": 0 }));
    }
    Ok(out)
}

/// `..` and `.` removed without touching the disk.
fn clean_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Path text with `/` and lower case, for comparing.
fn key_text(p: &str) -> String {
    p.replace('\\', "/").trim_start_matches("./").to_lowercase()
}

fn fail(code: StatusCode, why: &str) -> Response {
    (code, axum::Json(json!({ "error": why }))).into_response()
}

/// Where `raw` is: absolute, under `base` (the opening file's folder) or the session folder, or
/// a file this session changed with the same ending (an agent often writes only the name).
async fn locate(state: &AppState, session: &str, cwd: &Path, base: Option<&Path>, raw: &str) -> Option<PathBuf> {
    let direct = absolute_path(cwd, raw);
    if direct.is_absolute() && Path::new(raw).is_absolute() {
        return Some(clean_path(&direct));
    }
    if let Some(b) = base {
        let p = clean_path(&b.join(raw));
        if p.is_file() {
            return Some(p);
        }
    }
    let p = clean_path(&direct);
    if p.exists() {
        return Some(p);
    }
    let want = key_text(raw);
    let ends = |k: &str| k == want || k.ends_with(&format!("/{want}"));
    // Files the agent's tools read or wrote, newest first (agents often work outside the
    // session folder with absolute paths and then give only the name).
    let name = want.rsplit('/').next().unwrap_or(&want).to_owned();
    let like = format!("%{}%", name.replace('%', "").replace('_', "%"));
    let tools = state.store.events_of_kinds(session, &["tool_call", "tool_update"], &["tool_call", "tool_update"], &like, 300).await.unwrap_or_default();
    for e in tools.iter().rev() {
        for p in tool_paths(&e.body) {
            if ends(&key_text(&p)) {
                let p = clean_path(&absolute_path(cwd, &p));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    let changes = state.store.events_of_kinds(session, &["file_changes"], &[], "", 3000).await.unwrap_or_default();
    for e in changes.iter().rev() {
        let Some(files) = e.body.get("files").and_then(|f| f.as_array()) else { continue };
        for f in files {
            let Some(path) = f.get("path").and_then(|p| p.as_str()) else { continue };
            if ends(&key_text(path)) && f.get("status").and_then(|s| s.as_str()) != Some("D") {
                let p = clean_path(&cwd.join(path));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    // A file a script made (no tool names it): look in the folders the agent's tools worked in,
    // and one level up, newest first.
    let recent = state.store.events_of_kinds(session, &["tool_call"], &[], "", 600).await.unwrap_or_default();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for e in recent.iter().rev() {
        for t in tool_paths(&e.body) {
            let Some(dir) = clean_path(&absolute_path(cwd, &t)).parent().map(Path::to_path_buf) else { continue };
            for d in [Some(dir.clone()), dir.parent().map(Path::to_path_buf)].into_iter().flatten() {
                if !dirs.contains(&d) && dirs.len() < 60 {
                    dirs.push(d);
                }
            }
        }
    }
    for d in &dirs {
        let q = clean_path(&d.join(raw));
        if q.is_file() {
            return Some(q);
        }
    }
    Some(p)
}

/// File paths in a tool call or update: its locations and the usual path fields of its input.
fn tool_paths(body: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(locs) = body.get("locations").and_then(|l| l.as_array()) {
        out.extend(locs.iter().filter_map(|l| l.get("path").and_then(|p| p.as_str()).map(str::to_owned)));
    }
    if let Some(input) = body.get("rawInput") {
        for key in ["path", "file_path", "filePath", "notebook_path", "target"] {
            if let Some(p) = input.get(key).and_then(|p| p.as_str()) {
                out.push(p.to_owned());
            }
        }
    }
    out
}

/// Whether the session's record names this file.
async fn mentioned(state: &AppState, session: &str, name: &str) -> bool {
    let like = format!("%{}%", name.replace('%', "").replace('_', "%"));
    let kinds = ["assistant", "tool_call", "tool_update", "user", "file_changes"];
    state.store.events_of_kinds(session, &kinds, &kinds, &like, 1).await.is_ok_and(|e| !e.is_empty())
}

/// The session's goal journal (`labdesk-journal.md` in its goal folder) opens even when the
/// conversation never named it: the goal panel links to it (plan 4-40 stage 2).
async fn goal_journal(state: &AppState, session: &str, cwd: &Path, full: &Path) -> bool {
    if full.file_name().is_none_or(|n| n != super::goaljournal::FILE) {
        return false;
    }
    let Ok(Some(row)) = state.store.get_session(session).await else { return false };
    let dir = row
        .options
        .as_deref()
        .and_then(|o| serde_json::from_str::<Value>(o).ok())
        .and_then(|v| v.get("goal")?.get("dir")?.as_str().map(str::to_owned));
    let Some(dir) = dir.filter(|d| !d.trim().is_empty()) else { return false };
    let want = Path::new(&dir).join(super::goaljournal::FILE);
    normalize_path(cwd, &want.to_string_lossy()) == normalize_path(cwd, &full.to_string_lossy())
}

/// A path checked against the rules. Err: (status, reason for the page).
async fn checked_path(state: &AppState, session: &str, cwd: &Path, raw: &str, from: Option<&Path>) -> Result<PathBuf, (StatusCode, String)> {
    let raw = raw.trim().trim_matches('"').trim_matches('<').trim_matches('>');
    let raw = raw.strip_prefix("file:///").unwrap_or(raw);
    if raw.is_empty() || raw.contains("://") {
        return Err((StatusCode::NOT_FOUND, "PC 파일 경로가 아닙니다".into()));
    }
    let base = from.and_then(Path::parent);
    let Some(full) = locate(state, session, cwd, base, raw).await else { return Err((StatusCode::NOT_FOUND, "파일이 없습니다".into())) };
    let Some(name) = full.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return Err((StatusCode::NOT_FOUND, "파일 이름이 없습니다".into()));
    };
    if secret_name(&name) {
        return Err((StatusCode::FORBIDDEN, "열쇠나 비밀 파일이라 열지 않습니다".into()));
    }
    let protected = protected_dirs(state);
    let blocked = |p: &Path| {
        let key = normalize_path(cwd, &p.to_string_lossy());
        protected.iter().any(|d| inside(&key, d))
    };
    if blocked(&full) {
        return Err((StatusCode::FORBIDDEN, "labdesk나 OMP 설정 폴더라 열지 않습니다".into()));
    }
    // A link or junction must not lead into those folders either.
    if let Ok(real) = std::fs::canonicalize(&full)
        && blocked(&super::strip_verbatim(real))
    {
        return Err((StatusCode::FORBIDDEN, "labdesk나 OMP 설정 폴더라 열지 않습니다".into()));
    }
    let allowed = mentioned(state, session, &name).await
        || goal_journal(state, session, cwd, &full).await
        || match from {
            Some(f) => read_head(f, VIEW_TEXT_MAX).is_some_and(|b| decode_text(&b, true).contains(name.as_str())),
            None => false,
        };
    if !allowed {
        return Err((StatusCode::FORBIDDEN, "이 세션의 기록에 나온 파일이 아닙니다".into()));
    }
    match std::fs::metadata(&full) {
        Ok(m) if m.is_file() => Ok(full),
        Ok(_) => Err((StatusCode::NOT_FOUND, "파일이 아니라 폴더입니다".into())),
        Err(_) => Err((StatusCode::NOT_FOUND, "파일이 없습니다".into())),
    }
}

/// The first `max` bytes of a file.
fn read_head(path: &Path, max: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    f.take(max).read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn mtime_ms(m: &std::fs::Metadata) -> u64 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// The viewer's answer for a checked file.
pub fn view_json(path: &Path) -> Value {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let meta = std::fs::metadata(path).ok();
    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let mut out = json!({
        "name": name,
        "path": path.to_string_lossy(),
        "dir": path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        "size": size,
        "mtime": meta.as_ref().map(mtime_ms).unwrap_or(0),
    });
    let kind = match kind_by_ext(&name) {
        Some(k) => k,
        None => match read_head(path, 8192) {
            Some(b) if looks_like_text(&b) => Kind::Text,
            _ => Kind::Binary,
        },
    };
    out["kind"] = json!(kind.name());
    match kind {
        Kind::Notebook if size > NOTEBOOK_MAX => {
            out["kind"] = json!("binary");
            out["note"] = json!(format!("노트북이 {} MB보다 커서 내용을 보여 주지 않습니다", NOTEBOOK_MAX >> 20));
        }
        k if k.is_text() => {
            let max = if k == Kind::Notebook { NOTEBOOK_MAX } else { VIEW_TEXT_MAX };
            let cut = size > max;
            match read_head(path, max) {
                Some(b) => {
                    out["text"] = json!(decode_text(&b, cut));
                    out["truncated"] = json!(cut);
                }
                None => out["error"] = json!("파일을 읽지 못했습니다"),
            }
        }
        Kind::Sheet if size > SHEET_MAX => {
            out["note"] = json!(format!("표 파일이 {} MB보다 커서 표로 보여 주지 않습니다", SHEET_MAX >> 20));
        }
        Kind::Sheet => match read_sheets(path) {
            Ok(s) => out["sheets"] = json!(s),
            Err(e) => out["note"] = json!(e),
        },
        _ => {}
    }
    out
}

/// Item 62: the slides of a checked PowerPoint file: its elements, or its PDF look.
async fn slides_answer(state: &Arc<AppState>, path: &Path, what: &str) -> Response {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if kind_by_ext(&name) != Some(Kind::Slides) {
        return fail(StatusCode::BAD_REQUEST, "PowerPoint 파일이 아닙니다");
    }
    if std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) > super::slides::SLIDES_MAX {
        return fail(StatusCode::PAYLOAD_TOO_LARGE, "PowerPoint 파일이 너무 커서 슬라이드로 보여 주지 않습니다 (200 MB까지)");
    }
    match what {
        "info" => {
            let p = path.to_path_buf();
            let meta = std::fs::metadata(path);
            let mtime = meta.as_ref().map(mtime_ms).unwrap_or(0);
            let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let read = if ext_of(&name) == "pptx" {
                tokio::task::spawn_blocking(move || super::slides::read(&p)).await.unwrap_or_else(|_| Err("파일을 읽지 못했습니다".into()))
            } else {
                // .ppt and .odp: shown, but no elements to pick.
                Ok(json!({ "slides": [], "noElements": true }))
            };
            let mut v = match read {
                Ok(v) => v,
                Err(e) => json!({ "error": e }),
            };
            v["mtime"] = json!(mtime);
            v["size"] = json!(size);
            v["renderer"] = json!(super::slides::soffice().is_some());
            let mut resp = axum::Json(v).into_response();
            resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp
        }
        "pdf" => match super::slides::pdf(state, path).await {
            Ok(pdf) => {
                let mut resp = super::film::serve_file(&pdf, None).await;
                let h = resp.headers_mut();
                h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/pdf"));
                h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
                h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
                resp
            }
            Err(e) => fail(StatusCode::SERVICE_UNAVAILABLE, &e),
        },
        _ => fail(StatusCode::BAD_REQUEST, "slides는 info나 pdf입니다"),
    }
}

/// `GET /file/{session}?p=PATH[&raw=1[&dl=1]][&from=PATH]`
pub async fn session_file(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    UrlPath(session): UrlPath<String>,
    Query(q): Query<FileQuery>,
    headers: HeaderMap,
) -> Response {
    if !known_host(&headers) || !authorized(&state, peer, &headers, None) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(Some(row)) = state.store.get_session(&session).await else { return fail(StatusCode::NOT_FOUND, "세션이 없습니다") };
    let cwd = PathBuf::from(&row.cwd);
    let from = match q.from.as_deref().filter(|f| !f.trim().is_empty()) {
        Some(f) => match checked_path(&state, &session, &cwd, f, None).await {
            Ok(p) => Some(p),
            Err((code, why)) => return fail(code, &why),
        },
        None => None,
    };
    let path = match checked_path(&state, &session, &cwd, &q.p, from.as_deref()).await {
        Ok(p) => p,
        Err((code, why)) => return fail(code, &why),
    };
    if let Some(what) = q.slides.as_deref() {
        return slides_answer(&state, &path, what).await;
    }
    if q.raw != Some(1) {
        let p = path.clone();
        return match tokio::task::spawn_blocking(move || view_json(&p)).await {
            Ok(v) => {
                let mut resp = axum::Json(v).into_response();
                resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                resp
            }
            Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "파일을 읽지 못했습니다"),
        };
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if size > RAW_MAX {
        return fail(StatusCode::PAYLOAD_TOO_LARGE, "파일이 너무 큽니다 (2 GB까지)");
    }
    let kind = kind_by_ext(&name).unwrap_or_else(|| match read_head(&path, 8192) {
        Some(b) if looks_like_text(&b) => Kind::Text,
        _ => Kind::Binary,
    });
    let mut resp = if size == 0 { Vec::<u8>::new().into_response() } else { super::film::serve_file(&path, header_str(&headers, "range")).await };
    let h = resp.headers_mut();
    let page = q.page == Some(1) && q.dl != Some(1) && is_page(&name);
    let mime = if page {
        "text/html; charset=utf-8"
    } else if q.dl == Some(1) && kind.is_text() {
        "application/octet-stream"
    } else {
        raw_mime(&name, kind)
    };
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    if page {
        h.insert("content-security-policy", HeaderValue::from_static(PAGE_CSP));
    } else if kind != Kind::Pdf || q.dl == Some(1) {
        // A PDF needs the browser's viewer, which a sandboxed page cannot use; it runs no page script.
        h.insert("content-security-policy", HeaderValue::from_static("default-src 'none'; img-src 'self' data:; media-src 'self'; style-src 'unsafe-inline'; sandbox"));
    }
    let disposition = if q.dl == Some(1) { "attachment" } else { "inline" };
    let encoded: String = name
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect();
    let ascii: String = name.chars().map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' { c } else { '_' }).collect();
    if let Ok(v) = HeaderValue::from_str(&format!("{disposition}; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_by_extension() {
        assert_eq!(kind_by_ext("RESULT_a.md"), Some(Kind::Md));
        assert_eq!(kind_by_ext("data.CSV"), Some(Kind::Table));
        assert_eq!(kind_by_ext("fit.py"), Some(Kind::Code));
        assert_eq!(kind_by_ext("a.ipynb"), Some(Kind::Notebook));
        assert_eq!(kind_by_ext("x.xlsx"), Some(Kind::Sheet));
        assert_eq!(kind_by_ext("x.docx"), Some(Kind::Binary));
        assert_eq!(kind_by_ext("Makefile"), None);
        assert_eq!(kind_by_ext(".bashrc"), None);
        assert_eq!(raw_mime("page.html", Kind::Code), "text/plain; charset=utf-8");
        assert_eq!(raw_mime("a.pdf", Kind::Pdf), "application/pdf");
        assert!(is_page("demo.HTML") && is_page("a.htm") && !is_page("a.svg"));
        assert!(PAGE_CSP.contains("sandbox allow-scripts") && !PAGE_CSP.contains("allow-same-origin") && PAGE_CSP.contains("connect-src 'none'"));
    }

    #[test]
    fn secrets_are_refused() {
        for n in [".env", ".env.local", "id_rsa", "id_ed25519.pub", "server.pem", "a.KEY", "cert.pfx", "push.json"] {
            assert!(secret_name(n), "{n}");
        }
        for n in ["env.md", "keys.csv", "monkey.py", "RESULT.md"] {
            assert!(!secret_name(n), "{n}");
        }
    }

    #[test]
    fn text_is_decoded() {
        assert_eq!(decode_text("가나".as_bytes(), false), "가나");
        assert_eq!(decode_text(&[0xEF, 0xBB, 0xBF, b'a'], false), "a");
        // "한글" in EUC-KR (what Excel writes for a Korean CSV).
        assert_eq!(decode_text(&[0xC7, 0xD1, 0xB1, 0xDB], false), "한글");
        // A cut in the middle of a character drops the broken end.
        let b = "가나".as_bytes();
        assert_eq!(decode_text(&b[..4], true), "가");
        assert!(looks_like_text("abc,가".as_bytes()));
        assert!(!looks_like_text(&[0x50, 0x4B, 0x03, 0x04, 0x00]));
    }

    #[test]
    fn excel_dates() {
        assert_eq!(excel_date(45_000.0), "2023-03-15");
        assert_eq!(excel_date(45_000.5), "2023-03-15 12:00");
        assert_eq!(excel_date(1.0), "1899-12-31");
    }

    #[test]
    fn sheets_are_read() {
        let dir = std::env::temp_dir().join(format!("labdesk-sheet-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.xlsx");
        std::fs::write(&p, tiny_xlsx()).unwrap();
        let v = view_json(&p);
        assert_eq!(v["kind"], "sheet");
        let s = &v["sheets"][0];
        assert_eq!(s["name"], "Sheet1");
        assert_eq!(s["rows"][0][0], "이름");
        assert_eq!(s["rows"][1][1], "3");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The smallest xlsx: one sheet, A1 "이름", B1 "값", A2 "a", B2 3.
    pub fn tiny_xlsx() -> Vec<u8> {
        use std::io::Write;
        let mut buf = std::io::Cursor::new(Vec::new());
        let mut z = zip::ZipWriter::new(&mut buf);
        let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let files = [
            ("[Content_Types].xml", r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#),
            ("_rels/.rels", r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#),
            ("xl/workbook.xml", r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#),
            ("xl/_rels/workbook.xml.rels", r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#),
            ("xl/worksheets/sheet1.xml", r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>이름</t></is></c><c r="B1" t="inlineStr"><is><t>값</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>a</t></is></c><c r="B2"><v>3</v></c></row></sheetData></worksheet>"#),
        ];
        for (name, body) in files {
            z.start_file(name, o).unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap();
        buf.into_inner()
    }
}
