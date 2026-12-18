//! Research film: runs the screenplay model, the voice model and the renderer for a session.
//! The pure parts (prompt, checks, HTML) are in the `labdesk-film` crate.
//!
//! Tools live in `%USERPROFILE%\.labdesk\tools` (or `LABDESK_TOOLS`), outside
//! `AppData\Local`: the Microsoft Store Python cannot see `AppData\Local\labdesk`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::sync::watch;

use super::{AppState, Session, helper_answer};

/// Events read from a session for its screenplay.
const FILM_EVENT_WINDOW: usize = 20_000;
const TTS_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const RENDER_TIMEOUT: Duration = Duration::from_secs(40 * 60);
/// Output folder inside the session's project folder.
pub const FILMS_DIR: &str = "labdesk-films";

const HYPERFRAMES_JSON: &str = r#"{"paths":{"blocks":"compositions","components":"compositions/components","assets":"assets"},"media":{"autoProxy":true}}"#;

/// Paths of the programs and models a film needs.
#[derive(Clone, Debug)]
pub struct FilmTools {
    python: super::pyfind::Python,
    node: PathBuf,
    chrome: PathBuf,
    ffmpeg: PathBuf,
    model: PathBuf,
    tts_script: PathBuf,
    hyperframes: PathBuf,
    gsap: PathBuf,
}

pub fn tools_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("LABDESK_TOOLS") {
        return PathBuf::from(d);
    }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_default();
    PathBuf::from(home).join(".labdesk").join("tools")
}

pub(crate) fn which(name: &str) -> Option<PathBuf> {
    let exts: Vec<String> = if cfg!(windows) { vec![".exe".into(), ".cmd".into()] } else { vec![String::new()] };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .flat_map(|dir| exts.iter().map(move |e| dir.join(format!("{name}{e}"))))
        .find(|p| p.is_file())
}

