//! Ported from `org.hisp.dhis.webapi.controller.UserDatastoreController` (partial).
//!
//! | Java handler | Mapping | Status |
//! |---|---|---|
//! | `getNamespaces` | `GET /api/userDataStore` | ported |
//! | `getKeysInNamespace`, `getKeysInNamespaceLegacy` | `GET /api/userDataStore/{namespace}[/keys]` | ported |
//! | `getEntries` | `GET /api/userDataStore/{namespace}?fields=` | ported, see [`super::datastore_query`] |
//! | `getEntry`, `addEntry`, `putUserValue`, `deleteEntry` | `/api/userDataStore/{namespace}/{key}` | ported |
//! | `deleteNamespace` | `DELETE /api/userDataStore/{namespace}` | ported |
//!
//! Entries belong to one user; there is neither sharing nor a namespace protection. Nothing is
//! audited and no deletion recorded. Java's: encrypted values, an entry without a value, and all
//! that Java refuses, except for what is not there.
//!
//! Measured against Java at the pinned ref (ci/e2e/compare-datastore.py).

use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use dhis_auth::CurrentUser;
use dhis_core_model::java::number::spring_integer;
use dhis_core_model::java::{json, time};
use dhis_core_model::uid::generate_uid;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use http_body_util::BodyExt;
use serde::de::IgnoredAny;
use sqlx::PgConnection;

use super::datastore_query::{DatastoreQuery, Table};
use super::me_controller::json_only;
use super::metadata_object::NotPorted;
use super::metadata_object::write::{Operation, check_request};
use crate::cache_invalidation::Change;
use crate::http::web_message::WebMessage;
use crate::http::{fallback, json_response};
use crate::params::Params;
use crate::{AppState, Authenticated};

const TABLE: Table = Table {
    key: "userkey",
    value: "jbvalue",
};
const PATH: &str = "/api/userDataStore";
const CLASS: &str = "org.hisp.dhis.userdatastore.UserDatastoreEntry";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/userDataStore", get(get_namespaces))
        .route(
            "/api/userDataStore/{namespace}",
            get(get_keys).delete(delete_namespace),
        )
        .route(
            "/api/userDataStore/{namespace}/{key}",
            get(get_entry)
                .post(add_entry)
                .put(put_entry)
                .delete(delete_entry),
        )
}

/// Whether the path is one of this controller, which has to know who the user is.
pub fn is_path(normalized_path: &str) -> bool {
    (normalized_path.strip_prefix(PATH))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn db(e: sqlx::Error) -> NotPorted {
    tracing::warn!(error = %e, "user data store query failed");
    NotPorted("database")
}

/// What Java refuses because of a value of the client's: it gives the reason.
fn refused(e: sqlx::Error) -> NotPorted {
    tracing::debug!(error = %e, "user data store change refused");
    NotPorted("database refuses the value")
}

fn answer(result: Result<Response, NotPorted>) -> Response {
    result.unwrap_or_else(|NotPorted(reason)| fallback(reason))
}

/// `ContextUtils#setNoStore`, as Spring Security's headers leave it.
fn no_store(mut response: Response) -> Response {
    let value = HeaderValue::from_static("no-cache, no-store, max-age=0, must-revalidate");
    response.headers_mut().insert(header::CACHE_CONTROL, value);
    response
}

/// `WebMessageUtils#ok` and `#created`, of a handler that `produces` JSON.
fn done(status: StatusCode, message: &str) -> Response {
    let reason = match status {
        StatusCode::CREATED => "Created",
        _ => "OK",
    };
    let mut response = json_response(format!(
        r#"{{"httpStatus":"{reason}","httpStatusCode":{},"status":"OK","message":{}}}"#,
        status.as_u16(),
        json::string_literal(message)
    ));
    *response.status_mut() = status;
    response
}

/// What matters of a request besides its path and body.
struct Asked {
    /// Whether JSON may be answered.
    json: bool,
    params: Params,
    headers: HeaderMap,
}

impl Asked {
    fn of(req: &Request) -> Self {
        Self {
            json: json_only(req),
            params: Params::parse(req.uri().query()),
            headers: req.headers().clone(),
        }
    }
}

/// A parameter given at most once. Java joins several texts with commas.
fn single<'a>(params: &'a Params, name: &str) -> Result<Option<&'a str>, NotPorted> {
    match &params.all(name)[..] {
        [] => Ok(None),
        [value] => Ok(Some(value)),
        _ => Err(NotPorted("parameter given twice")),
    }
}

