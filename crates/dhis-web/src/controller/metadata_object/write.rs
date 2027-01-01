//! `AbstractCrudController#postJsonObject`, `#putJsonObject` and `#deleteObject`: creating,
//! replacing and deleting one metadata object.
//!
//! Java runs these through its metadata import (`DefaultObjectBundleService`: preheat, validation
//! checks, hooks, commit). Rust only takes a request it can carry out completely and without
//! error: whatever would be refused, or needs something not ported, goes to Java untouched, before
//! anything is written. So Java still words every error, and only successful answers and the
//! written rows have to be reproduced (ADR 0010, ADR 0011).

use std::collections::BTreeMap;

use axum::routing::{delete, post, put};
use dhis_config::ConfigurationKey as K;
use dhis_core_model::java::{json, time};
use dhis_core_model::uid::{generate_uid, is_valid_uid};
use dhis_query::attribute_flags::{ATTRIBUTE, OBJECT_TYPES, flag_sql};
use http::{HeaderMap, StatusCode};
use http_body_util::BodyExt;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use sqlx::postgres::PgArguments;
use sqlx::{Arguments, AssertSqlSafe, PgConnection};

use super::*;
use crate::cache_invalidation::{CacheInvalidation, Change};

/// The types Rust writes: no import hook, no deletion handler and no property beyond the kinds in
/// [`Column`]. With each, the properties that are primitives in Java: absent or `null` in the
/// payload they are 0, not missing.
pub const WRITE_TYPES: &[(&str, &[&str])] = &[("constant", &["value"])];

pub fn routes() -> Router<Arc<AppState>> {
    let mut r = Router::new();
    for (singular, _) in WRITE_TYPES {
        let schema = registered::by_singular(singular).expect("registered schema");
        let endpoint = schema.controller_path();
        r = r
            .route(
                &format!("/api{endpoint}"),
                post(
                    move |state: State<Arc<AppState>>, user: Authenticated, req: Request| {
                        handle(state, user, None, req, schema, Change::Insert)
                    },
                ),
            )
            .route(
                &format!("/api{endpoint}/{{uid}}"),
                put(
                    move |state: State<Arc<AppState>>,
                          user: Authenticated,
                          uid: Path<String>,
                          req: Request| {
                        handle(state, user, Some(uid.0), req, schema, Change::Update)
                    },
                ),
            )
            .route(
                &format!("/api{endpoint}/{{uid}}"),
                delete(
                    move |state: State<Arc<AppState>>,
                          user: Authenticated,
                          uid: Path<String>,
                          req: Request| {
                        handle(state, user, Some(uid.0), req, schema, Change::Delete)
                    },
                ),
            );
    }
    r
}

/// The column of a property that is written as it stands in the payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    Text,
    Double,
}

/// A property of [`WRITE_TYPES`] with a column of its own.
#[derive(Debug)]
struct Field {
    property: &'static Property,
    /// The member of the payload (`Property#name`).
    name: &'static str,
    column: &'static str,
    kind: Column,
    primitive: bool,
}

/// The persisted properties every type has, written by rule rather than from the payload alone.
const COMMON: &[&str] = &[
    "id",
    "created",
    "lastUpdated",
    "createdBy",
    "lastUpdatedBy",
    "sharing",
    "translation",
    "attributeValues",
];

struct Target {
    schema: &'static RegisteredSchema,
    entity: &'static Entity,
    table: &'static str,
    id_column: &'static str,
    fields: Vec<Field>,
}

impl Target {
    fn of(schema: &'static RegisteredSchema) -> Result<Self, NotPorted> {
        let entity = hibernate::entity(&schema.klass)
            .filter(|e| e.is_plain_class())
            .ok_or(NotPorted("mapping shape"))?;
        let primitives = WRITE_TYPES
            .iter()
            .find(|(s, _)| *s == schema.singular)
            .map_or(&[][..], |(_, p)| *p);
        let mut fields = Vec::new();
        for p in schema.properties.iter().filter(|p| p.persisted) {
            if COMMON.contains(&p.name.as_str()) {
                continue;
            }
            let field_name = p.field_name.as_deref().unwrap_or(&p.name);
            let column = entity
                .properties
                .get(field_name)
                .filter(|m| m.kind == "property" && !m.formula && m.column_table.is_none())
                .and_then(|m| m.column.as_deref());
            let kind = match p.klass.as_deref() {
                Some("java.lang.String") => Column::Text,
                Some("java.lang.Double") => Column::Double,
                _ => return Err(NotPorted("property type")),
            };
            let (Some(column), true, true) = (column, p.owner, p.simple && p.writable) else {
                return Err(NotPorted("property mapping"));
            };
            fields.push(Field {
                property: p,
                name: &p.name,
                column,
                kind,
                primitive: primitives.contains(&p.name.as_str()),
            });
        }
        Ok(Self {
            schema,
            entity,
            table: entity.table.as_deref().ok_or(NotPorted("table"))?,
            id_column: &entity.id.as_ref().ok_or(NotPorted("id"))?.column,
            fields,
        })
    }

