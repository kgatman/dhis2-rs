//! Ported from `SystemSettingsController` and `UserSettingsController` of
//! `org.hisp.dhis.webapi.controller` (partial).
//!
//! | Java handler | Mapping | Status |
//! |---|---|---|
//! | `getSystemSettingsJson` | `GET /api/systemSettings` | ported |
//! | `getSystemSettingJson`, `getSystemSettingPlain` | `GET /api/systemSettings/{key}` | ported |
//! | `getSystemSettingTranslation` | `GET /api/systemSettings/{key}?locale=` | ported |
//! | `getAllUserSettings` | `GET /api/userSettings` | ported |
//! | `getUserSettingByKey` | `GET /api/userSettings/{key}` | ported |
//! | everything that writes | | Java |
//!
//! Java keeps the system settings in memory and reads them again only after a write of its own,
//! and the user settings in the session. It would not notice what Rust writes, so writes are
//! Java's. For the same reason a user's own settings come from the session, and those of another
//! user, who may have a session too, are Java's unless `useFallback=false` asks for what is stored.
//!
//! Java's too: confidential settings that have a value, which is encrypted, and all it refuses,
//! except for a setting that does not exist.
//!
//! Measured against Java at the pinned ref (ci/e2e/compare-settings.py).

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use dhis_auth::CurrentUser;
use dhis_core_model::java::hash::{Construction, hash_set_order};
use dhis_core_model::locale::Locale;
use dhis_core_model::settings::{
    SettingDef, SettingValue, Settings, is_confidential, system_definitions, user_definitions,
};
use http::{HeaderMap, HeaderValue, header};

use super::me_controller::{json_only, settings_json, verbatim_key};
use super::metadata_object::NotPorted;
use crate::http::web_message::WebMessage;
use crate::http::{RequestContext, fallback, json_text_response};
use crate::params::Params;
use crate::{AppState, Authenticated};

const SYSTEM: &str = "/api/systemSettings";
const USER: &str = "/api/userSettings";
/// `ContextUtils#noCacheNoStoreMustRevalidate`
const NO_STORE: &str = "no-cache, no-store, must-revalidate";
const PRIVATE: &str = "no-cache, private";
/// The namespace of `DefaultSystemSettingsTranslationService`.
const TRANSLATIONS: &str = "settings-translations";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(SYSTEM, get(get_system_settings))
        .route("/api/systemSettings/{key}", get(get_system_setting))
        .route(USER, get(get_user_settings))
        .route("/api/userSettings/{key}", get(get_user_setting))
}

pub fn is_path(normalized_path: &str) -> bool {
    [SYSTEM, USER].iter().any(|root| {
        (normalized_path.strip_prefix(root)).is_some_and(|r| r.is_empty() || r.starts_with('/'))
    })
}

fn db(e: sqlx::Error) -> NotPorted {
    tracing::error!("reading settings: {e}");
    NotPorted("database error")
}

fn answer(result: Result<Response, NotPorted>) -> Response {
    result.unwrap_or_else(|NotPorted(reason)| fallback(reason))
}

fn cached(mut response: Response, cache_control: &'static str) -> Response {
    (response.headers_mut()).insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    response
}

fn text_response(body: String) -> Response {
    let mut response = Response::new(body.into());
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain;charset=UTF-8"),
    );
    response
}

/// What of JSON and plain text the client prefers. The handlers of both are mapped to the same
/// path, JSON first where the client does not care.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Wanted {
    Json,
    Text,
}

fn wanted(headers: &HeaderMap, context: Option<&RequestContext>) -> Result<Wanted, NotPorted> {
    const UNKNOWN: NotPorted = NotPorted("content negotiation");
    match context.and_then(|c| c.extension.as_deref()) {
        None => {}
        Some("json") => return Ok(Wanted::Json),
        Some(_) => return Err(UNKNOWN),
    }
    let mut accepted = Vec::new();
    for value in headers.get_all(header::ACCEPT) {
        let value = value.to_str().map_err(|_| UNKNOWN)?;
        accepted.extend(value.split(',').map(|t| t.trim().to_ascii_lowercase()));
    }
    accepted.retain(|t| !t.is_empty());
    let known = ["application/json", "text/plain", "*/*"];
    if accepted.iter().any(|t| !known.contains(&&**t)) {
        return Err(UNKNOWN);
    }
    Ok(match accepted.iter().find(|t| *t != "*/*") {
        Some(t) if t == "text/plain" => Wanted::Text,
        _ => Wanted::Json,
    })
}

