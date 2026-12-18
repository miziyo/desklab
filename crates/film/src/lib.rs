//! Research film: a short narrated video that explains what a session found.
//!
//! Pure functions only. The core runs the model, the voice and the renderer.
//! 1. `transcript` turns a session into text plus the images its tools made.
//! 2. `prompt` asks a model for a screenplay as JSON. The model writes no HTML or code.
//! 3. `parse` checks the JSON against fixed limits.
//! 4. `tts_job` lists the narration lines for the voice model.
//! 5. `html` builds the HyperFrames page from a fixed template. Model text is escaped and never
//!    goes into a script; the timeline uses only ids and numbers.

use std::collections::{BTreeMap, HashSet};

use labdesk_store::StoredEvent;
use serde_json::{Value, json};

/// Narration languages.
pub const LANGS: [&str; 2] = ["ko", "en"];
/// Scene kinds the template can draw.
pub const KINDS: [&str; 5] = ["title", "bullets", "stat", "figure", "closing"];
pub const MIN_SCENES: usize = 3;
pub const MAX_SCENES: usize = 10;
const HEADING_CHARS: usize = 80;
const BULLET_CHARS: usize = 100;
const MAX_BULLETS: usize = 5;
const VALUE_CHARS: usize = 16;
const NARRATION_CHARS: usize = 450;
/// Characters of the session text given to the model.
pub const TRANSCRIPT_CHARS: usize = 100_000;
/// Silence before and after each scene's narration, in seconds.
const LEAD: f64 = 0.4;
const TAIL: f64 = 0.8;
/// Shortest scene, in seconds (a scene without narration lasts this long plus reading time).
const MIN_SCENE: f64 = 3.0;

/// An image a tool made in the session, by its saved file name.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageRef {
    pub file: String,
    pub context: String,
}

/// One scene. Text fields hold one entry per language.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub kind: String,
    pub heading: BTreeMap<String, String>,
    pub bullets: BTreeMap<String, Vec<String>>,
    pub value: Option<String>,
    pub image: Option<String>,
    pub narration: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Screenplay {
    pub title: BTreeMap<String, String>,
    pub scenes: Vec<Scene>,
}

/// Scene id used for files and HTML ids: s1, s2, ...
pub fn scene_id(index: usize) -> String {
    format!("s{}", index + 1)
}

fn cut(text: &str, limit: usize) -> String {
    let total = text.chars().count();
    if total <= limit {
        return text.to_owned();
    }
    let head: String = text.chars().take(limit).collect();
    format!("{head}\n… [{total}자 중 {limit}자만 표시]")
}

fn is_image_name(name: &str) -> bool {
    let Some((stem, ext)) = name.split_once('.') else { return false };
    stem.len() == 32
        && stem.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && matches!(ext, "png" | "jpg" | "gif" | "webp")
}

/// Saved image names inside a tool update (objects with `file` and an image `mimeType`).
fn images_in(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            let is_image = map.get("mimeType").and_then(|m| m.as_str()).is_some_and(|m| m.starts_with("image/"));
            if let (true, Some(f)) = (is_image, map.get("file").and_then(|f| f.as_str())) {
                if is_image_name(f) && !out.iter().any(|x| x == f) {
                    out.push(f.to_owned());
                }
            }
            map.values().for_each(|x| images_in(x, out));
        }
        Value::Array(items) => items.iter().for_each(|x| images_in(x, out)),
        _ => {}
    }
}