    fn column(&self, field: &str) -> Result<&'static str, NotPorted> {
        self.entity
            .properties
            .get(field)
            .and_then(|m| m.column.as_deref())
            .ok_or(NotPorted("unmapped column"))
    }
}

/// The members of a JSON object in document order, duplicates included, with their exact text.
struct Members(Vec<(String, Box<RawValue>)>);

impl<'de> serde::Deserialize<'de> for Members {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Members;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Members, A::Error> {
                let mut out = Vec::new();
                while let Some(e) = m.next_entry()? {
                    out.push(e);
                }
                Ok(Members(out))
            }
        }
        d.deserialize_map(V)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Stored {
    Text(Option<String>),
    Double(f64),
}

/// What a payload says, as far as it is stored.
#[derive(Debug, Default)]
struct Payload {
    uid: Option<String>,
    created: Option<i64>,
    /// By property name.
    values: BTreeMap<&'static str, Stored>,
    sharing: Option<dhis_acl::Sharing>,
    /// `{"locale","property","value"}` each, without duplicates.
    translations: Vec<Value>,
}

/// `EmptyStringToNullStdDeserializer`, for JSON strings and `null` only.
fn string(raw: &RawValue) -> Result<Option<String>, NotPorted> {
    let s: Option<String> =
        serde_json::from_str(raw.get()).map_err(|_| NotPorted("payload: not a string"))?;
    if s.as_ref().is_some_and(|s| s.contains('\0')) {
        return Err(NotPorted("payload: NUL character"));
    }
    Ok(s.filter(|s| !s.is_empty()))
}

/// The date format the API writes (`ParseDateStdDeserializer` reads more).
fn date(raw: &RawValue) -> Result<Option<i64>, NotPorted> {
    let Some(s) = string(raw)? else {
        return if raw.get() == "null" {
            Ok(None)
        } else {
            Err(NotPorted("payload: date"))
        };
    };
    let millis =
        time::parse_local_date_time(&s, &time::SYSTEM_TZ).ok_or(NotPorted("payload: date"))?;
    if time::format_iso_millis(millis) != s {
        return Err(NotPorted("payload: date"));
    }
    Ok(Some(millis))
}

/// A reference to a user or the like that is not stored: only checked to be one Java can read.
fn ignored_reference(raw: &RawValue) -> Result<(), NotPorted> {
    let v: Option<BTreeMap<String, Value>> =
        serde_json::from_str(raw.get()).map_err(|_| NotPorted("payload: reference"))?;
    let known = ["id", "code", "name", "displayName", "username"];
    let plain = v.iter().flatten().all(|(k, v)| {
        known.contains(&k.as_str()) && (v.is_null() || v.as_str().is_some_and(|s| !s.is_empty()))
    });
    plain.then_some(()).ok_or(NotPorted("payload: reference"))
}

/// `Sharing`; `None` when it is `null`.
fn sharing(raw: &RawValue) -> Result<Option<dhis_acl::Sharing>, NotPorted> {
    let bad = NotPorted("payload: sharing");
    let v: Option<BTreeMap<String, Value>> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
    let Some(mut v) = v else { return Ok(None) };
    let mut text = |name: &str| match v.remove(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s).filter(|s| !s.is_empty())),
        Some(_) => Err(bad),
    };
    let (owner, public) = (text("owner")?, text("public")?);
    let mut accesses = |name: &str| -> Result<Vec<(String, Option<String>)>, NotPorted> {
        let map = match v.remove(name) {
            None => return Ok(Vec::new()),
            Some(Value::Object(m)) => m,
            Some(_) => return Err(bad),
        };
        map.into_iter()
            .map(|(key, a)| {
                let (id, access) = (a["id"].as_str(), a["access"].as_str());
                match (id, access) {
                    (Some(id), Some(access)) if id == key && dhis_acl::is_valid(access) => {
                        Ok((key, Some(access.to_string())))
                    }
                    _ => Err(bad),
                }
            })
            .collect()
    };
    let (users, user_groups) = (accesses("users")?, accesses("userGroups")?);
    Ok(Some(dhis_acl::Sharing {
        owner,
        public,
        users,
        user_groups,
    }))
}