/// `getUser`: whose entries, and the id of the one who asks.
async fn users(
    connection: &mut PgConnection,
    user: &CurrentUser,
    params: &Params,
) -> Result<(i64, i64), NotPorted> {
    let identity = (user.identity.as_ref()).ok_or(NotPorted("session identity unknown"))?;
    let other = single(params, "username")?.filter(|name| !name.trim().is_empty());
    if other.is_some() && user.is_super() != Some(true) {
        return Err(NotPorted("entries of another user"));
    }
    let mut ids = [0; 2];
    for (id, name) in ids
        .iter_mut()
        .zip([other.unwrap_or(&identity.username), &identity.username])
    {
        *id = sqlx::query_scalar("select userinfoid from userinfo where username = $1")
            .bind(name)
            .fetch_optional(&mut *connection)
            .await
            .map_err(db)?
            .ok_or(NotPorted("unknown user"))?;
    }
    Ok((ids[0], ids[1]))
}

/// A list of texts, or `None` for a namespace without entries.
async fn list(
    state: &AppState,
    user: &CurrentUser,
    namespace: Option<&str>,
    asked: &Asked,
) -> Result<Response, NotPorted> {
    if !asked.json {
        return Err(NotPorted("content negotiation"));
    }
    let params = &asked.params;
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let mut connection = pool.acquire().await.map_err(db)?;
    let (owner, _) = users(&mut connection, user, params).await?;
    let found: Vec<String> = match namespace {
        None => {
            sqlx::query_scalar("select distinct namespace from userkeyjsonvalue where userid = $1")
                .bind(owner)
        }
        Some(namespace) => sqlx::query_scalar(
            "select userkey from userkeyjsonvalue where userid = $1 and namespace = $2",
        )
        .bind(owner)
        .bind(namespace),
    }
    .fetch_all(&mut *connection)
    .await
    .map_err(db)?;
    Ok(no_store(match namespace {
        Some(namespace) if found.is_empty() => no_namespace(namespace),
        _ => json_response(json::to_string(&found)),
    }))
}

/// `getEntries`
async fn entries(
    state: &AppState,
    user: &CurrentUser,
    namespace: &str,
    asked: &Asked,
) -> Result<Response, NotPorted> {
    if !asked.json {
        return Err(NotPorted("content negotiation"));
    }
    let query = DatastoreQuery::parse(&asked.params)?;
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let mut connection = pool.acquire().await.map_err(db)?;
    let (owner, _) = users(&mut connection, user, &asked.params).await?;
    let from = "from userkeyjsonvalue where userid = $1 and namespace = $2";
    let json = (query.answer(&mut connection, &TABLE, from, Some(owner), namespace)).await?;
    Ok(no_store(json_response(json)))
}

fn no_namespace(namespace: &str) -> Response {
    WebMessage::not_found(format!("Namespace not found: '{namespace}'")).into_response()
}

fn no_entry(namespace: &str, key: &str) -> Response {
    let message = format!("Key '{key}' not found in namespace '{namespace}'");
    WebMessage::not_found(message).into_response()
}

async fn get_namespaces(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    req: Request,
) -> Response {
    answer(list(&state, &user, None, &Asked::of(&req)).await)
}

async fn get_keys(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    path: Result<Path<String>, PathRejection>,
    req: Request,
) -> Response {
    let Ok(Path(namespace)) = path else {
        return fallback("path variable");
    };
    let asked = Asked::of(&req);
    if !asked.params.all("fields").is_empty() {
        return answer(entries(&state, &user, &namespace, &asked).await);
    }
    answer(list(&state, &user, Some(&namespace), &Asked::of(&req)).await)
}

async fn get_entry(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    path: Result<Path<(String, String)>, PathRejection>,
    req: Request,
) -> Response {
    let Ok(Path((namespace, key))) = path else {
        return fallback("path variable");
    };
    if key == "keys" {
        return answer(list(&state, &user, Some(&namespace), &Asked::of(&req)).await);
    }
    answer(entry(&state, &user, &namespace, &key, &Asked::of(&req)).await)
}

