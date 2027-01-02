//! Ported from `org.hisp.dhis.webapi.controller.user.MeController` (partial).
//!
//! | Java handler | Mapping | Status |
//! |---|---|---|
//! | `getAuthorities` | `GET /api/me/{authorization,authorities}` | ported |
//! | `hasAuthority` | `GET /api/me/{authorization,authorities}/{authority}` | ported |
//! | `getSettings` | `GET /api/me/settings` | ported |
//! | `getSetting` | `GET /api/me/settings/{key}` | ported |
//! | `getCurrentUser` | `GET /api/me` | ported |
//! | the rest | | Java |
//!
//! Both the authorities and the user settings are per-session state in Java. They come from the
//! delegated authentication call (`/api/me?fields=...,authorities,settings`), which Java answers
//! from the same session state (see [`dhis_auth::CurrentUser::settings`]).
//!
//! Behaviour measured against Java at the pinned ref (corpus/phase2/me.jsonl).

use std::collections::HashSet;
use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, Request, State};
use axum::response::Response;
use axum::routing::get;
use dhis_auth::delegated::AuthCookies;
use dhis_auth::{Impersonation, JsonMembers};
use dhis_config::ConfigurationKey;
use dhis_core_model::java::hash::{Construction, hash_set_order};
use dhis_core_model::java::json;
use dhis_core_model::locale::Locale;
use dhis_core_model::settings::is_confidential;
use http::{HeaderValue, header};

use super::metadata_object::NotPorted;
use super::metadata_object::me::{MeRequest, current_user};
use crate::http::negotiation::{Representation, choose};
use crate::http::{RequestContext, fallback};
use crate::params::Params;
use crate::{AppState, Authenticated};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/me", get(get_current_user))
        .route("/api/me/authorities", get(get_authorities))
        .route("/api/me/authorization", get(get_authorities))
        .route("/api/me/authorities/{authority}", get(has_authority))
        .route("/api/me/authorization/{authority}", get(has_authority))
        .route("/api/me/settings", get(get_settings))
        .route("/api/me/settings/{key}", get(get_setting))
}

/// Every handler here `produces = application/json`.
pub(super) fn json_only(req: &Request) -> bool {
    choose(
        req.headers(),
        req.extensions().get::<RequestContext>(),
        &[Representation::Json],
    ) == Some(Representation::Json)
}

fn json_response(body: String, cache_control: Option<&'static str>) -> Response {
    let mut r = crate::http::json_response(body);
    if let Some(cc) = cache_control {
        r.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(cc));
    }
    r
}

/// `getAuthorities`: `UserDetails#getAllAuthorities()`, a `new HashSet<>(Set.copyOf(...))`, so
/// the order is the hash table's. The delegated authentication call fetched this very set from
/// the session (`/api/me/authorities`), so its order is Java's; re-deriving the hash order keeps
/// it (a stable sort of an already ordered set) and checks it.
async fn get_authorities(Authenticated(user): Authenticated, req: Request) -> Response {
    if !json_only(&req) {
        return fallback("content negotiation");
    }
    let Some(authorities) = &user.authorities else {
        return fallback("no authorities");
    };
    let Some(order) = hash_set_order(
        authorities.iter().map(String::as_str),
        Construction::Presized,
    ) else {
        return fallback("treeified hash bin");
    };
    json_response(json::to_string(&order), Some("no-store"))
}

/// `hasAuthority`: `UserDetails#isAuthorized(authority)`.
async fn has_authority(
    Authenticated(user): Authenticated,
    authority: Result<Path<String>, PathRejection>,
    req: Request,
) -> Response {
    if !json_only(&req) {
        return fallback("content negotiation");
    }
    let Ok(Path(authority)) = authority else {
        return fallback("path variable");
    };
    let body = match user.is_authorized(&authority) {
        Some(true) => "true",
        Some(false) => "false",
        None => return fallback("no authorities"),
    };
    json_response(body.into(), Some("no-store"))
}

/// The current user's settings for this request (`with_request_locale` applied).
struct CurrentSettings<'a> {
    snapshot: &'a JsonMembers,
}