/// The session as text (user and agent messages, tool names, image markers) and its images.
/// Tool inputs and outputs are left out: the film tells what was found, not how.
/// When the text is too long, the first request stays and the middle is dropped.
pub fn transcript(events: &[StoredEvent], max_chars: usize) -> (String, Vec<ImageRef>) {
    let mut blocks: Vec<String> = Vec::new();
    let mut images: Vec<ImageRef> = Vec::new();
    let mut titles: BTreeMap<String, String> = BTreeMap::new();
    for e in events {
        let b = &e.body;
        let text = b.get("text").and_then(|t| t.as_str()).unwrap_or("");
        match e.kind.as_str() {
            "user" => blocks.push(format!("## 사용자\n{}", cut(text, 4000))),
            "assistant" => blocks.push(format!("## 에이전트\n{}", cut(text, 8000))),
            "tool_call" => {
                if let (Some(id), Some(t)) = (b.get("toolCallId").and_then(|v| v.as_str()), b.get("title").and_then(|v| v.as_str())) {
                    titles.insert(id.to_owned(), t.chars().take(120).collect());
                }
            }
            "tool_update" => {
                let mut found = Vec::new();
                images_in(b, &mut found);
                let context = b
                    .get("toolCallId")
                    .and_then(|v| v.as_str())
                    .and_then(|id| titles.get(id))
                    .cloned()
                    .unwrap_or_default();
                for f in found {
                    if images.iter().any(|i| i.file == f) {
                        continue;
                    }
                    blocks.push(format!("[그림 {f}: {context}]"));
                    images.push(ImageRef { file: f, context: context.clone() });
                }
            }
            _ => {}
        }
    }
    let full = blocks.join("\n\n");
    if full.chars().count() <= max_chars || blocks.is_empty() {
        return (full, images);
    }
    let first = cut(&blocks[0], max_chars / 4);
    let mut budget = max_chars.saturating_sub(first.chars().count() + 60);
    let mut tail: Vec<&String> = Vec::new();
    for block in blocks[1..].iter().rev() {
        let n = block.chars().count() + 2;
        if n > budget {
            break;
        }
        budget -= n;
        tail.push(block);
    }
    tail.reverse();
    let dropped = blocks.len() - 1 - tail.len();
    let kept: HashSet<&str> = tail.iter().map(|s| s.as_str()).collect();
    // Images whose marker was dropped cannot be explained; leave them out.
    images.retain(|i| kept.iter().any(|b| b.contains(&i.file)));
    let mut out = first;
    out.push_str(&format!("\n\n… [중간 기록 {dropped}개 생략]\n\n"));
    out.push_str(&tail.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n\n"));
    (out, images)
}

/// The screenplay request. `langs` are the narration languages (subset of `LANGS`).
pub fn prompt(transcript: &str, images: &[ImageRef], langs: &[&str]) -> String {
    build(None, transcript, images, langs)
}

/// Item 52, step 4 of the explanation ladder: a short film that explains one topic the user did
/// not understand, in plain steps.
pub fn explainer_prompt(topic: &str, points: &[String], transcript: &str, images: &[ImageRef], langs: &[&str]) -> String {
    let mut focus = format!(
        "This film is an EXPLAINER, not a summary. The user read the session below and did not understand this topic:\n{topic}\n\
Explain only this topic, step by step, to that user. Start from what they already know and add one idea per scene. \
Use the real numbers of the session. Write headings, bullets and narration in plain, short sentences: one idea per \
sentence, active voice, one word for one thing, no metaphors (ASD-STE100 style, about 80 percent strict). \
1 to 2 minutes.\n"
    );
    if !points.is_empty() {
        focus.push_str("It must include, in this order:\n");
        for p in points {
            focus.push_str(&format!("- {p}\n"));
        }
    }
    build(Some(&focus), transcript, images, langs)
}

fn build(focus: Option<&str>, transcript: &str, images: &[ImageRef], langs: &[&str]) -> String {
    let lang_list = langs.join(", ");
    let image_list = if images.is_empty() {
        "(none — do not use the figure kind)".to_owned()
    } else {
        images.iter().map(|i| format!("- {} ({})", i.file, i.context)).collect::<Vec<_>>().join("\n")
    };
    let example_lang = langs.first().copied().unwrap_or("ko");
    let intro = match focus {
        Some(f) => format!("You write the screenplay for a short explainer film.\n{f}"),
        None => "You write the screenplay for a short research film (1 to 3 minutes) that explains what the \
work session below found. The audience is a researcher who did not see the session."
            .to_owned(),
    };
    format!(
        "{intro}
Do not use any tools. Do not read or write files. Answer with ONE JSON object only, no other text.

Rules:
- {MIN_SCENES} to {MAX_SCENES} scenes. Start with a \"title\" scene and end with a \"closing\" scene.
- Tell the question, what was done, the key results with real numbers from the session, and the
  limits or next steps. Use only facts in the session. Do not invent numbers.
- Each scene says something new. Do not repeat a heading or a number. A heading must describe
  exactly what its value or image shows.
- Scene kinds: \"title\" (heading only), \"bullets\" (heading + 2 to {MAX_BULLETS} short bullets),
  \"stat\" (one key number in \"value\", at most {VALUE_CHARS} characters, e.g. \"+20%\", plus heading),
  \"figure\" (heading + one image from the list below, by exact file name), \"closing\" (heading + bullets optional).
- Every text field is an object with one entry per language: {lang_list}.
- heading: at most {HEADING_CHARS} characters. Each bullet: at most {BULLET_CHARS} characters.
- narration: what the narrator says during the scene, 1 to 3 sentences, at most {NARRATION_CHARS} characters.
  Write narration as spoken words: no Markdown, no emoji, no code, no symbols such as % < > = µ;
  write them as words (\"20 퍼센트\", \"p 값이 0.05보다 작음\", \"20 percent\").
  Korean narration in polite spoken style (합니다체).
- Images you may use:
{image_list}

JSON shape:
{{\"title\": {{\"{example_lang}\": \"...\"}},
 \"scenes\": [
  {{\"kind\": \"title\", \"heading\": {{\"{example_lang}\": \"...\"}}, \"narration\": {{\"{example_lang}\": \"...\"}}}},
  {{\"kind\": \"bullets\", \"heading\": {{...}}, \"bullets\": {{\"{example_lang}\": [\"...\", \"...\"]}}, \"narration\": {{...}}}},
  {{\"kind\": \"stat\", \"heading\": {{...}}, \"value\": \"+20%\", \"narration\": {{...}}}},
  {{\"kind\": \"figure\", \"heading\": {{...}}, \"image\": \"<file name>\", \"narration\": {{...}}}},
  {{\"kind\": \"closing\", \"heading\": {{...}}, \"narration\": {{...}}}}
 ]}}

<session>
{transcript}
</session>"
    )
}

/// The JSON object in a model answer: the text itself, or the part between the first `{` and
/// the last `}` (models sometimes wrap it in a code fence).
fn json_part(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    (end > start).then(|| &text[start..=end])
}

fn texts(v: Option<&Value>, langs: &[&str], limit: usize, what: &str) -> Result<BTreeMap<String, String>, String> {
    let obj = v.and_then(|v| v.as_object()).ok_or_else(|| format!("{what}: 언어별 객체가 필요합니다"))?;
    let mut out = BTreeMap::new();
    for lang in langs {
        let t = obj.get(*lang).and_then(|t| t.as_str()).map(str::trim).unwrap_or("");
        if t.is_empty() {
            return Err(format!("{what}: '{lang}' 문장이 없습니다"));
        }
        if t.chars().count() > limit {
            return Err(format!("{what}: '{lang}' 문장이 {limit}자를 넘습니다"));
        }
        out.insert((*lang).to_owned(), t.to_owned());
    }
    Ok(out)
}

/// Check a model answer and turn it into a screenplay. The error says what is wrong, in Korean,
/// so it can go back to the model or to the user.
pub fn parse(answer: &str, langs: &[&str], images: &[ImageRef]) -> Result<Screenplay, String> {
    let raw = json_part(answer).ok_or("JSON 객체가 없습니다")?;
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("JSON이 아닙니다: {e}"))?;
    let title = texts(v.get("title"), langs, HEADING_CHARS, "title")?;
    let list = v.get("scenes").and_then(|s| s.as_array()).ok_or("scenes 목록이 없습니다")?;
    if list.len() < MIN_SCENES || list.len() > MAX_SCENES {
        return Err(format!("장면은 {MIN_SCENES}~{MAX_SCENES}개여야 합니다 (지금 {}개)", list.len()));
    }
    let mut scenes = Vec::new();
    for (i, s) in list.iter().enumerate() {
        let what = format!("장면 {}", i + 1);
        let kind = s.get("kind").and_then(|k| k.as_str()).unwrap_or("");
        if !KINDS.contains(&kind) {
            return Err(format!("{what}: 알 수 없는 kind '{kind}'"));
        }
        let heading = texts(s.get("heading"), langs, HEADING_CHARS, &format!("{what} heading"))?;
        let narration = texts(s.get("narration"), langs, NARRATION_CHARS, &format!("{what} narration"))?;
        let mut bullets = BTreeMap::new();
        if let Some(obj) = s.get("bullets").and_then(|b| b.as_object()) {
            for lang in langs {
                let items: Vec<String> = obj
                    .get(*lang)
                    .and_then(|l| l.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str()).map(|x| x.trim().to_owned()).filter(|x| !x.is_empty()).collect())
                    .unwrap_or_default();
                if items.len() > MAX_BULLETS || items.iter().any(|b| b.chars().count() > BULLET_CHARS) {
                    return Err(format!("{what}: bullets는 {MAX_BULLETS}개, 각 {BULLET_CHARS}자까지입니다"));
                }
                bullets.insert((*lang).to_owned(), items);
            }
        }
        if kind == "bullets" && langs.iter().any(|l| bullets.get(*l).is_none_or(|b| b.is_empty())) {
            return Err(format!("{what}: bullets 장면에 bullets가 없습니다"));
        }
        let value = match kind {
            "stat" => {
                let val = s.get("value").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
                if val.is_empty() || val.chars().count() > VALUE_CHARS {
                    return Err(format!("{what}: value는 1~{VALUE_CHARS}자여야 합니다"));
                }
                Some(val.to_owned())
            }
            _ => None,
        };
        let image = match kind {
            "figure" => {
                let f = s.get("image").and_then(|v| v.as_str()).unwrap_or("");
                if !images.iter().any(|i| i.file == f) {
                    return Err(format!("{what}: image '{f}'는 목록에 없는 그림입니다"));
                }
                Some(f.to_owned())
            }
            _ => None,
        };
        scenes.push(Scene { kind: kind.to_owned(), heading, bullets, value, image, narration });
    }
    Ok(Screenplay { title, scenes })
}

/// Voice job for one language: {"lines": [{id, lang, voice, text}]}.
pub fn tts_job(play: &Screenplay, lang: &str, voice: &str) -> Value {
    let lines: Vec<Value> = play
        .scenes
        .iter()
        .enumerate()
        .map(|(i, s)| json!({ "id": scene_id(i), "lang": lang, "voice": voice, "text": s.narration.get(lang).cloned().unwrap_or_default() }))
        .collect();
    json!({ "lines": lines })
}

/// When each scene starts and how long it lasts, from the narration lengths (seconds; None when
/// a line has no audio). Returns (start, duration, audio seconds) per scene and the total length.
pub fn timeline(play: &Screenplay, lang: &str, audio: &[Option<f64>]) -> (Vec<(f64, f64, Option<f64>)>, f64) {
    let mut out = Vec::new();
    let mut t = 0.0;
    for (i, s) in play.scenes.iter().enumerate() {
        let spoken = audio.get(i).copied().flatten().filter(|x| x.is_finite() && *x > 0.0);
        // Without audio, give time to read the caption: about 14 characters per second.
        let reading = s.narration.get(lang).map(|n| n.chars().count() as f64 / 14.0).unwrap_or(0.0);
        let body = spoken.unwrap_or(reading);
        let dur = round3((LEAD + body + TAIL).max(MIN_SCENE));
        out.push((round3(t), dur, spoken));
        t += dur;
    }
    (out, round3(t))
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// HTML text escape (element content and double-quoted attributes).
pub fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Caption pieces: the narration split into sentences, with their share of the time.
fn caption_parts(narration: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = narration.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        cur.push(c);
        // A sentence ends at . ? ! followed by a space or the end; "9.95" is not an end.
        let at_end = chars.get(i + 1).is_none_or(|n| n.is_whitespace());
        if matches!(c, '.' | '?' | '!' | '。') && at_end && cur.trim().chars().count() > 8 {
            parts.push(cur.trim().to_owned());
            cur.clear();
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur.trim().to_owned());
    }
    parts
}

const STYLE: &str = r#":root{--bg:#0f172a;--panel:#111c33;--ink:#f8fafc;--muted:#94a3b8;--accent:#38bdf8}
*{margin:0;padding:0;box-sizing:border-box}
html,body{width:1920px;height:1080px;overflow:hidden;background:var(--bg);font-family:"Malgun Gothic","Apple SD Gothic Neo","Noto Sans KR","Segoe UI",sans-serif;color:var(--ink)}
#root{position:relative;width:100%;height:100%}
.scene{position:absolute;inset:0;padding:110px 160px 230px;display:flex;flex-direction:column;justify-content:center;gap:36px;opacity:0}
.scene h1{font-size:92px;font-weight:700;letter-spacing:-0.02em;line-height:1.2}
.scene h2{font-size:62px;font-weight:700;color:var(--accent);line-height:1.25}
.scene .film-title{font-size:34px;color:var(--muted)}
.scene ul{list-style:none;display:flex;flex-direction:column;gap:26px}
.scene li{font-size:42px;line-height:1.35;padding-left:48px;position:relative}
.scene li::before{content:"";position:absolute;left:0;top:20px;width:20px;height:20px;border-radius:50%;background:var(--accent)}
.scene .value{font-size:220px;font-weight:800;color:var(--accent);line-height:1}
.scene figure{flex:1;min-height:0;display:flex;align-items:center;justify-content:center;background:#fff;border-radius:18px;padding:16px}
.scene figure img{max-width:100%;max-height:100%;object-fit:contain}
.cap{position:absolute;left:160px;right:160px;bottom:64px;font-size:38px;line-height:1.4;background:rgba(0,0,0,.6);padding:18px 28px;border-radius:14px;opacity:0}
.bar{position:absolute;left:0;top:0;height:8px;background:var(--accent);width:0}"#;

/// The HyperFrames page for one language. `timing` comes from `timeline`; audio files are
/// `audio/<scene id>.wav`, images `images/<file>`.
pub fn html(play: &Screenplay, lang: &str, timing: &[(f64, f64, Option<f64>)], total: f64) -> String {
    let t = |m: &BTreeMap<String, String>| esc(m.get(lang).map(String::as_str).unwrap_or(""));
    let film_title = t(&play.title);
    let mut body = String::new();
    let mut script = String::new();
    for (i, (s, (start, dur, audio))) in play.scenes.iter().zip(timing).enumerate() {
        let id = scene_id(i);
        let mut inner = String::new();
        match s.kind.as_str() {
            "title" => {
                inner.push_str(&format!("<h1>{}</h1>", t(&s.heading)));
            }
            "stat" => {
                inner.push_str(&format!("<h2>{}</h2>", t(&s.heading)));
                inner.push_str(&format!("<div class=\"value\">{}</div>", esc(s.value.as_deref().unwrap_or(""))));
            }
            "figure" => {
                inner.push_str(&format!("<h2>{}</h2>", t(&s.heading)));
                if let Some(img) = s.image.as_deref().filter(|f| is_image_name(f)) {
                    inner.push_str(&format!("<figure><img src=\"images/{img}\" alt=\"\"></figure>"));
                }
            }
            _ => {
                inner.push_str(&format!("<h2>{}</h2>", t(&s.heading)));
            }
        }
        if let Some(items) = s.bullets.get(lang).filter(|b| !b.is_empty()) {
            inner.push_str("<ul>");
            for b in items {
                inner.push_str(&format!("<li>{}</li>", esc(b)));
            }
            inner.push_str("</ul>");
        }
        if s.kind == "title" || s.kind == "closing" {
            inner.push_str(&format!("<div class=\"film-title\">{film_title}</div>"));
        }
        // Captions: sentences in turn, each for its share of the spoken time.
        let narration = s.narration.get(lang).map(String::as_str).unwrap_or("");
        let parts = caption_parts(narration);
        let speak = audio.unwrap_or((dur - LEAD - TAIL).max(1.0));
        let chars: usize = parts.iter().map(|p| p.chars().count()).sum::<usize>().max(1);
        let mut at = start + LEAD;
        for (k, p) in parts.iter().enumerate() {
            let share = speak * p.chars().count() as f64 / chars as f64;
            inner.push_str(&format!("<div class=\"cap\" id=\"{id}c{k}\">{}</div>", esc(p)));
            let end = if k + 1 == parts.len() { start + dur } else { at + share };
            script.push_str(&format!("tl.set(\"#{id}c{k}\",{{opacity:1}},{:.3});tl.set(\"#{id}c{k}\",{{opacity:0}},{:.3});\n", at, end));
            at += share;
        }
        body.push_str(&format!(
            "<section id=\"{id}\" class=\"scene clip\" data-start=\"{start:.3}\" data-duration=\"{dur:.3}\">{inner}</section>\n"
        ));
        if let Some(a) = audio {
            body.push_str(&format!(
                "<audio class=\"clip\" src=\"audio/{id}.wav\" data-start=\"{:.3}\" data-duration=\"{a:.3}\"></audio>\n",
                start + LEAD
            ));
        }
        // Entrance: the scene fades in, then its parts rise one after another.
        script.push_str(&format!("tl.set(\"#{id}\",{{opacity:1}},{start:.3});tl.set(\"#{id}\",{{opacity:0}},{:.3});\n", start + dur));
        script.push_str(&format!(
            "tl.fromTo(\"#{id} > :not(.cap)\",{{opacity:0,y:40}},{{opacity:1,y:0,duration:0.6,stagger:0.25}},{:.3});\n",
            start + 0.1
        ));
        script.push_str(&format!(
            "tl.fromTo(\"#{id} li\",{{opacity:0,x:-30}},{{opacity:1,x:0,duration:0.5,stagger:0.5}},{:.3});\n",
            start + 0.6
        ));
    }
    script.push_str(&format!("tl.fromTo(\"#bar\",{{width:0}},{{width:1920,duration:{total:.3},ease:\"none\"}},0);\n"));
    format!(
        "<!doctype html>\n<html lang=\"{lang}\"><head><meta charset=\"UTF-8\"><meta name=\"viewport\" content=\"width=1920, height=1080\">\n\
<title>{film_title}</title>\n<script src=\"gsap.min.js\"></script>\n<style>\n{STYLE}\n</style></head>\n<body>\n\
<div id=\"root\" data-composition-id=\"main\" data-start=\"0\" data-duration=\"{total:.3}\" data-width=\"1920\" data-height=\"1080\">\n\
{body}<div class=\"bar\" id=\"bar\"></div>\n</div>\n<script>\nconst tl = gsap.timeline({{ paused: true }});\n{script}window.__timelines[\"main\"] = tl;\ntl.seek(0);\n</script>\n</body></html>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(kind: &str, body: Value) -> StoredEvent {
        StoredEvent { seq: 0, ts: 0, kind: kind.into(), client_id: None, body }
    }

    const IMG: &str = "0123456789abcdef0123456789abcdef.png";

    fn answer(head: &str) -> String {
        json!({
            "title": {"ko": "세포 분석", "en": "Cell study"},
            "scenes": [
                {"kind": "title", "heading": {"ko": head, "en": "Cells"}, "narration": {"ko": "시작합니다. 세포를 봅니다.", "en": "We start."}},
                {"kind": "stat", "heading": {"ko": "크기", "en": "Size"}, "value": "+20%", "narration": {"ko": "이십 퍼센트 커졌습니다.", "en": "Twenty percent larger."}},
                {"kind": "figure", "heading": {"ko": "그림", "en": "Plot"}, "image": IMG, "narration": {"ko": "그래프입니다.", "en": "A plot."}},
                {"kind": "closing", "heading": {"ko": "끝", "en": "End"}, "bullets": {"ko": ["다음: 검정"], "en": ["Next: test"]}, "narration": {"ko": "감사합니다.", "en": "Thanks."}}
            ]
        })
        .to_string()
    }

    fn images() -> Vec<ImageRef> {
        vec![ImageRef { file: IMG.into(), context: "plot".into() }]
    }

    #[test]
    fn explainer_prompt_is_focused() {
        let p = explainer_prompt("why the resistance rises", &["R = R0 (1 + alpha dT)".to_owned()], "user: hi", &[], &["ko"]);
        assert!(p.starts_with("You write the screenplay for a short explainer film.") && p.contains("EXPLAINER") && p.contains("why the resistance rises") && p.contains("- R = R0 (1 + alpha dT)") && p.contains("user: hi"));
        assert!(prompt("user: hi", &[], &["ko"]).starts_with("You write the screenplay for a short research film"));
    }
    #[test]
    fn transcript_keeps_messages_and_images() {
        let events = vec![
            ev("user", json!({"text": "세포를 분석해 줘"})),
            ev("tool_call", json!({"toolCallId": "t1", "title": "eval: plot"})),
            ev("tool_update", json!({"toolCallId": "t1", "content": [{"type": "content", "content": {"type": "image", "mimeType": "image/png", "data": "", "file": IMG}}]})),
            ev("assistant", json!({"text": "20% 커졌습니다"})),
        ];
        let (text, imgs) = transcript(&events, 10_000);
        assert!(text.contains("세포를 분석해 줘") && text.contains("20% 커졌습니다") && text.contains(IMG));
        assert_eq!(imgs, vec![ImageRef { file: IMG.into(), context: "eval: plot".into() }]);
    }

    #[test]
    fn parse_accepts_a_good_answer_in_a_fence() {
        let a = format!("```json\n{}\n```", answer("세포"));
        let p = parse(&a, &["ko", "en"], &images()).unwrap();
        assert_eq!(p.scenes.len(), 4);
        assert_eq!(p.scenes[1].value.as_deref(), Some("+20%"));
    }

    #[test]
    fn parse_refuses_bad_answers() {
        assert!(parse("no json", &["ko"], &images()).is_err());
        // Missing language
        assert!(parse(&answer("세포"), &["ko", "ja"], &images()).unwrap_err().contains("'ja'"));
        // Image not in the session
        assert!(parse(&answer("세포"), &["ko"], &[]).unwrap_err().contains("목록에 없는"));
        // Too long heading
        assert!(parse(&answer(&"가".repeat(200)), &["ko"], &images()).is_err());
        // Too few scenes
        let few = json!({"title": {"ko": "t"}, "scenes": [{"kind": "title", "heading": {"ko": "a"}, "narration": {"ko": "b"}}]}).to_string();
        assert!(parse(&few, &["ko"], &images()).unwrap_err().contains("장면은"));
    }

    #[test]
    fn html_escapes_model_text_and_keeps_it_out_of_the_script() {
        let evil = "</section><script>alert(1)</script>";
        let p = parse(&answer(evil), &["ko"], &images()).unwrap();
        let (timing, total) = timeline(&p, "ko", &[Some(2.0), None, Some(1.5), Some(1.0)]);
        let page = html(&p, "ko", &timing, total);
        assert!(!page.contains(evil));
        assert!(page.contains("&lt;/section&gt;&lt;script&gt;"));
        let script = &page[page.rfind("<script>").unwrap()..];
        assert!(!script.contains("alert"));
        assert!(page.contains(&format!("images/{IMG}")));
        assert_eq!(page.matches("<audio").count(), 3);
    }

    #[test]
    fn captions_do_not_split_numbers() {
        let parts = caption_parts("대조군 평균은 9.95였습니다. 차이는 23.6퍼센트입니다.");
        assert_eq!(parts, vec!["대조군 평균은 9.95였습니다.", "차이는 23.6퍼센트입니다."]);
    }

    #[test]
    fn timeline_adds_scenes_up() {
        let p = parse(&answer("세포"), &["ko"], &images()).unwrap();
        let (timing, total) = timeline(&p, "ko", &[Some(5.0), Some(2.0), None, Some(1.0)]);
        assert_eq!(timing[0], (0.0, 6.2, Some(5.0)));
        assert_eq!(timing[1].0, 6.2);
        assert!(timing.iter().all(|(_, d, _)| *d >= MIN_SCENE));
        assert!((total - timing.iter().map(|t| t.1).sum::<f64>()).abs() < 0.01);
    }

    #[test]
    fn tts_job_has_one_line_per_scene() {
        let p = parse(&answer("세포"), &["ko", "en"], &images()).unwrap();
        let job = tts_job(&p, "en", "M1");
        assert_eq!(job["lines"].as_array().unwrap().len(), 4);
        assert_eq!(job["lines"][1]["text"], "Twenty percent larger.");
        assert_eq!(job["lines"][0]["id"], "s1");
    }
}
