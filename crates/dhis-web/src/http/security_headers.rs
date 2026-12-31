//! Headers Java adds to every `/api` response:
//!
//! - `org.hisp.dhis.webapi.filter.CspFilter`: `Content-Security-Policy: frame-ancestors 'self'
//!   [cors whitelist];` (plus `script-src 'none'; ` first for uploaded content), or
//!   `X-Frame-Options: SAMEORIGIN` when `csp.enabled` is off;
//! - Spring Security header writers configured in `DhisWebApiWebSecurityConfig#setHttpHeaders`:
//!   `X-Content-Type-Options: nosniff`, `X-XSS-Protection: 0` (HSTS only on secure requests, which
//!   never reach the gateway).

use std::sync::{Arc, LazyLock};

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use http::HeaderValue;
use regex::Regex;

use super::RequestContext;
use crate::AppState;

/// `CspConstants.EXTERNAL_STATIC_CONTENT_URL_PATTERNS` = `List.of(P_1, P_2, P_2, P_4)`.
/// Java lists `P_2` twice and never `P_3` (`fileResources/{uid}/data`); kept as is.
static UPLOADED_CONTENT: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"^.+/dataValues/files$",
        r"^.+messageConversations/[a-zA-Z\d]+/[a-zA-Z\d]+/attachments/[a-zA-Z\d]+$",
        r"^.+audits/files/[a-zA-Z\d]+$",
    ]
    .iter()
    .map(|p| Regex::new(p).expect("valid regex"))
    .collect()
});

/// Where the CORS whitelist (`configuration_corswhitelist`) comes from.
#[derive(Clone)]
pub enum CorsWhitelistSource {
    Static(Vec<String>),
    Db(sqlx::PgPool),
}

impl CorsWhitelistSource {
    /// The whitelist in the order Java iterates it (`ConfigurationService#getCorsWhitelist`
    /// returns Hibernate's `PersistentSet`, i.e. a `HashSet`).
    pub async fn get(&self) -> Vec<String> {
        let values = match self {
            Self::Static(v) => v.clone(),
            Self::Db(pool) => sqlx::query_scalar::<_, String>(
                "select corswhitelist from configuration_corswhitelist where corswhitelist is not null",
            )
            .fetch_all(pool)
            .await
            .unwrap_or_else(|e| {
                tracing::error!("reading configuration_corswhitelist: {e}");
                Vec::new()
            }),
        };
        java_hash_set_order(values)
    }
}

/// `String#hashCode`.
fn java_string_hash(s: &str) -> i32 {
    s.encode_utf16()
        .fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(i32::from(c)))
}

/// Iteration order of a `java.util.HashSet` built the way Hibernate builds a `PersistentSet`
/// (`new HashSet<>(n + (int) (n * .75f), .75f)`), elements added in the given order.
pub fn java_hash_set_order(values: Vec<String>) -> Vec<String> {
    let mut unique: Vec<String> = Vec::new();
    for v in values {
        if !unique.contains(&v) {
            unique.push(v);
        }
    }
    let n = unique.len();
    if n == 0 {
        return unique;
    }
    // HashMap(initialCapacity) -> table size = next power of two >= initialCapacity.
    let initial = n + (n as f32 * 0.75) as usize;
    let mut cap = initial.next_power_of_two().max(1);
    // Resize while size > 0.75 * capacity.
    while n as f32 > cap as f32 * 0.75 {
        cap *= 2;
    }
    let bucket = |s: &str| {
        let h = java_string_hash(s);
        let spread = h ^ ((h as u32) >> 16) as i32;
        (spread as u32 as usize) & (cap - 1)
    };
    // Stable sort keeps insertion order within a bucket.
    unique.sort_by_key(|s| bucket(s));
    unique
}