impl CurrentSettings<'_> {
    /// `asJson(key)` of a non-confidential key, as JSON text; `None` when that depends on raw
    /// values the snapshot does not show.
    fn value(&self, key: &str) -> Option<String> {
        if let Some(v) = self.snapshot.get(key) {
            return Some(v.to_string());
        }
        // Every stored non-confidential key is in the snapshot, so this key has no value and no
        // default: `""`. Without the `key` prefix, Java (`indexOf`) looks up `key<Name>` and would
        // render its raw value, which the snapshot does not show; that is only known to be absent
        // when `key<Name>` is not in the snapshot and not confidential. The empty key throws in
        // Java unless the user has no settings stored at all, which is not known either.
        if key.starts_with("key") {
            return Some("\"\"".into());
        }
        let first = key.chars().next()?;
        if !first.is_ascii() {
            // Character.toUpperCase on a UTF-16 unit is not modelled.
            return None;
        }
        let prefixed = format!("key{}{}", first.to_ascii_uppercase(), &key[1..]);
        (self.snapshot.get(&prefixed).is_none() && !is_confidential(&prefixed))
            .then(|| "\"\"".into())
    }
}

/// Java writes setting keys into the JSON verbatim (measured: `a\b` comes out raw, `"` and
/// control characters make it fail with a 500), so only keys that need no escaping are handled.
pub(super) fn verbatim_key(key: &str) -> bool {
    !key.chars().any(|c| c == '"' || c == '\\' || c < ' ')
}

/// `UserSettings#toJson(confidential, keys)`: the members in Java's order, values as JSON text.
fn settings_members<S: AsRef<str>>(
    settings: &CurrentSettings<'_>,
    keys: Option<&[S]>,
    confidential: bool,
) -> Result<Vec<(String, String)>, &'static str> {
    let order: Vec<&str> = match keys {
        // All keys, in the order Java produced them for this session (the override replaces a
        // key that is always present, so the order is unchanged).
        None => settings.snapshot.keys().collect(),
        // `new HashSet<>(filter)`, minus confidential keys unless they are wanted.
        Some(keys) => hash_set_order(keys.iter().map(AsRef::as_ref), Construction::Presized)
            .ok_or("treeified hash bin")?,
    };
    let mut members = Vec::with_capacity(order.len());
    for key in order {
        if keys.is_some() && is_confidential(key) {
            if confidential {
                return Err("confidential user setting");
            }
            continue;
        }
        if !verbatim_key(key) {
            return Err("setting key needs escaping");
        }
        let value = settings.value(key).ok_or("user setting value")?;
        members.push((key.to_string(), value));
    }
    Ok(members)
}

/// The keys of `settings[...]` in `fields` as `getCurrentUser` finds them: the text up to the next
/// `]`, split at commas. `Ok(None)` without one; an error where Java fails or may fail.
fn settings_keys(fields: &str) -> Result<Option<Vec<&str>>, &'static str> {
    const START: &str = "settings[";
    let Some(start) = fields.find(START) else {
        return Ok(None);
    };
    let rest = &fields[start + START.len()..];
    let end = rest.find(']').ok_or("unclosed settings keys")?;
    let mut keys: Vec<&str> = rest[..end].split(',').collect();
    // String#split drops trailing empty strings
    while keys.last().is_some_and(|k| k.is_empty()) {
        keys.pop();
    }
    let distinct: HashSet<&str> = keys.iter().copied().collect();
    if keys.is_empty() || keys.contains(&"") || distinct.len() != keys.len() {
        // StringIndexOutOfBoundsException, or `Set.of` with duplicates
        return Err("settings keys");
    }
    Ok(Some(keys))
}

/// `getCurrentUser`.
async fn get_current_user(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    params: Params,
    req: Request,
) -> Response {
    if !json_only(&req) {
        return fallback("content negotiation");
    }
    // bound to GetObjectParams, but not used
    if !matches!(
        params.all("defaults").as_slice(),
        [] | ["INCLUDE"] | ["EXCLUDE"]
    ) {
        return fallback("defaults parameter");
    }
    let Some(db) = &state.db else {
        return fallback("no database");
    };
    let mut fields = params.all("fields").join(",");
    if fields.is_empty() {
        fields.push('*');
    }
    let Some(snapshot) = &user.settings else {
        return fallback("no user settings snapshot");
    };
    let current = CurrentSettings { snapshot };
    let settings = match settings_keys(&fields)
        .and_then(|keys| settings_members(&current, keys.as_deref(), keys.is_some()))
    {
        Ok(m) => object(&m),
        Err(reason) => return fallback(reason),
    };
    let Some(locale) = current
        .value("keyDbLocale")
        .and_then(|v| serde_json::from_str::<String>(&v).ok())
        .and_then(|l| Locale::parse(&l).ok())
    else {
        return fallback("locale");
    };
    // Without the feature nobody can switch users. With it, who did is in the session, and who
    // may depends on the address Java sees: only Java knows.
    let impersonation = if state
        .config
        .is_enabled(ConfigurationKey::SWITCH_USER_FEATURE_ENABLED)
    {
        let headers = req.headers().clone();
        let cookies = req
            .extensions()
            .get::<AuthCookies>()
            .cloned()
            .unwrap_or_default();
        let Some(java) = &state.java else {
            return fallback("impersonation unknown");
        };
        drop(req);
        match java.fetch_impersonation(&headers, &cookies.0).await {
            Some(i) => i,
            None => return fallback("impersonation unknown"),
        }
    } else {
        drop(req);
        Impersonation::default()
    };
    let written = settings.clone();
    let request = MeRequest {
        fields: &fields,
        locale,
        settings,
        impersonation,
    };
    match current_user(db, &user, request).await {
        Ok(body) => crate::http::json_text_response(around(&body, &written)),
        Err(NotPorted(reason)) => fallback(reason),
    }
}