fn chrome() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(var) {
            candidates.push(PathBuf::from(&base).join("Google").join("Chrome").join("Application").join("chrome.exe"));
            candidates.push(PathBuf::from(&base).join("Microsoft").join("Edge").join("Application").join("msedge.exe"));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Find every tool. Err lists what is missing, in Korean.
pub fn detect(data_dir: &Path) -> Result<FilmTools, Vec<String>> {
    let dir = tools_dir();
    let mut missing = Vec::new();
    let mut need = |p: PathBuf, what: &str| {
        if !p.exists() {
            missing.push(format!("{what} ({})", p.display()));
        }
        p
    };
    let model = need(dir.join("supertonic-3"), "음성 모델 Supertonic 3");
    need(model.join("onnx").join("vector_estimator.onnx"), "음성 모델 파일");
    let tts_script = need(dir.join("tts").join("labdesk_tts.py"), "음성 스크립트");
    let hyperframes = need(dir.join("hyperframes").join("node_modules").join("hyperframes").join("bin").join("hyperframes.mjs"), "HyperFrames");
    let gsap = need(dir.join("hyperframes").join("node_modules").join("gsap").join("dist").join("gsap.min.js"), "GSAP");
    let ffmpeg = need(dir.join("ffmpeg").join("bin").join(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" }), "FFmpeg");
    // Item 4-62 stage 2: the Python 3 found on this PC (or the one set in the settings).
    let python = super::pyfind::find(data_dir).unwrap_or_else(|e| {
        missing.push(format!("Python ({e})"));
        super::pyfind::Python { program: PathBuf::new(), args: vec![], shell: String::new(), version: String::new() }
    });
    let node = which("node").unwrap_or_else(|| {
        missing.push("Node.js (PATH에 node가 없음)".into());
        PathBuf::new()
    });
    let chrome = chrome().unwrap_or_else(|| {
        missing.push("Chrome 또는 Edge".into());
        PathBuf::new()
    });
    if missing.is_empty() {
        Ok(FilmTools { python, node, chrome, ffmpeg, model, tts_script, hyperframes, gsap })
    } else {
        Err(missing)
    }
}

/// Tool check result for the settings screen, refreshed at start and before each film.
pub fn availability(state: &AppState) -> Value {
    let running = state.film_job.lock().unwrap().as_ref().map(|j| j.session.to_string());
    match &*state.film_tools.lock().unwrap() {
        Ok(()) => json!({ "available": true, "running": running }),
        Err(missing) => json!({ "available": false, "missing": missing }),
    }
}

/// Item 4-62 stage 2: the film is an add-on. Without its tools the menu line, `/film` and the
/// agent's video tool are hidden, so a new install shows no warning about it.
pub fn available(state: &AppState) -> bool {
    state.film_tools.lock().unwrap().is_ok()
}

pub fn refresh(state: &AppState) -> Result<FilmTools, Vec<String>> {
    let found = detect(&state.data_dir);
    *state.film_tools.lock().unwrap() = found.as_ref().map(|_| ()).map_err(Clone::clone);
    found
}

/// The folder a session's films go to: its project folder, or the first project folder when
/// that is gone (imported Open-Science sessions).
pub fn film_root(state: &AppState, s: &Session) -> PathBuf {
    let base = if s.cwd.is_dir() { s.cwd.clone() } else { state.projects.first().cloned().unwrap_or_else(|| s.cwd.clone()) };
    base.join(FILMS_DIR)
}

pub fn valid_stamp(stamp: &str) -> bool {
    stamp.len() == 15 && stamp.bytes().enumerate().all(|(i, b)| if i == 8 { b == b'-' } else { b.is_ascii_digit() })
}

pub fn valid_film_file(name: &str) -> bool {
    matches!(name, "film-ko.mp4" | "film-en.mp4")
}

/// A running film job. Sending `true` stops it.
pub struct FilmJob {
    pub session: Arc<str>,
    pub cancel: watch::Sender<bool>,
}

fn status(state: &AppState, s: &Session, running: bool, text: &str) {
    state.broadcast_to(s, json!({ "type": "film_status", "session": &*s.id, "running": running, "text": text }));
}

/// Item 52: an explainer film about one topic (step 4 of the explanation ladder), in Korean with
/// the first voice. Err when one is running or tools are missing.
pub fn start_explainer(state: &Arc<AppState>, s: &Arc<Session>, topic: &str, points: &[String]) -> Result<(), String> {
    start_with(state, s, vec!["ko".into()], "F1".into(), Some((topic.to_owned(), points.to_vec())))
}

/// Start a film in the background. Err when one is running or tools are missing.
pub fn start(state: &Arc<AppState>, s: &Arc<Session>, langs: Vec<String>, voice: String) -> Result<(), String> {
    start_with(state, s, langs, voice, None)
}

fn start_with(state: &Arc<AppState>, s: &Arc<Session>, langs: Vec<String>, voice: String, focus: Option<(String, Vec<String>)>) -> Result<(), String> {
    let tools = refresh(state).map_err(|m| format!("리서치 필름에 필요한 것이 없습니다: {}", m.join(", ")))?;
    let langs: Vec<String> = labdesk_film::LANGS.iter().filter(|l| langs.iter().any(|x| x == *l)).map(|l| l.to_string()).collect();
    if langs.is_empty() {
        return Err("언어를 고르세요".into());
    }
    if !matches!(voice.as_str(), "F1" | "F2" | "F3" | "F4" | "F5" | "M1" | "M2" | "M3" | "M4" | "M5") {
        return Err("알 수 없는 목소리".into());
    }
    let (tx, rx) = watch::channel(false);
    {
        let mut job = state.film_job.lock().unwrap();
        if job.is_some() {
            return Err("다른 리서치 필름을 만드는 중입니다. 끝난 뒤 다시 하세요.".into());
        }
        *job = Some(FilmJob { session: s.id.clone(), cancel: tx });
    }
    let (state, s) = (state.clone(), s.clone());
    tokio::spawn(async move {
        status(&state, &s, true, if focus.is_some() { "🎬 설명 영상 대본을 쓰는 중…" } else { "🎬 대본을 쓰는 중…" });
        let result = make(&state, &s, &tools, &langs, &voice, rx, focus.as_ref()).await;
        *state.film_job.lock().unwrap() = None;
        match result {
            Ok(body) => {
                status(&state, &s, false, "");
                let _ = state.store_event(&s, "film", None, body).await;
            }
            Err(e) => {
                status(&state, &s, false, "");
                let _ = state.store_event(&s, "system", None, json!({ "text": format!("🎬 리서치 필름을 만들지 못했습니다: {e:#}"), "source": "film" })).await;
            }
        }
        super::restart_if_idle(&state).await;
    });
    Ok(())
}

/// Stop the running film, if any. Returns whether one was running.
pub fn cancel(state: &AppState) -> bool {
    match state.film_job.lock().unwrap().as_ref() {
        Some(job) => {
            let _ = job.cancel.send(true);
            true
        }
        None => false,
    }
}

async fn make(state: &Arc<AppState>, s: &Arc<Session>, tools: &FilmTools, langs: &[String], voice: &str, cancel: watch::Receiver<bool>, focus: Option<&(String, Vec<String>)>) -> Result<Value> {
    // 1. Screenplay
    let (events, _) = state.store.recent(&s.id, FILM_EVENT_WINDOW).await?;
    let (transcript, images) = labdesk_film::transcript(&events, labdesk_film::TRANSCRIPT_CHARS);
    if transcript.trim().is_empty() {
        return Err(anyhow!("세션에 대화가 없습니다"));
    }
    let lang_refs: Vec<&str> = langs.iter().map(String::as_str).collect();
    let row = state.store.get_session(&s.id).await?.ok_or_else(|| anyhow!("세션이 없습니다"))?;
    // The script is side work: the side-work model when one is set.
    let model = state.helper_default().or_else(|| state.helper_model(row.model));
    let prompt = match focus {
        Some((topic, points)) => labdesk_film::explainer_prompt(topic, points, &transcript, &images, &lang_refs),
        None => labdesk_film::prompt(&transcript, &images, &lang_refs),
    };
    let mut answer = helper_answer(state, "film", Some(&s.id), model.as_deref(), &prompt).await?;
    let play = match labdesk_film::parse(&answer, &lang_refs, &images) {
        Ok(p) => p,
        Err(why) => {
            // One retry with the reason.
            tracing::info!("film: screenplay refused ({why}); asking again");
            stop_if_cancelled(&cancel)?;
            let again = format!("{prompt}\n\nYour previous answer was refused: {why}\nAnswer again with ONE corrected JSON object only.");
            answer = helper_answer(state, "film", Some(&s.id), model.as_deref(), &again).await?;
            labdesk_film::parse(&answer, &lang_refs, &images).map_err(|e| anyhow!("대본 형식이 맞지 않습니다: {e}"))?
        }
    };
    stop_if_cancelled(&cancel)?;

    // 2. Project folders, one per language
    let stamp = state.store.local_stamp().await?;
    let root = film_root(state, s).join(&stamp);
    std::fs::create_dir_all(&root)?;
    let result = render_all(state, s, tools, langs, voice, cancel, &play, &answer, &stamp, &root).await;
    if result.is_err() {
        // A stopped or failed film leaves nothing half-made in the project folder.
        let _ = std::fs::remove_dir_all(&root);
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn render_all(
    state: &Arc<AppState>,
    s: &Arc<Session>,
    tools: &FilmTools,
    langs: &[String],
    voice: &str,
    cancel: watch::Receiver<bool>,
    play: &labdesk_film::Screenplay,
    answer: &str,
    stamp: &str,
    root: &Path,
) -> Result<Value> {
    std::fs::write(root.join("screenplay.json"), answer)?;
    let mut outputs = Vec::new();
    let mut warnings = Vec::new();
    for lang in langs {
        let dir = root.join(lang);
        std::fs::create_dir_all(dir.join("audio"))?;
        std::fs::create_dir_all(dir.join("images"))?;
        std::fs::copy(&tools.gsap, dir.join("gsap.min.js"))?;
        std::fs::write(dir.join("hyperframes.json"), HYPERFRAMES_JSON)?;
        std::fs::write(dir.join("meta.json"), json!({ "id": format!("film-{stamp}-{lang}"), "name": "labdesk film", "createdAt": stamp }).to_string())?;
        for scene in &play.scenes {
            if let Some(img) = &scene.image {
                std::fs::copy(super::images_dir(&state.data_dir).join(img), dir.join("images").join(img))?;
            }
        }

        // 3. Narration
        status(state, s, true, &format!("🎬 내레이션을 만드는 중 ({lang})…"));
        let job_path = dir.join("tts-job.json");
        std::fs::write(&job_path, labdesk_film::tts_job(play, lang, voice).to_string())?;
        let mut cmd = tools.python.command();
        cmd.arg(&tools.tts_script).arg(&tools.model).arg(&job_path).arg(dir.join("audio"));
        let out = run(cmd, TTS_TIMEOUT, cancel.clone(), |_| {}).await.map_err(|e| anyhow!("음성 합성 실패: {e:#}"))?;
        let result: Value = serde_json::from_str(out.lines().last().unwrap_or("")).map_err(|_| anyhow!("음성 합성 결과를 읽지 못했습니다"))?;
        let mut audio: Vec<Option<f64>> = Vec::new();
        for i in 0..play.scenes.len() {
            let id = labdesk_film::scene_id(i);
            let line = result["lines"].as_array().and_then(|a| a.iter().find(|l| l["id"] == id.as_str()));
            match line.and_then(|l| l["seconds"].as_f64()) {
                Some(sec) => audio.push(Some(sec)),
                None => {
                    let why = line.and_then(|l| l["error"].as_str()).unwrap_or("결과 없음");
                    warnings.push(format!("{lang} 장면 {}: 내레이션 없이 자막만 넣었습니다 ({why})", i + 1));
                    audio.push(None);
                }
            }
        }
        stop_if_cancelled(&cancel)?;

        // 4. Page and render
        let (timing, total) = labdesk_film::timeline(play, lang, &audio);
        std::fs::write(dir.join("index.html"), labdesk_film::html(play, lang, &timing, total))?;
        status(state, s, true, &format!("🎬 영상을 렌더링하는 중 ({lang}, {total:.0}초 분량)…"));
        let file = format!("film-{lang}.mp4");
        let mut cmd = tokio::process::Command::new(&tools.node);
        cmd.arg(&tools.hyperframes)
            .arg("render")
            .arg("-o")
            .arg(root.join(&file))
            .arg("--workers")
            .arg("2")
            .current_dir(&dir)
            .env("DO_NOT_TRACK", "1")
            .env("HYPERFRAMES_NO_TELEMETRY", "1")
            .env("HYPERFRAMES_NO_UPDATE_CHECK", "1")
            .env("HYPERFRAMES_SKIP_SKILLS", "1")
            .env("HYPERFRAMES_FFMPEG_PATH", &tools.ffmpeg)
            .env("HYPERFRAMES_BROWSER_PATH", &tools.chrome);
        if let Some(bin) = tools.ffmpeg.parent() {
            let mut paths = vec![bin.to_path_buf()];
            paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
            if let Ok(p) = std::env::join_paths(paths) {
                cmd.env("PATH", p);
            }
        }
        let (state2, s2, lang2) = (state.clone(), s.clone(), lang.clone());
        let mut last_pct = -1i64;
        run(cmd, RENDER_TIMEOUT, cancel.clone(), move |line| {
            // Progress lines: `@hf-progress {"pct": 42, ...}`
            if let Some(rest) = line.strip_prefix("@hf-progress ") {
                let pct = serde_json::from_str::<Value>(rest).ok().and_then(|v| v["pct"].as_i64()).unwrap_or(-1);
                if pct >= 0 && pct / 5 != last_pct / 5 {
                    last_pct = pct;
                    status(&state2, &s2, true, &format!("🎬 영상을 렌더링하는 중 ({lang2}) {pct}%"));
                }
            }
        })
        .await
        .map_err(|e| anyhow!("렌더링 실패 ({lang}): {e:#}"))?;
        if !root.join(&file).is_file() {
            return Err(anyhow!("렌더링이 끝났지만 영상 파일이 없습니다 ({lang})"));
        }
        outputs.push(json!({ "lang": lang, "file": file, "seconds": total }));
        stop_if_cancelled(&cancel)?;
    }
    let title = play.title.get(&langs[0]).cloned().unwrap_or_default();
    Ok(json!({ "stamp": stamp, "title": title, "outputs": outputs, "warnings": warnings, "folder": root.to_string_lossy() }))
}

fn stop_if_cancelled(cancel: &watch::Receiver<bool>) -> Result<()> {
    if *cancel.borrow() { Err(anyhow!("중지했습니다")) } else { Ok(()) }
}

/// Kill a process and all its children (node starts Chrome; killing node alone leaves Chrome).
pub(crate) async fn kill_tree(pid: u32) {
    if cfg!(windows) {
        let mut cmd = tokio::process::Command::new("taskkill");
        cmd.args(["/PID", &pid.to_string(), "/T", "/F"]).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        let _ = cmd.status().await;
    } else {
        let _ = tokio::process::Command::new("kill").args(["-9", &pid.to_string()]).status().await;
    }
}

/// Run a program without a window. Each stdout line goes to `on_line`; the whole stdout is
/// returned. Fails on a non-zero exit (with the end of stderr), on timeout, or on cancel; the
/// process tree is killed in the last two cases.
pub(crate) async fn run(cmd: tokio::process::Command, timeout: Duration, cancel: watch::Receiver<bool>, on_line: impl FnMut(&str)) -> Result<String> {
    let c = run_capture(cmd, timeout, cancel, on_line).await?;
    match c.failed {
        None => Ok(c.out),
        Some(why) => Err(anyhow!("{why}")),
    }
}

/// What a finished (or stopped) command printed, and why it failed (None: exit code 0).
pub(crate) struct Captured {
    pub out: String,
    pub err: String,
    pub failed: Option<String>,
}

/// Like `run`, but a failure still returns what the command printed (the goal loop reads the
/// solver's own error lines from it). Err only when the program could not start.
pub(crate) async fn run_capture(mut cmd: tokio::process::Command, timeout: Duration, mut cancel: watch::Receiver<bool>, mut on_line: impl FnMut(&str)) -> Result<Captured> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let mut child = cmd.spawn()?;
    let pid = child.id().unwrap_or(0);
    let mut stdout = BufReader::new(child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?).lines();
    let mut stderr = child.stderr.take().ok_or_else(|| anyhow!("no stderr"))?;
    let err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf).await;
        // Windows tools (cmd.exe itself) write errors in the console code page, not UTF-8.
        match String::from_utf8(buf) {
            Ok(s) => s,
            Err(e) => encoding_rs::EUC_KR.decode(e.as_bytes()).0.into_owned(),
        }
    });
    let mut out = String::new();
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let reason = loop {
        tokio::select! {
            line = stdout.next_line() => match line {
                Ok(Some(l)) => { on_line(&l); out.push_str(&l); out.push('\n'); }
                _ => break None,
            },
            _ = &mut deadline => break Some("시간 초과"),
            _ = cancel.changed() => if *cancel.borrow() { break Some("중지했습니다") },
        }
    };
    if let Some(why) = reason {
        kill_tree(pid).await;
        let _ = child.wait().await;
        // The killed tree closes stderr; a grandchild that kept it open must not hang this.
        let err = tokio::time::timeout(Duration::from_secs(2), err_task).await.ok().and_then(|r| r.ok()).unwrap_or_default();
        return Ok(Captured { out, err, failed: Some(why.to_owned()) });
    }
    let code = child.wait().await?;
    let err = err_task.await.unwrap_or_default();
    let failed = (!code.success()).then(|| format!("종료 코드 {code}: {}", error_tail(&err)));
    Ok(Captured { out, err, failed })
}

/// The last lines of a failed command's error output, led by its error line when the tail is
/// only a stack (Node prints the error first and the stack after it).
fn error_tail(err: &str) -> String {
    let lines: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail: Vec<&str> = lines.iter().rev().take(6).rev().copied().collect();
    let is_error = |l: &&str| {
        let t = l.trim_start();
        let low = t.to_lowercase();
        !t.starts_with("at ") && (low.contains("error") || low.contains("exception") || low.contains("panicked"))
    };
    let mut out: Vec<&str> = Vec::new();
    if !tail.iter().any(is_error) {
        if let Some(e) = lines.iter().rev().find(|l| is_error(*l)) {
            out.push(*e);
        }
    }
    out.extend(tail);
    out.join(" | ")
}

/// Serve a film file with single-range support (phones seek with Range requests).
pub async fn serve_file(path: &Path, range: Option<&str>) -> axum::response::Response {
    use axum::http::{HeaderValue, StatusCode, header};
    use axum::response::IntoResponse;
    use tokio::io::AsyncSeekExt;
    let Ok(mut file) = tokio::fs::File::open(path).await else { return StatusCode::NOT_FOUND.into_response() };
    let Ok(meta) = file.metadata().await else { return StatusCode::NOT_FOUND.into_response() };
    let len = meta.len();
    let (start, end, partial) = match range.and_then(|r| parse_range(r, len)) {
        Some((a, b)) => (a, b, true),
        None if range.is_some() => {
            let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            resp.headers_mut().insert(header::CONTENT_RANGE, HeaderValue::from_str(&format!("bytes */{len}")).unwrap());
            return resp;
        }
        None => (0, len.saturating_sub(1), false),
    };
    if len == 0 {
        return StatusCode::NOT_FOUND.into_response();
    }
    if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let count = end - start + 1;
    let stream = tokio_util::io::ReaderStream::new(file.take(count));
    let mut resp = axum::body::Body::from_stream(stream).into_response();
    *resp.status_mut() = if partial { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK };
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from_str(&count.to_string()).unwrap());
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=3600"));
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    if partial {
        h.insert(header::CONTENT_RANGE, HeaderValue::from_str(&format!("bytes {start}-{end}/{len}")).unwrap());
    }
    resp
}