fn no_setting(key: &str) -> Response {
    WebMessage::not_found(format!("Setting does not exist: {key}")).into_response()
}

/// `Settings#toJson`: these settings, or all with a default or a value. The order of a `HashSet`;
/// Java fills it from a `Set.copyOf`, so that keys in the same bin change places when it restarts.
fn members(
    settings: &Settings,
    definitions: &BTreeMap<String, SettingDef>,
    keys: Option<&[String]>,
    confidential: bool,
) -> Result<String, NotPorted> {
    let (items, construction): (Vec<&str>, _) = match keys {
        Some(keys) => (
            keys.iter().map(String::as_str).collect(),
            Construction::Presized,
        ),
        None => (
            (definitions.keys().map(String::as_str))
                .chain(settings.keys())
                .collect(),
            Construction::Default,
        ),
    };
    let order = hash_set_order(items, construction).ok_or(NotPorted("treeified hash bin"))?;
    let mut out = String::from("{");
    for key in order {
        if !confidential && is_confidential(key) {
            continue;
        }
        if !verbatim_key(key) {
            return Err(NotPorted("setting key needs escaping"));
        }
        if out.len() > 1 {
            out.push(',');
        }
        out.push_str(&format!(
            "\"{key}\":{}",
            value(settings, definitions, key)?.json()
        ));
    }
    out.push('}');
    Ok(out)
}

fn value(
    settings: &Settings,
    definitions: &BTreeMap<String, SettingDef>,
    key: &str,
) -> Result<SettingValue, NotPorted> {
    settings
        .value(definitions, key)
        .ok_or(NotPorted("setting value"))
}

pub(super) async fn system_settings(state: &AppState) -> Result<Settings, NotPorted> {
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    dhis_db::settings::system_settings(pool).await.map_err(db)
}

async fn get_system_settings(
    State(state): State<Arc<AppState>>,
    Authenticated(_): Authenticated,
    params: Params,
    req: Request,
) -> Response {
    if !json_only(&req) {
        return fallback("content negotiation");
    }
    let keys = params.string_set("key").filter(|keys| !keys.is_empty());
    let body = match system_settings(&state).await {
        Ok(s) => members(&s, system_definitions(), keys.as_deref(), keys.is_some()),
        Err(e) => Err(e),
    };
    answer(body.map(|body| cached(json_text_response(body), NO_STORE)))
}

async fn get_system_setting(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    key: Result<Path<String>, PathRejection>,
    params: Params,
    req: Request,
) -> Response {
    let Ok(Path(key)) = key else {
        return fallback("path variable");
    };
    let wanted = match wanted(req.headers(), req.extensions().get()) {
        Ok(wanted) => wanted,
        Err(NotPorted(reason)) => return fallback(reason),
    };
    drop(req);
    answer(system_setting(&state, &user, &key, &params, wanted).await)
}

async fn system_setting(
    state: &AppState,
    user: &CurrentUser,
    key: &str,
    params: &Params,
    wanted: Wanted,
) -> Result<Response, NotPorted> {
    let Some(definition) = system_definitions().get(key) else {
        return match wanted {
            Wanted::Json => Ok(no_setting(key)),
            Wanted::Text => Err(NotPorted("setting does not exist")),
        };
    };
    if definition.confidential && user.is_super() != Some(true) {
        return Err(NotPorted("confidential setting"));
    }
    let locale = match params.all("locale")[..] {
        [] => None,
        [locale] => Some(locale),
        _ => return Err(NotPorted("several locales")),
    };
    let translation = match definition.translatable {
        false => None,
        true => {
            let language = match locale {
                Some(locale) if !locale.is_empty() => locale.to_string(),
                _ => ui_language(user)?,
            };
            in_locale(&translations(state).await?, key, &language)?.filter(|t| !t.is_empty())
        }
    };
    let value = match translation {
        Some(text) => SettingValue::Text(text),
        None => value(&system_settings(state).await?, system_definitions(), key)?,
    };
    let response = match (locale, wanted) {
        // the handler of translations writes a text, whatever the client prefers; for what cannot
        // be translated it does not say that it is one
        (Some(_), _) if definition.translatable => text_response(value.text()),
        (Some(_), Wanted::Json) => json_text_response(value.text()),
        (None, Wanted::Json) => json_text_response(format!("{{\"{key}\":{}}}", value.json())),
        (_, Wanted::Text) => text_response(value.text()),
    };
    Ok(cached(response, NO_STORE))
}

