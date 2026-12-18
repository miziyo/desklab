//! Item 4-42: the retro look's fonts, vendored so they show without the internet.
//! VT323 (the green screens) and IBM Plex Mono 400/600 (labels), latin subsets from
//! npm @fontsource 5.1.1, both under the SIL Open Font License 1.1 (texts in web/vendor/fonts).

use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response};

const FONTS: &[(&str, &[u8])] = &[
    ("vt323-latin-400-normal.woff2", include_bytes!("../web/vendor/fonts/vt323-latin-400-normal.woff2")),
    ("ibm-plex-mono-latin-400-normal.woff2", include_bytes!("../web/vendor/fonts/ibm-plex-mono-latin-400-normal.woff2")),
    ("ibm-plex-mono-latin-600-normal.woff2", include_bytes!("../web/vendor/fonts/ibm-plex-mono-latin-600-normal.woff2")),
];

/// One font by file name; anything else is not found.
pub fn font(name: &str) -> Response {
    match FONTS.iter().find(|(n, _)| *n == name) {
        Some((_, body)) => {
            let mut resp = body.into_response();
            let h = resp.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("font/woff2"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400"));
            resp
        }
        None => axum::http::StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn fonts_are_woff2() {
        for (n, b) in super::FONTS {
            assert_eq!(&b[..4], b"wOF2", "{n}");
        }
        assert_eq!(super::font("nope.woff2").status(), axum::http::StatusCode::NOT_FOUND);
        assert_eq!(super::font("vt323-latin-400-normal.woff2").status(), axum::http::StatusCode::OK);
    }
}