/// `Set<Translation>`: equal ones collapse, and `TranslationsCheck` must have nothing to say.
fn translations(raw: &RawValue) -> Result<Vec<Value>, NotPorted> {
    let bad = NotPorted("payload: translations");
    let v: Option<Vec<BTreeMap<String, Value>>> =
        serde_json::from_str(raw.get()).map_err(|_| bad)?;
    let mut seen: BTreeMap<(String, String), String> = BTreeMap::new();
    for t in v.unwrap_or_default() {
        let get = |name: &str| {
            t.get(name)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && !s.contains('\0'))
                .ok_or(bad)
        };
        let locale = Locale::parse(get("locale")?).map_err(|_| bad)?.to_string();
        let (property, value) = (get("property")?.to_string(), get("value")?.to_string());
        if let Some(other) = seen.insert((locale, property), value.clone())
            && other != value
        {
            return Err(NotPorted("payload: contradicting translations"));
        }
    }
    Ok(seen
        .into_iter()
        .map(|((l, p), v)| serde_json::json!({"locale": l, "property": p, "value": v}))
        .collect())
}

/// Reads the payload of `target`'s type. Members Java ignores are ignored; members it reads but
/// Rust does not store must not say anything.
fn payload(target: &Target, body: &[u8]) -> Result<Payload, NotPorted> {
    let text = std::str::from_utf8(body).map_err(|_| NotPorted("payload: not UTF-8"))?;
    let Members(members) =
        serde_json::from_str(text).map_err(|_| NotPorted("payload: not a JSON object"))?;
    let mut out = Payload::default();
    for (name, raw) in &members {
        let is_null = raw.get() == "null";
        if let Some(f) = target.fields.iter().find(|f| f.name == name) {
            let value = match f.kind {
                Column::Text => Stored::Text(string(raw)?),
                Column::Double if is_null && f.primitive => Stored::Double(0.0),
                Column::Double => {
                    // a JSON number: Java reads the same nearest double
                    let n: f64 = Some(raw.get())
                        .filter(|t| t.starts_with(|c: char| c == '-' || c.is_ascii_digit()))
                        .and_then(|t| t.parse().ok())
                        .filter(|n: &f64| n.is_finite())
                        .ok_or(NotPorted("payload: not a number"))?;
                    Stored::Double(n)
                }
            };
            out.values.insert(f.name, value);
            continue;
        }
        match name.as_str() {
            "id" => out.uid = string(raw)?,
            "created" => out.created = date(raw)?,
            "lastUpdated" => {
                date(raw)?;
            }
            "createdBy" | "lastUpdatedBy" => ignored_reference(raw)?,
            "sharing" => out.sharing = sharing(raw)?,
            "translations" => out.translations = translations(raw)?,
            "attributeValues" if is_null || raw.get().replace(char::is_whitespace, "") == "[]" => {}
            "attributeValues" => return Err(NotPorted("payload: attribute values")),
            "user" if is_null => {}
            "user" => return Err(NotPorted("payload: user")),
            "href" | "formName" => {
                string(raw)?;
            }
            "access" => {
                // `Access`: booleans, and `data`
                let v: Option<BTreeMap<String, Value>> =
                    serde_json::from_str(raw.get()).map_err(|_| NotPorted("payload: access"))?;
                let flags = |v: &Value| v.is_boolean() || v.is_null();
                if !v
                    .iter()
                    .flatten()
                    .all(|(k, v)| flags(v) || (k == "data" && v.is_object()))
                {
                    return Err(NotPorted("payload: access"));
                }
            }
            other => match target.schema.properties.iter().find(|p| {
                p.name == other
                    || p.collection_name.as_deref() == Some(other)
                    || p.field_name.as_deref() == Some(other)
            }) {
                // computed ones cannot be set
                Some(p) if p.writable => return Err(NotPorted("payload: property")),
                _ => {}
            },
        }
    }
    // SchemaCheck
    for f in &target.fields {
        let p = f.property;
        match out.values.get(f.name) {
            None if f.primitive => {
                out.values.insert(f.name, Stored::Double(0.0));
            }
            None | Some(Stored::Text(None)) if p.required => {
                return Err(NotPorted("payload: required property missing"));
            }
            None => {
                out.values.insert(f.name, Stored::Text(None));
            }
            Some(Stored::Text(None)) => {}
            Some(Stored::Text(Some(s))) => {
                let length = s.encode_utf16().count() as f64;
                let blank = p.required && s.chars().all(|c| c.is_whitespace() || c.is_control());
                if blank
                    || p.length.is_some_and(|max| length > max as f64)
                    || p.min.is_some_and(|min| length < min)
                    || p.max.is_some_and(|max| length > max)
                {
                    return Err(NotPorted("payload: invalid value"));
                }
            }
            Some(Stored::Double(n)) => {
                if p.min.is_some_and(|min| *n < min) || p.max.is_some_and(|max| *n > max) {
                    return Err(NotPorted("payload: invalid value"));
                }
            }
        }
    }
    Ok(out)
}