async fn entry(
    state: &AppState,
    user: &CurrentUser,
    namespace: &str,
    key: &str,
    asked: &Asked,
) -> Result<Response, NotPorted> {
    if !asked.json {
        return Err(NotPorted("content negotiation"));
    }
    let params = &asked.params;
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let mut connection = pool.acquire().await.map_err(db)?;
    let (owner, _) = users(&mut connection, user, params).await?;
    let row: Option<(Option<String>, Option<bool>)> = sqlx::query_as(
        "select jbvalue::text, encrypted from userkeyjsonvalue \
         where userid = $1 and namespace = $2 and userkey = $3",
    )
    .bind(owner)
    .bind(namespace)
    .bind(key)
    .fetch_optional(&mut *connection)
    .await
    .map_err(db)?;
    match row {
        None => Ok(no_entry(namespace, key)),
        Some((Some(value), Some(false))) => Ok(json_response(value)),
        Some((_, Some(false))) => Err(NotPorted("entry without a value")),
        Some(_) => Err(NotPorted("encrypted entry")),
    }
}

/// What a request does to one entry or, without a key, to a namespace.
enum Write {
    Add(String),
    Put(Option<String>),
    Delete,
}

async fn add_entry(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    path: Result<Path<(String, String)>, PathRejection>,
    req: Request,
) -> Response {
    let Ok(Path((namespace, key))) = path else {
        return fallback("path variable");
    };
    let (asked, value) = match value(req, Operation::Create).await {
        Ok((asked, Some(value))) => (asked, value),
        Ok((_, None)) => return fallback("payload: none"),
        Err(NotPorted(reason)) => return fallback(reason),
    };
    answer(
        write(
            &state,
            &user,
            &namespace,
            Some(&key),
            Write::Add(value),
            &asked,
        )
        .await,
    )
}

async fn put_entry(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    path: Result<Path<(String, String)>, PathRejection>,
    req: Request,
) -> Response {
    let Ok(Path((namespace, key))) = path else {
        return fallback("path variable");
    };
    let (asked, value) = match value(req, Operation::Replace).await {
        Ok(read) => read,
        Err(NotPorted(reason)) => return fallback(reason),
    };
    answer(
        write(
            &state,
            &user,
            &namespace,
            Some(&key),
            Write::Put(value),
            &asked,
        )
        .await,
    )
}

async fn delete_entry(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    path: Result<Path<(String, String)>, PathRejection>,
    req: Request,
) -> Response {
    let Ok(Path((namespace, key))) = path else {
        return fallback("path variable");
    };
    let asked = Asked::of(&req);
    answer(write(&state, &user, &namespace, Some(&key), Write::Delete, &asked).await)
}

async fn delete_namespace(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    path: Result<Path<String>, PathRejection>,
    req: Request,
) -> Response {
    let Ok(Path(namespace)) = path else {
        return fallback("path variable");
    };
    let asked = Asked::of(&req);
    answer(write(&state, &user, &namespace, None, Write::Delete, &asked).await)
}

/// The body, if it is JSON, and the request without it.
async fn value(req: Request, operation: Operation) -> Result<(Asked, Option<String>), NotPorted> {
    check_request(operation, req.headers(), None)?;
    let asked = Asked::of(&req);
    let body = req
        .into_body()
        .collect()
        .await
        .map_err(|_| NotPorted("body"))?;
    let text = String::from_utf8(body.to_bytes().into()).map_err(|_| NotPorted("body"))?;
    let value = (!text.is_empty()).then_some(text);
    if let Some(text) = &value {
        serde_json::from_str::<IgnoredAny>(text).map_err(|_| NotPorted("payload: not JSON"))?;
    }
    Ok((asked, value))
}

/// `toJsonbPath`: `foo.bar.[0]` becomes `{foo,bar,0}`.
fn jsonb_path(path: &str) -> String {
    let mut out = String::new();
    let mut rest = path;
    while let Some(start) = rest.find('[') {
        let (before, from) = rest.split_at(start);
        out.push_str(before);
        let digits = from[1..].bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && from[1 + digits..].starts_with(']') {
            out.push(',');
            out.push_str(&from[1..=digits]);
            rest = &from[digits + 2..];
        } else {
            out.push('[');
            rest = &from[1..];
        }
    }
    out.push_str(rest);
    format!("{{{}}}", out.replace('.', ",").replace(",,", ","))
}