/// `bytes=a-b`, `bytes=a-` or `bytes=-n` against a length. One range only.
pub fn parse_range(header: &str, len: u64) -> Option<(u64, u64)> {
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') || len == 0 {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (start, end) = if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        if n == 0 {
            return None;
        }
        (len.saturating_sub(n), len - 1)
    } else {
        let start: u64 = a.parse().ok()?;
        let end = if b.is_empty() { len - 1 } else { b.parse::<u64>().ok()?.min(len - 1) };
        (start, end)
    };
    (start <= end && start < len).then_some((start, end))
}

#[cfg(test)]
mod error_tail_tests {
    use super::error_tail;

    #[test]
    fn keeps_the_error_line() {
        let node = "C:\\g\\score.js:5\nif (x === 'boom') throw new Error('SyntaxError: boom in sim')\n^\n\nError: SyntaxError: boom in sim\n    at Object.<anonymous> (C:\\g\\score.js:5:25)\n    at a\n    at b\n    at c\n    at d\n    at e\n    at f\n\nNode.js v24";
        let t = error_tail(node);
        assert!(t.starts_with("Error: SyntaxError: boom in sim | "), "{t}");
        let py = "Traceback (most recent call last):\n  File \"a.py\", line 1\nZeroDivisionError: division by zero";
        assert!(!error_tail(py).starts_with("ZeroDivisionError"), "already in the tail, not doubled");
        assert_eq!(error_tail(""), "");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=900-", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=990-2000", 1000), Some((990, 999)));
        assert_eq!(parse_range("bytes=1000-", 1000), None);
        assert_eq!(parse_range("bytes=0-1,5-6", 1000), None);
        assert_eq!(parse_range("items=0-1", 1000), None);
    }

    #[test]
    fn names() {
        assert!(valid_stamp("20261118-101500"));
        assert!(!valid_stamp("20261118-10150"));
        assert!(!valid_stamp("../../etc/pass"));
        assert!(valid_film_file("film-ko.mp4") && !valid_film_file("index.html"));
    }
}