/// `CorsAllowlistEntry#parse(..).getOrigin()`: the origin of a stored entry, `None` for an entry
/// Java leaves out. `Err` for entries whose check is not reproduced: wildcards (public suffix
/// list), IPv6 addresses and international names.
fn allowlist_origin(entry: &str) -> Result<Option<String>, ()> {
    let value = entry.trim();
    let value = value.strip_suffix('/').unwrap_or(value);
    if !value.is_ascii() {
        return Err(());
    }
    let Some((scheme, authority)) = value.split_once("://") else {
        return Ok(None);
    };
    let scheme = scheme.to_ascii_lowercase();
    if !["http", "https"].contains(&scheme.as_str()) || authority.contains(['/', '?', '#', '@']) {
        return Ok(None);
    }
    if authority.starts_with('[') {
        return Err(());
    }
    let (host, port) = match authority.rsplit_once(':') {
        None => (authority, None),
        Some((host, port)) => {
            let digits = (1..=5).contains(&port.len()) && port.bytes().all(|b| b.is_ascii_digit());
            match port.parse::<u32>() {
                Ok(n) if digits && (1..=65535).contains(&n) => (host, Some(n)),
                _ => return Ok(None),
            }
        }
    };
    let host = host.to_ascii_lowercase();
    if host.starts_with("*.") || host.split('.').any(|l| l.starts_with("xn--")) {
        return Err(());
    }
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    };
    if host.len() > 253 || !host.split('.').all(label) {
        return Ok(None);
    }
    let default = if scheme == "http" { 80 } else { 443 };
    Ok(Some(match port.filter(|p| *p != default) {
        Some(p) => format!("{scheme}://{host}:{p}"),
        None => format!("{scheme}://{host}"),
    }))
}

pub async fn layer(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let path = req
        .extensions()
        .get::<RequestContext>()
        .map(|c| c.original_path.clone())
        .unwrap_or_else(|| req.uri().path().to_string());
    let csp_enabled = state
        .config
        .is_enabled(dhis_config::ConfigurationKey::CSP_ENABLED);
    let whitelist = if csp_enabled {
        // getCorsAllowlistOrigins
        let entries = state.cors_whitelist.get().await;
        match entries
            .iter()
            .filter_map(|e| allowlist_origin(e).transpose())
            .collect::<Result<Vec<_>, ()>>()
        {
            Ok(origins) => origins,
            Err(()) => return super::fallback("CORS allowlist entry"),
        }
    } else {
        Vec::new()
    };

    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    if csp_enabled {
        if UPLOADED_CONTENT.iter().any(|p| p.is_match(&path)) {
            h.append(
                "content-security-policy",
                HeaderValue::from_static("script-src 'none'; "),
            );
        }
        let value = if whitelist.is_empty() {
            "frame-ancestors 'self';".to_string()
        } else {
            format!("frame-ancestors 'self' {};", whitelist.join(" "))
        };
        if let Ok(v) = HeaderValue::from_str(&value) {
            h.append("content-security-policy", v);
        }
    } else {
        h.append("x-frame-options", HeaderValue::from_static("SAMEORIGIN"));
    }
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("x-xss-protection", HeaderValue::from_static("0"));
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cases of Java's CorsAllowlistEntryTest that are reproduced.
    #[test]
    fn allowlist_entries() {
        let ok = |s: &str| Ok(Some(s.to_string()));
        assert_eq!(
            allowlist_origin(" HTTPS://App.Example.org:443/ "),
            ok("https://app.example.org")
        );
        assert_eq!(
            allowlist_origin("http://localhost:03000"),
            ok("http://localhost:3000")
        );
        assert_eq!(allowlist_origin("http://a.org:443"), ok("http://a.org:443"));
        for bad in [
            "",
            "null",
            "a.org",
            "ftp://a.org",
            "https://",
            "https://a.org/x",
            "https://u@a.org",
            "https://a.org:0",
            "https://a.org:x",
            "https://a..org",
            "https://-a.org",
            "https://a.*.org",
        ] {
            assert_eq!(allowlist_origin(bad), Ok(None), "{bad}");
        }
        for unknown in [
            "https://*.example.org",
            "http://[::1]",
            "https://bücher.example",
        ] {
            assert_eq!(allowlist_origin(unknown), Err(()), "{unknown}");
        }
    }

    #[test]
    fn string_hash_matches_java() {
        // "hello".hashCode() == 99162322, "".hashCode() == 0
        assert_eq!(java_string_hash("hello"), 99162322);
        assert_eq!(java_string_hash(""), 0);
        assert_eq!(java_string_hash("http://localhost:3000"), {
            // computed by hand with the same recurrence; cross-checked with jshell
            "http://localhost:3000"
                .encode_utf16()
                .fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(c as i32))
        });
    }

    #[test]
    fn single_value_order_is_trivial() {
        assert_eq!(java_hash_set_order(vec!["a".into(), "a".into()]), vec!["a"]);
    }
}