/// `HibernateUserDatastoreStore#updateEntry` for a value: `$1` the id, `$2` the value, `$3` the
/// path, `$4` the size. Only the value changes, not when or by whom the entry was updated.
fn update_sql(value: bool, path: bool, roll: bool) -> &'static str {
    match (value, path, roll) {
        (false, ..) => {
            "update userkeyjsonvalue set jbvalue = jsonb_set(jbvalue, cast($3 as text[]), \
             'null', false) where userkeyjsonvalueid = $1"
        }
        (true, false, false) => {
            "update userkeyjsonvalue set jbvalue = cast($2 as jsonb) where userkeyjsonvalueid = $1"
        }
        (true, true, false) => {
            "update userkeyjsonvalue set jbvalue = jsonb_set(jbvalue, cast($3 as text[]), \
             cast($2 as jsonb), false) where userkeyjsonvalueid = $1"
        }
        (true, false, true) => {
            "update userkeyjsonvalue set jbvalue = case jsonb_typeof(jbvalue) \
               when 'null' then to_jsonb(array[cast($2 as jsonb)]) \
               when 'array' then case when $4::int < 0 or jsonb_array_length(jbvalue) >= $4::int \
                 then (jbvalue - 0) || to_jsonb(array[cast($2 as jsonb)]) \
                 else jbvalue || to_jsonb(array[cast($2 as jsonb)]) end \
               else cast($2 as jsonb) end \
             where userkeyjsonvalueid = $1"
        }
        (true, true, true) => {
            "update userkeyjsonvalue set jbvalue = \
             case jsonb_typeof(jsonb_extract_path(jbvalue, variadic cast($3 as text[]))) \
               when 'array' then jsonb_set(jbvalue, cast($3 as text[]), \
                 case when $4::int < 0 or jsonb_array_length(jsonb_extract_path(jbvalue, variadic cast($3 as text[]))) >= $4::int \
                   then jsonb_extract_path(jbvalue, variadic cast($3 as text[])) - 0 \
                   else jsonb_extract_path(jbvalue, variadic cast($3 as text[])) end \
                 || to_jsonb(array[cast($2 as jsonb)]), false) \
               when 'string' then jsonb_set(jbvalue, cast($3 as text[]), cast($2 as jsonb)) \
               when 'number' then jsonb_set(jbvalue, cast($3 as text[]), cast($2 as jsonb)) \
               when 'object' then jsonb_set(jbvalue, cast($3 as text[]), cast($2 as jsonb)) \
               when 'boolean' then jsonb_set(jbvalue, cast($3 as text[]), cast($2 as jsonb)) \
               else jsonb_set(jbvalue, cast($3 as text[]), to_jsonb(array[cast($2 as jsonb)])) end \
             where userkeyjsonvalueid = $1"
        }
    }
}