/// Whether a write needs something else of Java's than its answer: what listens to changes there.
fn check_settings(state: &AppState) -> Result<&CacheInvalidation, NotPorted> {
    let invalidation = state
        .invalidation
        .as_ref()
        .ok_or(NotPorted("no cache invalidation"))?;
    let c = &state.config;
    // MetadataObject is @Auditable; `audit.metadata = DISABLED` switches its scope off
    let audit = c.is_enabled(K::AUDIT_LOGGER)
        || c.is_enabled(K::AUDIT_DATABASE)
        || !c
            .get_property(K::ARTEMIS_MODE)
            .is_none_or(|m| m.eq_ignore_ascii_case("EMBEDDED"));
    let scope_off = c
        .get_property(K::AUDIT_METADATA_MATRIX)
        .is_some_and(|m| m.trim() == "DISABLED");
    if audit && !scope_off {
        return Err(NotPorted("metadata audit"));
    }
    if c.is_enabled(K::EVENT_HOOKS_ENABLED) {
        return Err(NotPorted("event hooks"));
    }
    Ok(invalidation)
}

/// What about the request itself could make Java answer differently.
fn check_request(
    change: Change,
    headers: &HeaderMap,
    query: Option<&str>,
) -> Result<(), NotPorted> {
    // CrossOriginRequestFilter (requests with an `Origin` never come here)
    if headers.get_all("sec-fetch-site").iter().any(|v| {
        !v.as_bytes().eq_ignore_ascii_case(b"same-origin")
            && !v.as_bytes().eq_ignore_ascii_case(b"none")
    }) {
        return Err(NotPorted("cross-site request"));
    }
    if change != Change::Delete {
        let json = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                let v = v.to_ascii_lowercase().replace(' ', "");
                v == "application/json" || v == "application/json;charset=utf-8"
            });
        if !json {
            return Err(NotPorted("content type"));
        }
        // MetadataImportParams: only what changes nothing for these three operations
        for (name, value) in form_urlencoded::parse(query.unwrap_or("").as_bytes()) {
            match (&*name, &*value) {
                ("importReportMode", "ERRORS" | "FULL" | "DEBUG") | ("mergeMode", _) => {}
                _ => return Err(NotPorted("import parameters")),
            }
        }
    } else if query.is_some_and(|q| !q.is_empty()) {
        return Err(NotPorted("parameters"));
    }
    Ok(())
}

async fn handle(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    uid: Option<String>,
    req: Request,
    schema: &'static RegisteredSchema,
    change: Change,
) -> Response {
    if !json_requested(&req) {
        return fallback("content negotiation");
    }
    let parts = RequestParts::of(&req);
    let Ok(body) = req.into_body().collect().await else {
        return fallback("body");
    };
    match write(&state, &user, uid, &parts, &body.to_bytes(), schema, change).await {
        Ok(r) => r,
        Err(NotPorted(reason)) => fallback(reason),
    }
}

fn db(e: sqlx::Error) -> NotPorted {
    tracing::debug!("metadata write: {e}");
    NotPorted("database")
}