/// `UserSettings.getCurrentSettings().getUserUiLocale().language()`
fn ui_language(user: &CurrentUser) -> Result<String, NotPorted> {
    (user.settings.as_ref())
        .and_then(|s| s.get("keyUiLocale"))
        .and_then(|v| serde_json::from_str::<String>(v).ok())
        .and_then(|l| Locale::parse(&l).ok())
        .map(|l| l.language)
        .ok_or(NotPorted("no user settings snapshot"))
}

/// The translations of each setting: its JSON, and whether it is encrypted.
pub(super) type Translations = BTreeMap<String, (Option<String>, bool)>;

pub(super) async fn translations(state: &AppState) -> Result<Translations, NotPorted> {
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let rows: Vec<(String, Option<String>, bool)> = sqlx::query_as(
        "select namespacekey, jbvalue::text, coalesce(encrypted, false) from keyjsonvalue \
         where namespace = $1",
    )
    .bind(TRANSLATIONS)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    Ok((rows.into_iter()).map(|(k, v, e)| (k, (v, e))).collect())
}

/// `SystemSettingsTranslationService#getSystemSettingTranslation`
pub(super) fn in_locale(
    translations: &Translations,
    key: &str,
    locale: &str,
) -> Result<Option<String>, NotPorted> {
    let text = match translations.get(key) {
        None => return Ok(None),
        Some((Some(text), false)) => text,
        Some(_) => return Err(NotPorted("translations of a setting")),
    };
    // Java looks the locale up as a path in the JSON
    if !(locale.bytes()).all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return Err(NotPorted("locale of a setting"));
    }
    let of_key: BTreeMap<String, String> =
        serde_json::from_str(text).map_err(|_| NotPorted("translations of a setting"))?;
    Ok(of_key.get(locale).cloned())
}

/// Where the settings of a request for user settings are.
enum Source {
    /// The own ones of the session, as Java has written them.
    Session,
    Stored(Settings),
}

async fn source(
    state: &AppState,
    user: &CurrentUser,
    params: &Params,
) -> Result<Result<Source, Response>, NotPorted> {
    let with_system = match params.all("useFallback")[..] {
        [] | ["" | "true"] => true,
        ["false"] => false,
        _ => return Err(NotPorted("useFallback")),
    };
    let one = |name| match params.all(name)[..] {
        [] => Ok(None),
        [value] => Ok(Some(value)),
        _ => Err(NotPorted("several users")),
    };
    let (username, uid) = (one("user")?, one("userId")?);
    // it replaces a setting of the snapshot, not of the session
    if params.first("locale").is_some_and(|l| !l.is_empty()) {
        return Err(NotPorted("request locale"));
    }
    if with_system {
        return match (username, uid) {
            (None, None) => Ok(Ok(Source::Session)),
            _ => Err(NotPorted("settings of another user")),
        };
    }
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let username = match (username, uid) {
        (Some(name), _) => name.to_string(),
        (None, None) => (user.identity.as_ref())
            .map(|i| i.username.to_string())
            .ok_or(NotPorted("session identity unknown"))?,
        (None, Some(uid)) => {
            if user.is_super() != Some(true) {
                return Err(NotPorted("settings of another user"));
            }
            let found: Option<String> =
                sqlx::query_scalar("select username from userinfo where uid = $1")
                    .bind(uid)
                    .fetch_optional(pool)
                    .await
                    .map_err(db)?;
            match found {
                Some(name) => name,
                None => {
                    let message = format!("User with id {uid} could not be found.");
                    return Ok(Err(WebMessage::not_found(message).into_response()));
                }
            }
        }
    };
    let rows: Vec<(String, Option<Vec<u8>>)> = sqlx::query_as(
        "select name, value from usersetting \
         where userinfoid = (select userinfoid from userinfo where username = $1 limit 1)",
    )
    .bind(username)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    let mut settings = Vec::with_capacity(rows.len());
    for (name, value) in rows {
        let value = match value {
            None => None,
            Some(v) => Some(serialized_string(&v).ok_or(NotPorted("stored user setting"))?),
        };
        settings.push((name, value));
    }
    Ok(Ok(Source::Stored(Settings::of(settings))))
}