async fn write(
    state: &AppState,
    user: &CurrentUser,
    namespace: &str,
    key: Option<&str>,
    change: Write,
    asked: &Asked,
) -> Result<Response, NotPorted> {
    if !asked.json {
        return Err(NotPorted("content negotiation"));
    }
    if matches!(change, Write::Delete) {
        check_request(Operation::Delete, &asked.headers, None)?;
    }
    let params = &asked.params;
    if !matches!(change, Write::Delete)
        && !matches!(single(params, "encrypt")?, None | Some("false"))
    {
        return Err(NotPorted("encrypted entry"));
    }
    let invalidation = (state.invalidation.as_ref()).ok_or(NotPorted("writes are Java's"))?;
    if !invalidation.has_listener().await {
        return Err(NotPorted("no Java server listens for changes"));
    }
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let mut tx = pool.begin().await.map_err(db)?;
    let (owner, by) = users(&mut tx, user, params).await?;
    let found: Vec<i64> = sqlx::query_scalar(
        "select userkeyjsonvalueid from userkeyjsonvalue where userid = $1 and namespace = $2 \
         and ($3::text is null or userkey = $3) order by userkeyjsonvalueid for update",
    )
    .bind(owner)
    .bind(namespace)
    .bind(key)
    .fetch_all(&mut *tx)
    .await
    .map_err(db)?;

    let (announce, ids, response) = match (change, key) {
        (Write::Delete, None) if found.is_empty() => return Ok(no_namespace(namespace)),
        (Write::Delete, Some(key)) if found.is_empty() => return Ok(no_entry(namespace, key)),
        (Write::Delete, key) => {
            delete(&mut tx, &found).await?;
            let message = match key {
                None => format!("Namespace deleted: '{namespace}'"),
                Some(key) => format!("Key '{key}' deleted from the namespace '{namespace}'."),
            };
            (Change::Delete, found, done(StatusCode::OK, &message))
        }
        (Write::Add(_) | Write::Put(_), None) => return Err(NotPorted("no key")),
        (Write::Add(_), Some(_)) if !found.is_empty() => return Err(NotPorted("key exists")),
        (Write::Put(value), Some(key)) if !found.is_empty() => {
            let roll = match single(params, "roll")? {
                None => None,
                Some(roll) => spring_integer(roll).map_err(|_| NotPorted("roll"))?,
            };
            let path = single(params, "path")?.filter(|path| !path.is_empty());
            if value.is_none() && path.is_none() {
                delete(&mut tx, &found).await?;
            } else {
                sqlx::query(update_sql(value.is_some(), path.is_some(), roll.is_some()))
                    .bind(found[0])
                    .bind(value)
                    .bind(path.map(jsonb_path))
                    .bind(roll)
                    .execute(&mut *tx)
                    .await
                    .map_err(refused)?;
            }
            let message = format!("Key updated: '{key}'");
            (Change::Update, found, done(StatusCode::OK, &message))
        }
        (change, Some(key)) => {
            let value = match change {
                Write::Add(value) => Some(value),
                Write::Put(value) => value,
                Write::Delete => None,
            };
            let id = insert(&mut tx, owner, by, namespace, key, value).await?;
            let message = format!("Key '{key}' in namespace '{namespace}' created.");
            (
                Change::Insert,
                vec![id],
                done(StatusCode::CREATED, &message),
            )
        }
    };
    tx.commit().await.map_err(db)?;
    for id in ids {
        invalidation.publish(announce, CLASS, id).await;
    }
    Ok(response)
}

async fn delete(tx: &mut PgConnection, ids: &[i64]) -> Result<(), NotPorted> {
    sqlx::query("delete from userkeyjsonvalue where userkeyjsonvalueid = any($1)")
        .bind(ids)
        .execute(tx)
        .await
        .map_err(db)?;
    Ok(())
}

async fn insert(
    tx: &mut PgConnection,
    owner: i64,
    by: i64,
    namespace: &str,
    key: &str,
    value: Option<String>,
) -> Result<i64, NotPorted> {
    sqlx::query_scalar(
        "insert into userkeyjsonvalue (userkeyjsonvalueid, uid, created, lastupdated, \
         lastupdatedby, userid, namespace, userkey, encrypted, jbvalue) values \
         (nextval('hibernate_sequence'), $1, $2::timestamp, $2::timestamp, $3, $4, $5, $6, false, \
         cast($7 as jsonb)) returning userkeyjsonvalueid",
    )
    .bind(generate_uid())
    .bind(time::format_iso_millis(time::now_millis()))
    .bind(by)
    .bind(owner)
    .bind(namespace)
    .bind(key)
    .bind(value)
    .fetch_one(tx)
    .await
    .map_err(refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_as_java_makes_them() {
        assert_eq!(jsonb_path("foo.bar.[0]"), "{foo,bar,0}");
        assert_eq!(jsonb_path("n.l[0]"), "{n,l,0}");
        assert_eq!(jsonb_path("a[x].b[1"), "{a[x],b[1}");
        assert_eq!(jsonb_path("[2]"), "{,2}");
    }

    #[test]
    fn which_paths() {
        assert!(is_path("/api/userDataStore") && is_path("/api/userDataStore/a/b"));
        assert!(!is_path("/api/userDataStores") && !is_path("/api/dataStore"));
    }
}