#[allow(clippy::too_many_arguments)]
async fn write(
    state: &AppState,
    user: &CurrentUser,
    uid: Option<String>,
    parts: &RequestParts,
    body: &[u8],
    schema: &'static RegisteredSchema,
    change: Change,
) -> Result<Response, NotPorted> {
    let invalidation = check_settings(state)?;
    check_request(change, &parts.headers, parts.query.as_deref())?;
    if uid.as_deref().is_some_and(|u| !is_valid_uid(u)) {
        return Err(NotPorted("not an object id"));
    }
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let target = Target::of(schema)?;
    let payload = match change {
        Change::Delete => None,
        _ => Some(payload(&target, body)?),
    };
    let identity = user
        .identity
        .as_ref()
        .ok_or(NotPorted("session identity unknown"))?;
    let acl_user = dhis_acl::User {
        superuser: user.is_super() == Some(true),
        uid: &identity.uid,
        group_ids: &identity.group_ids,
        authorities: user
            .authorities
            .as_ref()
            .ok_or(NotPorted("no authorities"))?,
    };
    if !invalidation.has_listener().await {
        return Err(NotPorted("no Java server listens for changes"));
    }

    // Dropped without a commit, the transaction leaves nothing behind for Java to trip over.
    let mut tx = pool.begin().await.map_err(db)?;
    let (id, uid) = match (uid, payload) {
        (None, Some(p)) => insert(&mut tx, &target, &acl_user, p).await?,
        (Some(uid), p) => {
            let persisted = lock(&mut tx, &target, &acl_user, &uid).await?;
            match p {
                Some(p) => update(&mut tx, &target, &acl_user, &persisted, p).await?,
                None => {
                    if !dhis_acl::can_delete(&acl_user, schema, &persisted.sharing) {
                        return Err(NotPorted("not allowed"));
                    }
                    let sql = format!(
                        "delete from {} where {} = $1",
                        target.table, target.id_column
                    );
                    sqlx::query(AssertSqlSafe(sql))
                        .bind(persisted.id)
                        .execute(&mut *tx)
                        .await
                        .map_err(db)?;
                }
            }
            (persisted.id, uid)
        }
        (None, None) => return Err(NotPorted("not an object id")),
    };
    tx.commit().await.map_err(db)?;
    invalidation.publish(change, &schema.klass, id).await;
    Ok(answer(change, schema, &uid, parts))
}

/// `postObject`/`objectReport`: the `ObjectReport` of an import without errors.
fn answer(change: Change, schema: &RegisteredSchema, uid: &str, parts: &RequestParts) -> Response {
    let (status, name) = match change {
        Change::Insert => (StatusCode::CREATED, "Created"),
        _ => (StatusCode::OK, "OK"),
    };
    let mut r = json_response(format!(
        r#"{{"httpStatus":"{name}","httpStatusCode":{},"status":"OK","response":{{"uid":{},"klass":"{}","errorReports":[],"responseType":"ObjectReport"}}}}"#,
        status.as_u16(),
        json::string_literal(uid),
        schema.klass
    ));
    *r.status_mut() = status;
    if change == Change::Insert {
        let location = format!(
            "{}/api{}/{uid}",
            crate::http::paths::context_path(&parts.headers),
            schema.controller_path()
        );
        if let Ok(v) = HeaderValue::from_str(&location) {
            r.headers_mut().insert(header::LOCATION, v);
        }
    }
    r
}

struct Persisted {
    id: i64,
    sharing: dhis_acl::Sharing,
    /// `createdBy`.
    creator: Option<String>,
}

/// `getEntity`: the object, if the user can read it; locked until the transaction ends.
async fn lock(
    tx: &mut PgConnection,
    target: &Target,
    user: &dhis_acl::User<'_>,
    uid: &str,
) -> Result<Persisted, NotPorted> {
    let sql = format!(
        "select e.{id}, e.{sharing}::text, u.uid from {table} e left join userinfo u \
         on u.userinfoid = e.{creator} where e.{uid} = $1 for update of e",
        id = target.id_column,
        sharing = target.column("sharing")?,
        creator = target.column("createdBy")?,
        uid = target.column("uid")?,
        table = target.table,
    );
    let row: Option<(i64, Option<String>, Option<String>)> = sqlx::query_as(AssertSqlSafe(sql))
        .bind(uid)
        .fetch_optional(tx)
        .await
        .map_err(db)?;
    let (id, sharing, creator) = row.ok_or(NotPorted("object not found"))?;
    let sharing = acl_sharing(sharing.as_deref()).ok_or(NotPorted("sharing"))?;
    if !dhis_acl::can_read(user, target.schema, &sharing) {
        return Err(NotPorted("object not found"));
    }
    Ok(Persisted {
        id,
        sharing,
        creator,
    })
}