/// What Jackson writes around the settings has its escapes, the settings have their own.
fn around(body: &str, settings: &str) -> String {
    let escaped = |part: &str| {
        String::from_utf8(crate::http::escape_supplementary(part.into())).expect("still UTF-8")
    };
    match body.split_once(settings) {
        Some((before, after)) => format!("{}{settings}{}", escaped(before), escaped(after)),
        None => escaped(body),
    }
}

/// The settings of the session, or these of them, as a JSON object without confidential ones.
pub(super) fn settings_json(
    user: &dhis_auth::CurrentUser,
    keys: Option<&[String]>,
) -> Result<String, &'static str> {
    let snapshot = user.settings.as_ref().ok_or("no user settings snapshot")?;
    let members = settings_members(&CurrentSettings { snapshot }, keys, false)?;
    Ok(object(&members))
}

fn object(members: &[(String, String)]) -> String {
    let members: Vec<String> = (members.iter())
        .map(|(key, value)| format!("\"{key}\":{value}"))
        .collect();
    format!("{{{}}}", members.join(","))
}

/// `getSettings`: `toJson(false)`, or `toJson(false, key)` for a non-empty `key` set.
async fn get_settings(
    Authenticated(user): Authenticated,
    params: Params,
    req: Request,
) -> Response {
    if !json_only(&req) {
        return fallback("content negotiation");
    }
    let keys = params.string_set("key").filter(|keys| !keys.is_empty());
    match settings_json(&user, keys.as_deref()) {
        Ok(body) => {
            let mut r = crate::http::json_text_response(body);
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-cache, private"),
            );
            r
        }
        Err(reason) => fallback(reason),
    }
}

/// `getSetting`: `toJson(false, Set.of(key)).get(key)`; a confidential key is absent from that
/// object, so the result is `null`.
async fn get_setting(
    Authenticated(user): Authenticated,
    key: Result<Path<String>, PathRejection>,
    req: Request,
) -> Response {
    if !json_only(&req) {
        return fallback("content negotiation");
    }
    let Ok(Path(key)) = key else {
        return fallback("path variable");
    };
    let Some(snapshot) = &user.settings else {
        return fallback("no user settings snapshot");
    };
    if !verbatim_key(&key) {
        return fallback("setting key needs escaping");
    }
    let body = if is_confidential(&key) {
        "null".to_string()
    } else {
        match (CurrentSettings { snapshot }).value(&key) {
            Some(v) => v,
            None => return fallback("user setting value"),
        }
    };
    crate::http::json_text_response(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_keep_their_characters() {
        let settings = r#"{"keyStyle":"😀"}"#;
        let body = format!(r#"{{"name":"😀","settings":{settings},"z":"😀"}}"#);
        let expected = r#"{"name":"\uD83D\uDE00","settings":{"keyStyle":"😀"},"z":"\uD83D\uDE00"}"#;
        assert_eq!(around(&body, settings), expected);
        assert_eq!(around("\"😀\"", settings), r#""\uD83D\uDE00""#);
    }

    #[test]
    fn keys_of_settings_fields() {
        assert_eq!(settings_keys("id,settings"), Ok(None));
        assert_eq!(
            settings_keys("id,settings[a,b],name"),
            Ok(Some(vec!["a", "b"]))
        );
        assert_eq!(settings_keys("settings[a,]"), Ok(Some(vec!["a"])));
        for f in ["settings[]", "settings[a", "settings[a,a]", "settings[,a]"] {
            assert!(settings_keys(f).is_err(), "{f}");
        }
    }
}
