//! Cross-cutting HTTP behaviour of the Java Web API, ported once and shared by all handlers.

pub mod etag;
pub mod negotiation;
pub mod origin;
pub mod paths;
pub mod rfd;
pub mod security_headers;
pub mod web_message;

use axum::response::{IntoResponse, Response};

/// Marker a handler returns when it cannot produce Java's exact response for this request
/// (an unported branch, an unsupported `Accept`, a CORS request, ...). The gateway then replays
/// the original request to Java. See docs/adr/0004-java-fallback.md.
#[derive(Debug, Clone, Copy)]
pub struct JavaFallback {
    /// Short reason, logged and counted by the gateway.
    pub reason: &'static str,
}

impl IntoResponse for JavaFallback {
    fn into_response(self) -> Response {
        let mut r = http::StatusCode::NOT_IMPLEMENTED.into_response();
        r.extensions_mut().insert(self);
        r
    }
}

pub fn fallback(reason: &'static str) -> Response {
    JavaFallback { reason }.into_response()
}

/// A JSON `@ResponseBody` as Spring's Jackson converter writes it: `application/json;charset=UTF-8`,
/// marked for the reflected-file-download check ([`rfd`]).
///
/// Jackson writes characters outside the BMP as two escapes when it writes bytes, and as they are
/// when it writes a text: for JSON that Java has as a text already, see [`json_text_response`].
pub fn json_response(body: impl Into<Vec<u8>>) -> Response {
    json_text_response(escape_supplementary(body.into()))
}

/// Characters outside the BMP as escaped surrogates. In JSON they occur in strings only.
pub fn escape_supplementary(body: Vec<u8>) -> Vec<u8> {
    // the first byte of four
    if !body.iter().any(|b| *b >= 0xf0) {
        return body;
    }
    let text = match String::from_utf8(body) {
        Ok(text) => text,
        Err(e) => return e.into_bytes(),
    };
    let mut out = String::with_capacity(text.len() + 32);
    for c in text.chars() {
        if c.len_utf16() == 1 {
            out.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04X}"));
            }
        }
    }
    out.into_bytes()
}

/// A JSON response of a text that Java passes on.
pub fn json_text_response(body: impl Into<axum::body::Body>) -> Response {
    let mut r = Response::new(body.into());
    r.headers_mut().insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json;charset=UTF-8"),
    );
    r.extensions_mut().insert(rfd::ConverterWritten);
    r
}

/// What the gateway knows about the request before Java-style normalisation; inserted as a
/// request extension.
#[derive(Debug, Clone, Default)]
pub struct RequestContext {
    /// Path as the client sent it (e.g. `/api/41/system/uid.json/`).
    pub original_path: String,
    /// Registered media-type extension that was stripped (e.g. `json`, `adx.xml`).
    pub extension: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::escape_supplementary;

    #[test]
    fn only_characters_outside_the_bmp_are_escaped() {
        let escaped = |s: &str| String::from_utf8(escape_supplementary(s.into())).unwrap();
        assert_eq!(escaped("\"é\u{2028}\u{ffff}\""), "\"é\u{2028}\u{ffff}\"");
        assert_eq!(escaped("\"x😀𝄞\""), r#""x\uD83D\uDE00\uD834\uDD1E""#);
    }
}