/// The sharing to store: `preCreateBundleObject` (without public access everything is reset),
/// then `SecurityCheck`/`verifySharing` and the user references of `ReferencesCheck`.
async fn new_sharing(
    tx: &mut PgConnection,
    target: &Target,
    user: &dhis_acl::User<'_>,
    given: Option<dhis_acl::Sharing>,
    owner: Option<&str>,
) -> Result<dhis_acl::Sharing, NotPorted> {
    let schema = target.schema;
    let given = given.unwrap_or_default();
    let (public, private) = (
        dhis_acl::can_make_public(user, schema),
        dhis_acl::can_make_private(user, schema),
    );
    let mut sharing = if given.public.is_some() {
        given
    } else {
        let access = if public {
            "rw------"
        } else {
            dhis_acl::DEFAULT
        };
        dhis_acl::Sharing {
            owner: given.owner,
            public: Some(access.into()),
            ..Default::default()
        }
    };
    let access = sharing.public.as_deref().unwrap_or_default();
    if !dhis_acl::is_valid(access) {
        return Err(NotPorted("payload: sharing"));
    }
    if !user.superuser {
        let mut all = std::iter::once(access).chain(
            (sharing.users.iter())
                .chain(&sharing.user_groups)
                .filter_map(|(_, a)| a.as_deref()),
        );
        if !schema.data_shareable && all.any(|a| &a[2..4] != "--") {
            return Err(NotPorted("data sharing"));
        }
        if schema.implicit_private_authority {
            return Err(NotPorted("implicit private authority"));
        }
        if !(public || private && access == dhis_acl::DEFAULT) {
            return Err(NotPorted("sharing not allowed"));
        }
    }
    let ids = |v: &[(String, Option<String>)]| v.iter().map(|(id, _)| id.clone()).collect();
    let (users, groups): (Vec<String>, Vec<String>) =
        (ids(&sharing.users), ids(&sharing.user_groups));
    if !users.is_empty() || !groups.is_empty() {
        let (u, g): (i64, i64) = sqlx::query_as(
            "select (select count(*) from userinfo where uid = any($1)), \
             (select count(*) from usergroup where uid = any($2))",
        )
        .bind(&users)
        .bind(&groups)
        .fetch_one(tx)
        .await
        .map_err(db)?;
        if (u, g) != (users.len() as i64, groups.len() as i64) {
            return Err(NotPorted("unknown user or group in sharing"));
        }
    }
    if let Some(owner) = owner {
        sharing.owner = Some(owner.to_string());
    }
    Ok(sharing)
}

fn sharing_json(s: &dhis_acl::Sharing) -> Value {
    let accesses = |v: &[(String, Option<String>)]| -> Value {
        v.iter()
            .map(|(id, a)| (id.clone(), serde_json::json!({"id": id, "access": a})))
            .collect::<serde_json::Map<_, _>>()
            .into()
    };
    serde_json::json!({
        "owner": s.owner,
        "public": s.public,
        "users": accesses(&s.users),
        "userGroups": accesses(&s.user_groups),
    })
}

/// The current user's database id, unless an attribute is mandatory for the type
/// (`MandatoryAttributesCheck`; the payload has no attribute values).
async fn prepare_write(
    tx: &mut PgConnection,
    target: &Target,
    user: &dhis_acl::User<'_>,
) -> Result<i64, NotPorted> {
    let attribute = hibernate::entity(ATTRIBUTE).ok_or(NotPorted("not mapped"))?;
    let flag = |t: &str| flag_sql(attribute, "a", t).ok_or(NotPorted("attribute types"));
    let upper = |s: &str| s.replace('_', "").to_ascii_uppercase();
    let constant = OBJECT_TYPES
        .iter()
        .find(|t| upper(t) == upper(&target.schema.singular))
        .ok_or(NotPorted("attribute types"))?;
    let sql = format!(
        "select (select userinfoid from userinfo where uid = $1), \
         exists(select 1 from attribute a where a.mandatory and {})",
        flag(constant)?
    );
    let (id, mandatory): (Option<i64>, bool) = sqlx::query_as(AssertSqlSafe(sql))
        .bind(user.uid)
        .fetch_one(tx)
        .await
        .map_err(db)?;
    if mandatory {
        return Err(NotPorted("mandatory attribute"));
    }
    id.ok_or(NotPorted("current user not found"))
}

