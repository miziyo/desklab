//! Item 63: KaTeX 0.16.11 (npm katex, MIT), vendored so chat math renders offline.
//! The page loads it only when a message holds math. Only the woff2 fonts are kept;
//! the stylesheet was trimmed to name only those.

use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response};

pub const JS: &[u8] = include_bytes!("../web/vendor/katex/katex.min.js");
pub const CSS: &[u8] = include_bytes!("../web/vendor/katex/katex.min.css");

macro_rules! fonts {
    ($($n:literal),* $(,)?) => {
        const FONTS: &[(&str, &[u8])] = &[$(($n, include_bytes!(concat!("../web/vendor/katex/fonts/", $n, ".woff2")))),*];
    };
}
fonts!("KaTeX_AMS-Regular", "KaTeX_Caligraphic-Bold", "KaTeX_Caligraphic-Regular", "KaTeX_Fraktur-Bold", "KaTeX_Fraktur-Regular", "KaTeX_Main-Bold", "KaTeX_Main-BoldItalic", "KaTeX_Main-Italic", "KaTeX_Main-Regular", "KaTeX_Math-BoldItalic", "KaTeX_Math-Italic", "KaTeX_SansSerif-Bold", "KaTeX_SansSerif-Italic", "KaTeX_SansSerif-Regular", "KaTeX_Script-Regular", "KaTeX_Size1-Regular", "KaTeX_Size2-Regular", "KaTeX_Size3-Regular", "KaTeX_Size4-Regular", "KaTeX_Typewriter-Regular");

fn cached(body: &'static [u8], kind: &'static str) -> Response {
    let mut resp = body.into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400"));
    resp
}

pub fn js() -> Response { cached(JS, "text/javascript; charset=utf-8") }
pub fn css() -> Response { cached(CSS, "text/css; charset=utf-8") }

/// One font by file name (`KaTeX_Main-Regular.woff2`); anything else is not found.
pub fn font(name: &str) -> Response {
    let stem = name.strip_suffix(".woff2").unwrap_or("");
    match FONTS.iter().find(|(n, _)| *n == stem) {
        Some((_, body)) => cached(body, "font/woff2"),
        None => axum::http::StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_font_the_stylesheet_names_is_served() {
        let css = std::str::from_utf8(super::CSS).unwrap();
        let names: Vec<&str> = css.split("url(fonts/").skip(1).map(|s| &s[..s.find(')').unwrap()]).collect();
        assert_eq!(names.len(), 20);
        for n in names {
            assert_eq!(super::font(n).status(), 200, "{n}");
        }
        assert_eq!(super::font("../katex.min.js").status(), 404);
    }
}
