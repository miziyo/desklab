//! Item 4-62 stage 4: the screen in English or Korean.
//!
//! Korean is the source text everywhere. `web/i18n/en.json` maps it to English: `ui` for the
//! page's own text, `server` for the server's notices. The page translates on its side; the
//! server only picks the language, serves the dictionary and translates push notifications.
//! Agent instructions stay Korean (the agent answers in the language of the user's message).

use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::Value;

pub(crate) const EN_JSON: &str = include_str!("../web/i18n/en.json");

/// The saved choice: "ko", "en" or "auto" (the browser's language). With no choice saved, an
/// install that does not show the setup screen (existing installs, tests, token login) stays
/// Korean; a new install follows the browser until setup saves what it showed.
pub(crate) fn resolve(saved: Option<&str>, setup_needed: bool) -> &'static str {
    match saved {
        Some("ko") => "ko",
        Some("en") => "en",
        Some("auto") => "auto",
        _ if setup_needed => "auto",
        _ => "ko",
    }
}

pub(crate) fn valid_choice(v: &str) -> bool {
    matches!(v, "ko" | "en" | "auto")
}

/// The page with the language filled in. Korean pages do not load the dictionary.
pub(crate) fn page(html: &str, build: &str, lang: &str) -> String {
    let script = if lang == "ko" { String::new() } else { format!("<script src=\"/i18n/en.js?b={build}\"></script>") };
    html.replacen("__LABDESK_LANG__", lang, 1).replacen("<!--LABDESK_I18N-->", &script, 1)
}

/// `/i18n/en.js`: the dictionary as a script, so the page has it before its first line runs.
pub(crate) fn script() -> String {
    format!("window.LABDESK_EN = {EN_JSON};\n")
}

struct Dict {
    exact: HashMap<String, String>,
    /// Templates: literal parts and placeholder numbers, longest literal text first.
    pats: Vec<(Vec<Part>, String)>,
}

enum Part {
    Lit(String),
    Hole(usize),
}

fn dict() -> &'static Dict {
    static D: OnceLock<Dict> = OnceLock::new();
    D.get_or_init(|| {
        let v: Value = serde_json::from_str(EN_JSON).unwrap_or_default();
        let mut exact = HashMap::new();
        let mut pats = Vec::new();
        for section in ["ui", "server"] {
            let Some(map) = v.get(section).and_then(Value::as_object) else { continue };
            for (k, val) in map {
                let Some(en) = val.as_str() else { continue };
                if let Some(parts) = template(k) {
                    if section == "server" {
                        pats.push((parts, en.to_string()));
                    }
                } else {
                    exact.entry(k.clone()).or_insert_with(|| en.to_string());
                }
            }
        }
        let lit_len = |p: &[Part]| p.iter().map(|x| if let Part::Lit(s) = x { s.chars().count() } else { 0 }).sum::<usize>();
        pats.sort_by_key(|(p, _)| std::cmp::Reverse(lit_len(p)));
        Dict { exact, pats }
    })
}

fn hangul(s: &str) -> bool {
    s.chars().any(|c| ('\u{ac00}'..='\u{d7a3}').contains(&c))
}

/// Split "{0}개 파일" into parts. None when the key has no placeholder or no Korean around them.
fn template(key: &str) -> Option<Vec<Part>> {
    let mut parts = Vec::new();
    let mut rest = key;
    let mut holes = false;
    while let Some(i) = rest.find('{') {
        let after = &rest[i + 1..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty() && after[digits.len()..].starts_with('}') {
            if i > 0 {
                parts.push(Part::Lit(rest[..i].to_string()));
            }
            parts.push(Part::Hole(digits.parse().ok()?));
            holes = true;
            rest = &after[digits.len() + 1..];
        } else {
            parts.push(Part::Lit(rest[..=i].to_string()));
            rest = after;
        }
    }
    if !rest.is_empty() {
        parts.push(Part::Lit(rest.to_string()));
    }
    let lit: String = parts.iter().filter_map(|p| if let Part::Lit(s) = p { Some(s.as_str()) } else { None }).collect();
    (holes && hangul(&lit)).then_some(parts)
}

/// Match `text` against `parts`; holes take the shortest text that lets the rest match.
fn matches<'a>(parts: &[Part], text: &'a str, out: &mut Vec<(usize, &'a str)>) -> bool {
    match parts.first() {
        None => text.is_empty(),
        Some(Part::Lit(l)) => text.strip_prefix(l.as_str()).is_some_and(|rest| matches(&parts[1..], rest, out)),
        Some(Part::Hole(n)) => {
            for (i, _) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
                let mark = out.len();
                out.push((*n, &text[..i]));
                if matches(&parts[1..], &text[i..], out) {
                    return true;
                }
                out.truncate(mark);
            }
            false
        }
    }
}

fn line(text: &str, depth: u8) -> String {
    if !hangul(text) || text.len() > 1500 {
        return text.to_string();
    }
    let d = dict();
    if let Some(en) = d.exact.get(text) {
        return en.clone();
    }
    for (parts, en) in &d.pats {
        let mut vals = Vec::new();
        if matches(parts, text, &mut vals) {
            let mut out = en.clone();
            for (n, v) in vals {
                let v = if depth < 2 { line(v, depth + 1) } else { v.to_string() };
                out = out.replacen(&format!("{{{n}}}"), &v, 1);
            }
            return out;
        }
    }
    text.to_string()
}

/// Server text in English, line by line, whole lines only (the page's `sx`).
pub(crate) fn en(text: &str) -> String {
    text.split('\n').map(|l| line(l, 0)).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choice_and_default() {
        assert_eq!(resolve(Some("en"), false), "en");
        assert_eq!(resolve(Some("auto"), false), "auto");
        assert_eq!(resolve(None, false), "ko");
        assert_eq!(resolve(None, true), "auto");
        assert_eq!(resolve(Some("fr"), true), "auto");
    }

    #[test]
    fn page_loads_the_dictionary_only_for_english() {
        let html = "<script>const LANG_SET = '__LABDESK_LANG__';</script><!--LABDESK_I18N-->";
        assert_eq!(page(html, "b1", "ko"), "<script>const LANG_SET = 'ko';</script>");
        assert!(page(html, "b1", "auto").ends_with("<script src=\"/i18n/en.js?b=b1\"></script>"));
    }

    #[test]
    fn dictionary_is_valid_and_templates_match() {
        let v: Value = serde_json::from_str(EN_JSON).expect("en.json parses");
        assert!(v["ui"].is_object() && v["server"].is_object());
        // A path example keeps its backslashes: one written twice showed D:\\data on screen.
        for (ko, en) in ["ui", "server"].iter().flat_map(|s| v[*s].as_object().unwrap()) {
            assert_eq!(ko.matches('\\').count(), en.as_str().unwrap().matches('\\').count(), "{ko}");
        }
        let parts = template("{0}개 파일을 {1}에 저장").unwrap();
        let mut out = Vec::new();
        assert!(matches(&parts, "3개 파일을 D:/x에 저장", &mut out));
        assert_eq!(out, vec![(0, "3"), (1, "D:/x")]);
        assert!(template("{0}: {1}").is_none());
        assert!(template("값 {x}").is_none());
    }

    #[test]
    fn push_texts_have_english() {
        for ko in ["✅ 작업이 끝났습니다", "✋ 승인이 필요합니다", "새 세션"] {
            assert!(!hangul(&en(ko)), "{ko} → {}", en(ko));
        }
        assert_eq!(en("agent text, no Korean"), "agent text, no Korean");
    }
}