/// Columns with their bound values: `$n`, cast where the column's type is not the parameter's.
#[derive(Default)]
struct Assignments {
    columns: Vec<&'static str>,
    values: Vec<String>,
    arguments: PgArguments,
}

impl Assignments {
    fn add<'q, T>(&mut self, column: &'static str, value: T, cast: &str) -> Result<(), NotPorted>
    where
        T: sqlx::Encode<'q, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + 'q,
    {
        self.arguments
            .add(value)
            .map_err(|_| NotPorted("parameter"))?;
        self.columns.push(column);
        self.values.push(format!("${}{cast}", self.arguments.len()));
        Ok(())
    }

    /// What a creation and an update have in common.
    fn payload(
        target: &Target,
        user_id: i64,
        now: i64,
        sharing: &dhis_acl::Sharing,
        translations: &[Value],
        values: BTreeMap<&'static str, Stored>,
    ) -> Result<Self, NotPorted> {
        let mut a = Self::default();
        for f in &target.fields {
            match values.get(f.name) {
                Some(Stored::Double(n)) => a.add(f.column, *n, "")?,
                Some(Stored::Text(s)) => a.add(f.column, s.clone(), "")?,
                None => return Err(NotPorted("payload: property")),
            }
        }
        let timestamp = "::timestamp";
        a.add(
            target.column("lastUpdated")?,
            time::format_iso_millis(now),
            timestamp,
        )?;
        a.add(target.column("lastUpdatedBy")?, user_id, "")?;
        a.add(
            target.column("sharing")?,
            sharing_json(sharing).to_string(),
            "::jsonb",
        )?;
        a.add(
            target.column("translations")?,
            Value::from(translations.to_vec()).to_string(),
            "::jsonb",
        )?;
        a.add(target.column("attributeValues")?, "{}", "::jsonb")?;
        Ok(a)
    }
}

/// `handleCreates` with `IdentifiableObjectBundleHook#preCreate`.
async fn insert(
    tx: &mut PgConnection,
    target: &Target,
    user: &dhis_acl::User<'_>,
    payload: Payload,
) -> Result<(i64, String), NotPorted> {
    if !dhis_acl::can_create(user, target.schema) {
        return Err(NotPorted("not allowed"));
    }
    let uid = payload.uid.unwrap_or_else(generate_uid);
    if !is_valid_uid(&uid) {
        return Err(NotPorted("payload: id"));
    }
    let user_id = prepare_write(tx, target, user).await?;
    let mut sharing = new_sharing(tx, target, user, payload.sharing, None).await?;
    sharing.owner.get_or_insert_with(|| user.uid.to_string());
    let now = now_millis();
    // the controller clears the translations of a new object
    let mut a = Assignments::payload(target, user_id, now, &sharing, &[], payload.values)?;
    a.add(target.column("uid")?, uid.clone(), "")?;
    let created = time::format_iso_millis(payload.created.unwrap_or(now));
    a.add(target.column("created")?, created, "::timestamp")?;
    a.add(target.column("createdBy")?, user_id, "")?;
    let sql = format!(
        "insert into {} ({}, {}) values (nextval('hibernate_sequence'), {}) returning {}",
        target.table,
        target.id_column,
        a.columns.join(", "),
        a.values.join(", "),
        target.id_column
    );
    // UniquenessCheck, for the id too: every unique property has a unique constraint
    let (id,): (i64,) = sqlx::query_as_with(AssertSqlSafe(sql), a.arguments)
        .fetch_one(tx)
        .await
        .map_err(db)?;
    Ok((id, uid))
}

