//! Requests with an `Origin` (`AllowedOriginMatcher`, `CrossOriginRequestFilter`,
//! `DhisCorsProcessor`), as far as they come from one of this server's own pages: browsers send the
//! header with every write, and for some reads.
//!
//! Whether any other origin is allowed is Java's to say, and so is its refusal.

use http::{HeaderMap, HeaderValue, header};

/// What the `Origin` of a request means for the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// No such header.
    Absent,
    /// The server's own origin: allowed, with CORS headers.
    Own,
    /// `null` from one of this server's own pages: allowed, without CORS headers.
    OwnPage,
    /// To be decided by Java.
    Other,
}

impl Origin {
    pub fn of(headers: &HeaderMap) -> Self {
        let mut origins = headers.get_all(header::ORIGIN).iter();
        let origin = match (origins.next(), origins.next()) {
            (None, _) => return Origin::Absent,
            (Some(origin), None) => origin,
            _ => return Origin::Other,
        };
        if origin == "null" {
            return match single(headers, "sec-fetch-site") {
                Some(Some(site)) if site.eq_ignore_ascii_case("same-origin") => Origin::OwnPage,
                _ => Origin::Other,
            };
        }
        match own_origin(headers) {
            Some(own) if origin == own.as_str() => Origin::Own,
            _ => Origin::Other,
        }
    }

    /// The headers of `DhisCorsProcessor` for an allowed origin.
    pub fn add_headers(self, request: &HeaderMap, response: &mut HeaderMap) {
        if let (Origin::Own, Some(origin)) = (self, request.get(header::ORIGIN)) {
            response.insert(
                header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
                HeaderValue::from_static("true"),
            );
            response.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
            response.append(header::VARY, HeaderValue::from_static("Origin"));
            response.insert(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                HeaderValue::from_static("ETag, Location"),
            );
        }
    }
}

/// The value of a header sent at most once: `None` if it is sent twice or is not text.
fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<Option<&'a str>> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (None, _) => Some(None),
        (Some(v), None) => v.to_str().ok().map(Some),
        _ => None,
    }
}

/// `AllowedOriginMatcher#getSelfOrigin`: the scheme a proxy names, and the `Host` as it is. `None`
/// where that needs more than a plain host name and port: Java decides then.
fn own_origin(headers: &HeaderMap) -> Option<String> {
    let scheme = match single(headers, "x-forwarded-proto")? {
        None => "http",
        Some(s) if s == "http" || s == "https" => s,
        _ => return None,
    };
    let host = single(headers, "host")??;
    let (name, port) = match host.split_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    let plain_name = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    // a default port is left out, or not, depending on the scheme of Java's own connector
    let plain_port = port.is_none_or(|p| {
        !p.starts_with('0')
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u16>().is_ok_and(|p| p != 80 && p != 443)
    });
    (plain_name && plain_port).then(|| format!("{scheme}://{host}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(headers: &[(&'static str, &'static str)]) -> Origin {
        let mut map = HeaderMap::new();
        for (k, v) in headers {
            map.append(*k, HeaderValue::from_static(v));
        }
        Origin::of(&map)
    }

    #[test]
    fn own_origins() {
        let host = ("host", "dhis.example.org");
        assert_eq!(origin(&[host]), Origin::Absent);
        assert_eq!(
            origin(&[host, ("origin", "http://dhis.example.org")]),
            Origin::Own
        );
        assert_eq!(
            origin(&[
                host,
                ("x-forwarded-proto", "https"),
                ("origin", "https://dhis.example.org")
            ]),
            Origin::Own
        );
        assert_eq!(
            origin(&[
                ("host", "localhost:8080"),
                ("origin", "http://localhost:8080")
            ]),
            Origin::Own
        );
        assert_eq!(
            origin(&[host, ("origin", "null"), ("sec-fetch-site", "same-origin")]),
            Origin::OwnPage
        );
    }

    #[test]
    fn anything_else_is_for_java() {
        let host = ("host", "dhis.example.org");
        for headers in [
            &[host, ("origin", "https://dhis.example.org")][..],
            &[host, ("origin", "http://dhis.example.org:8080")],
            &[host, ("origin", "http://dhis.example.org.evil.org")],
            &[host, ("origin", "http://DHIS.example.org")],
            &[host, ("origin", "http://dhis.example.org/")],
            &[host, ("origin", "")],
            &[host, ("origin", "null")],
            &[host, ("origin", "null"), ("sec-fetch-site", "cross-site")],
            &[
                host,
                ("origin", "http://dhis.example.org"),
                ("origin", "http://evil.org"),
            ],
            &[
                host,
                ("host", "evil.org"),
                ("origin", "http://dhis.example.org"),
            ],
            // Java takes the host from `Host` alone
            &[
                host,
                ("x-forwarded-host", "evil.org"),
                ("origin", "http://evil.org"),
            ],
            &[
                host,
                ("x-forwarded-proto", "https,http"),
                ("origin", "https,http://dhis.example.org"),
            ],
            &[("host", "a:443"), ("origin", "http://a:443")],
            &[("host", "a:80"), ("origin", "http://a:80")],
            &[("host", "a@b"), ("origin", "http://a@b")],
            &[("host", ""), ("origin", "http://")],
            &[("origin", "http://")],
        ] {
            assert_eq!(origin(headers), Origin::Other, "{headers:?}");
        }
    }
}