/// The text of a serialized `java.lang.String`; `None` for anything else, and for what Java
/// writes in another way than UTF-8.
fn serialized_string(bytes: &[u8]) -> Option<String> {
    let rest = bytes.strip_prefix(&[0xac, 0xed, 0, 5, b't'])?;
    let (length, text) = rest.split_at_checked(2)?;
    if usize::from(u16::from_be_bytes([length[0], length[1]])) != text.len() {
        return None;
    }
    String::from_utf8(text.to_vec()).ok()
}

async fn get_user_settings(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    params: Params,
    req: Request,
) -> Response {
    if !json_only(&req) {
        return fallback("content negotiation");
    }
    drop(req);
    let keys = params.string_set("key").filter(|keys| !keys.is_empty());
    let body = match source(&state, &user, &params).await {
        Err(e) => Err(e),
        Ok(Err(refusal)) => return refusal,
        Ok(Ok(Source::Session)) => settings_json(&user, keys.as_deref()).map_err(NotPorted),
        Ok(Ok(Source::Stored(s))) => members(&s, user_definitions(), keys.as_deref(), false),
    };
    answer(body.map(|body| cached(json_text_response(body), PRIVATE)))
}

async fn get_user_setting(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    key: Result<Path<String>, PathRejection>,
    params: Params,
    req: Request,
) -> Response {
    let Ok(Path(key)) = key else {
        return fallback("path variable");
    };
    let wanted = match wanted(req.headers(), req.extensions().get()) {
        Ok(wanted) => wanted,
        Err(NotPorted(reason)) => return fallback(reason),
    };
    drop(req);
    if !user_definitions().contains_key(&key) {
        return match wanted {
            Wanted::Json => no_setting(&key),
            Wanted::Text => fallback("setting does not exist"),
        };
    }
    let text = match source(&state, &user, &params).await {
        Err(e) => Err(e),
        Ok(Err(refusal)) => return refusal,
        Ok(Ok(Source::Session)) => session_text(&user, &key),
        Ok(Ok(Source::Stored(s))) => value(&s, user_definitions(), &key).map(|v| v.text()),
    };
    answer(text.map(|text| cached(text_response(text), PRIVATE)))
}

/// `toJavaString` of a setting of the session
fn session_text(user: &CurrentUser, key: &str) -> Result<String, NotPorted> {
    let written = (user.settings.as_ref())
        .and_then(|s| s.get(key))
        .ok_or(NotPorted("no user settings snapshot"))?;
    match written.starts_with('"') {
        true => serde_json::from_str(written).map_err(|_| NotPorted("user setting value")),
        false => Ok(written.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_serialized_by_java() {
        assert_eq!(
            serialized_string(b"\xac\xed\0\x05t\0\x02fr").as_deref(),
            Some("fr")
        );
        assert_eq!(serialized_string(b"\xac\xed\0\x05t\0\x03fr"), None);
        assert_eq!(serialized_string(b"\xac\xed\0\x05sr\0\x11"), None);
        assert_eq!(serialized_string(b""), None);
    }

    #[test]
    fn json_unless_the_client_prefers_a_text() {
        let of = |accept: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::ACCEPT, accept.parse().unwrap());
            wanted(&headers, None).ok()
        };
        assert_eq!(of("*/*"), Some(Wanted::Json));
        assert_eq!(of("text/plain"), Some(Wanted::Text));
        assert_eq!(of("application/json, text/plain, */*"), Some(Wanted::Json));
        assert_eq!(of("text/*"), None);
        assert_eq!(of("text/html,*/*;q=0.8"), None);
    }

    #[test]
    fn settings_as_json() {
        let settings = Settings::of([("keyUiLocale", Some("fr")), ("unknown", Some("007"))]);
        let keys = ["unknown".to_string(), "keyUiLocale".into(), "x".into()];
        let out = members(&settings, user_definitions(), Some(&keys), false).ok();
        let out: serde_json::Value = serde_json::from_str(&out.unwrap()).unwrap();
        assert_eq!(
            out,
            serde_json::json!({"unknown": 7, "keyUiLocale": "fr", "x": ""})
        );
        assert!(members(&settings, system_definitions(), None, false).is_ok());
    }
}