/// `handleUpdates` with `IdentifiableObjectBundleHook#preUpdate` and `DefaultMetadataMergeService`:
/// everything is replaced but the id, the creation and the owner. (The merge ends with
/// `setUser(createdBy)`, which makes the creator the owner whatever the payload says.)
async fn update(
    tx: &mut PgConnection,
    target: &Target,
    user: &dhis_acl::User<'_>,
    persisted: &Persisted,
    payload: Payload,
) -> Result<(), NotPorted> {
    if !dhis_acl::can_update(user, target.schema, &persisted.sharing) {
        return Err(NotPorted("not allowed"));
    }
    let creator = persisted
        .creator
        .as_deref()
        .ok_or(NotPorted("object without creator"))?;
    let user_id = prepare_write(tx, target, user).await?;
    let sharing = new_sharing(tx, target, user, payload.sharing, Some(creator)).await?;
    let mut a = Assignments::payload(
        target,
        user_id,
        now_millis(),
        &sharing,
        &payload.translations,
        payload.values,
    )?;
    a.arguments
        .add(persisted.id)
        .map_err(|_| NotPorted("parameter"))?;
    let set: Vec<String> = (a.columns.iter().zip(&a.values))
        .map(|(c, v)| format!("{c} = {v}"))
        .collect();
    let sql = format!(
        "update {} set {} where {} = ${}",
        target.table,
        set.join(", "),
        target.id_column,
        a.arguments.len()
    );
    sqlx::query_with(AssertSqlSafe(sql), a.arguments)
        .execute(tx)
        .await
        .map_err(db)?;
    Ok(())
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Target {
        Target::of(registered::by_singular("constant").unwrap()).unwrap()
    }

    fn read(json: &str) -> Result<Payload, &'static str> {
        payload(&target(), json.as_bytes()).map_err(|e| e.0)
    }

    #[test]
    fn every_type_can_be_written() {
        for (singular, primitives) in WRITE_TYPES {
            let schema = registered::by_singular(singular).unwrap();
            let target = Target::of(schema).unwrap_or_else(|e| panic!("{singular}: {}", e.0));
            for p in *primitives {
                assert!(target.fields.iter().any(|f| f.name == *p && f.primitive));
            }
            for f in [
                "uid",
                "created",
                "createdBy",
                "lastUpdated",
                "lastUpdatedBy",
            ] {
                assert!(target.column(f).is_ok(), "{singular}: {f}");
            }
        }
    }

    #[test]
    fn stored_values() {
        let p = read(r#"{"name":"a","shortName":"b","code":"","nosuch":[1]}"#).unwrap();
        assert_eq!(p.values["name"], Stored::Text(Some("a".into())));
        assert_eq!(p.values["code"], Stored::Text(None));
        assert_eq!(p.values["value"], Stored::Double(0.0));
        let p = read(r#"{"name":"a","name":"c","shortName":"b","value":1e-3}"#).unwrap();
        assert_eq!(p.values["name"], Stored::Text(Some("c".into())));
        assert_eq!(p.values["value"], Stored::Double(0.001));
    }

    #[test]
    fn what_java_has_to_judge() {
        for (json, reason) in [
            ("[]", "payload: not a JSON object"),
            (r#"{"name":"a"}"#, "payload: required property missing"),
            (r#"{"name":" ","shortName":"b"}"#, "payload: invalid value"),
            (r#"{"name":1,"shortName":"b"}"#, "payload: not a string"),
            (
                r#"{"name":"a","shortName":"b","value":"1"}"#,
                "payload: not a number",
            ),
            (
                r#"{"name":"a","shortName":"b","created":"2020-01-02"}"#,
                "payload: date",
            ),
            (
                r#"{"name":"a","shortName":"b","user":{"id":"x"}}"#,
                "payload: user",
            ),
            (
                r#"{"name":"a\u0000","shortName":"b"}"#,
                "payload: NUL character",
            ),
        ] {
            assert_eq!(read(json).err(), Some(reason), "{json}");
        }
        let long = format!(r#"{{"name":"a","shortName":"{}"}}"#, "😀".repeat(26));
        assert_eq!(read(&long).err(), Some("payload: invalid value"));
    }

    #[test]
    fn import_parameters() {
        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let ok = |h: &HeaderMap, q| check_request(Change::Update, h, q).is_ok();
        assert!(ok(&h, None) && ok(&h, Some("importReportMode=ERRORS&mergeMode=REPLACE")));
        assert!(!ok(&h, Some("importReportMode=ERRORS_NOT_OWNER")));
        assert!(!ok(&h, Some("skipSharing=true")));
        h.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!ok(&h, None));
    }
}
