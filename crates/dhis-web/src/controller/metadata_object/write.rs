//! `AbstractCrudController#postJsonObject`, `#putJsonObject`, `#patchObject`, `#deleteObject`,
//! `#setSharing` and `#replaceTranslations`: writing one metadata object.
//!
//! Java runs these through its metadata import (`DefaultObjectBundleService`: preheat, validation
//! checks, hooks, commit). Rust only takes a request it can carry out completely and without
//! error: whatever would be refused, or needs something not ported, goes to Java untouched, before
//! anything is written. So Java still words every error, and only successful answers and the
//! written rows have to be reproduced (ADR 0010, ADR 0011).

use std::collections::BTreeMap;

use axum::routing::{post, put};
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
use crate::metadata_audit::{Audit, AuditType, Sinks};

/// The types Rust writes: no import hook, no deletion handler and no property beyond the kinds in
/// [`Column`]. With each, the properties that are primitives in Java: absent or `null` in the
/// payload they are 0, not missing.
pub const WRITE_TYPES: &[(&str, &[&str])] = &[
    ("constant", &["value"]),
    ("indicatorType", &["factor", "number"]),
];

/// What a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Create,
    Replace,
    Patch,
    Delete,
    Sharing,
    Translations,
}

impl Operation {
    fn change(self) -> Change {
        match self {
            Operation::Create => Change::Insert,
            Operation::Delete => Change::Delete,
            _ => Change::Update,
        }
    }

    fn audit_type(self) -> AuditType {
        match self {
            Operation::Create => AuditType::Create,
            Operation::Delete => AuditType::Delete,
            _ => AuditType::Update,
        }
    }
}

pub fn routes() -> Router<Arc<AppState>> {
    let mut r = Router::new();
    for (singular, _) in WRITE_TYPES {
        let schema = registered::by_singular(singular).expect("registered schema");
        let endpoint = schema.controller_path();
        let on_object = |operation: Operation| {
            move |state: State<Arc<AppState>>,
                  user: Authenticated,
                  uid: Path<String>,
                  req: Request| {
                handle(state, user, Some(uid.0), req, schema, operation)
            }
        };
        r = r
            .route(
                &format!("/api{endpoint}"),
                post(
                    move |state: State<Arc<AppState>>, user: Authenticated, req: Request| {
                        handle(state, user, None, req, schema, Operation::Create)
                    },
                ),
            )
            .route(
                &format!("/api{endpoint}/{{uid}}"),
                put(on_object(Operation::Replace))
                    .patch(on_object(Operation::Patch))
                    .delete(on_object(Operation::Delete)),
            )
            .route(
                &format!("/api{endpoint}/{{uid}}/sharing"),
                put(on_object(Operation::Sharing)),
            )
            .route(
                &format!("/api{endpoint}/{{uid}}/translations"),
                put(on_object(Operation::Translations)),
            );
    }
    r
}

/// Paths only this module serves, for which the gateway must know the session's user as it does
/// for the object itself.
pub fn is_write_path(normalized_path: &str) -> bool {
    ["/sharing", "/translations"].iter().any(|suffix| {
        normalized_path
            .strip_suffix(suffix)
            .is_some_and(is_object_path)
    })
}

/// The column of a property that is written as it stands in the payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    Text,
    Double,
    Int,
    Bool,
}

impl Column {
    /// What a primitive is when nothing is said about it.
    fn zero(self) -> Stored {
        match self {
            Column::Text => Stored::Text(None),
            Column::Double => Stored::Double(0.0),
            Column::Int => Stored::Int(0),
            Column::Bool => Stored::Bool(false),
        }
    }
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
                Some("java.lang.Integer") => Column::Int,
                Some("java.lang.Boolean") => Column::Bool,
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
        self.optional_column(field)
            .ok_or(NotPorted("unmapped column"))
    }

    /// Of `sharing`, `createdBy` and `attributeValues`, which not every type has.
    fn optional_column(&self, field: &str) -> Option<&'static str> {
        (self.entity.properties.get(field)).and_then(|m| m.column.as_deref())
    }

    fn has(&self, field: &str) -> bool {
        self.optional_column(field).is_some()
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
    Int(i32),
    Bool(bool),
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

/// Translations about which `TranslationsCheck` has nothing to say. It checks those of an object
/// as a set, in which equal ones collapse, but those of `replaceTranslations` as the list they are.
fn translations(raw: &RawValue, is_set: bool) -> Result<Vec<Value>, NotPorted> {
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
            && !(is_set && other == value)
        {
            return Err(NotPorted("payload: contradicting translations"));
        }
    }
    Ok(seen
        .into_iter()
        .map(|((l, p), v)| serde_json::json!({"locale": l, "property": p, "value": v}))
        .collect())
}

fn members(body: &[u8]) -> Result<Members, NotPorted> {
    let text = std::str::from_utf8(body).map_err(|_| NotPorted("payload: not UTF-8"))?;
    serde_json::from_str(text).map_err(|_| NotPorted("payload: not a JSON object"))
}

/// One operation of a `JsonPatch`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchOperation {
    op: String,
    path: String,
    #[serde(default, deserialize_with = "present")]
    value: Option<Box<RawValue>>,
}

/// A member that is there, `null` included.
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Box<RawValue>>, D::Error> {
    serde::Deserialize::deserialize(d).map(Some)
}

/// `JsonPatchManager#apply`, for operations on members of the object itself: `add` and `replace`
/// set one, `remove` leaves it out.
fn patched(target: &Target, mut object: Members, body: &[u8]) -> Result<Members, NotPorted> {
    let operations: Vec<PatchOperation> =
        serde_json::from_slice(body).map_err(|_| NotPorted("patch: not understood"))?;
    for o in operations {
        let name = o
            .path
            .strip_prefix('/')
            .filter(|n| {
                target.fields.iter().any(|f| f.name == *n)
                    || ["sharing", "translations"].contains(n)
            })
            .ok_or(NotPorted("patch: path"))?;
        object.0.retain(|(member, _)| member != name);
        match (o.op.as_str(), o.value) {
            ("add" | "replace", Some(value)) => object.0.push((name.to_string(), value)),
            ("remove", None) => {}
            _ => return Err(NotPorted("patch: operation")),
        }
    }
    Ok(object)
}

/// Reads the payload of `target`'s type. Members Java ignores are ignored; members it reads but
/// Rust does not store must not say anything.
fn payload(target: &Target, Members(members): &Members) -> Result<Payload, NotPorted> {
    let mut out = Payload::default();
    for (name, raw) in members {
        let is_null = raw.get() == "null";
        if let Some(f) = target.fields.iter().find(|f| f.name == name) {
            let value = match f.kind {
                Column::Text => Stored::Text(string(raw)?),
                kind if is_null && f.primitive => kind.zero(),
                // Jackson takes text and fractions too
                Column::Int => Stored::Int(
                    serde_json::from_str(raw.get())
                        .map_err(|_| NotPorted("payload: not an integer"))?,
                ),
                Column::Bool => Stored::Bool(
                    serde_json::from_str(raw.get())
                        .map_err(|_| NotPorted("payload: not a boolean"))?,
                ),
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
            "translations" => out.translations = translations(raw, true)?,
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
                out.values.insert(f.name, f.kind.zero());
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
            Some(Stored::Int(n)) => {
                let n = f64::from(*n);
                if p.min.is_some_and(|min| n < min) || p.max.is_some_and(|max| n > max) {
                    return Err(NotPorted("payload: invalid value"));
                }
            }
            Some(Stored::Bool(_)) => {}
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
    if c.is_enabled(K::EVENT_HOOKS_ENABLED) {
        return Err(NotPorted("event hooks"));
    }
    Ok(invalidation)
}

/// What about the request itself could make Java answer differently.
fn check_request(
    operation: Operation,
    headers: &HeaderMap,
    query: Option<&str>,
) -> Result<(), NotPorted> {
    // CrossOriginRequestFilter: the rule for requests without an `Origin`. Those with one only
    // come here from this server's own pages.
    let no_origin = !headers.contains_key(header::ORIGIN);
    if no_origin
        && headers.get_all("sec-fetch-site").iter().any(|v| {
            !v.as_bytes().eq_ignore_ascii_case(b"same-origin")
                && !v.as_bytes().eq_ignore_ascii_case(b"none")
        })
    {
        return Err(NotPorted("cross-site request"));
    }
    if operation != Operation::Delete {
        let expected = match operation {
            Operation::Patch => "application/json-patch+json",
            _ => "application/json",
        };
        let as_expected = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                let v = v.to_ascii_lowercase().replace(' ', "");
                v.strip_suffix(";charset=utf-8").unwrap_or(&v) == expected
            });
        if !as_expected {
            return Err(NotPorted("content type"));
        }
    }
    // MetadataImportParams: only what changes nothing for the operation
    for (name, value) in form_urlencoded::parse(query.unwrap_or("").as_bytes()) {
        match (operation, &*name, &*value) {
            (
                Operation::Create | Operation::Replace,
                "importReportMode",
                "ERRORS" | "FULL" | "DEBUG",
            )
            | (Operation::Create | Operation::Replace | Operation::Patch, "mergeMode", _)
            | (Operation::Patch, "importReportMode", "ERRORS_NOT_OWNER") => {}
            _ => return Err(NotPorted("import parameters")),
        }
    }
    Ok(())
}

async fn handle(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    uid: Option<String>,
    req: Request,
    schema: &'static RegisteredSchema,
    operation: Operation,
) -> Response {
    if !json_requested(&req) {
        return fallback("content negotiation");
    }
    let parts = RequestParts::of(&req);
    let Ok(body) = req.into_body().collect().await else {
        return fallback("body");
    };
    match write(
        &state,
        &user,
        uid,
        &parts,
        &body.to_bytes(),
        schema,
        operation,
    )
    .await
    {
        Ok(r) => r,
        Err(NotPorted(reason)) => fallback(reason),
    }
}

fn db(e: sqlx::Error) -> NotPorted {
    tracing::debug!("metadata write: {e}");
    NotPorted("database")
}

async fn write(
    state: &AppState,
    user: &CurrentUser,
    uid: Option<String>,
    parts: &RequestParts,
    body: &[u8],
    schema: &'static RegisteredSchema,
    operation: Operation,
) -> Result<Response, NotPorted> {
    let invalidation = check_settings(state)?;
    check_request(operation, &parts.headers, parts.query.as_deref())?;
    // MetadataObject is @Auditable
    let sinks = Sinks::of(&state.config, operation.audit_type()).map_err(NotPorted)?;
    if uid.as_deref().is_some_and(|u| !is_valid_uid(u)) {
        return Err(NotPorted("not an object id"));
    }
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let target = Target::of(schema)?;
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
    // before the database is touched, as most of what Java must judge shows here
    let given = match operation {
        Operation::Create | Operation::Replace => Some(payload(&target, &members(body)?)?),
        _ => None,
    };
    if !invalidation.has_listener().await {
        return Err(NotPorted("no Java server listens for changes"));
    }

    // Dropped without a commit, the transaction leaves nothing behind for Java to trip over.
    let mut tx = pool.begin().await.map_err(db)?;
    let mut w = Writer {
        tx: &mut tx,
        target: &target,
        user: &acl_user,
        audited: sinks.is_some(),
        audit: None,
        before: None,
    };
    let (id, uid) = match (uid, given) {
        (None, Some(p)) => w.insert(p).await?,
        (None, None) => return Err(NotPorted("not an object id")),
        (Some(uid), given) => {
            let persisted = w.lock(&uid).await?;
            match (operation, given) {
                (_, Some(p)) => w.update(&persisted, p).await?,
                (Operation::Patch, _) => {
                    let (object, attribute_values) = w.members(&persisted).await?;
                    if attribute_values == Some(true) {
                        return Err(NotPorted("patch: object with attribute values"));
                    }
                    // Java loads null as empty, and audits that as a change of its own
                    if attribute_values.is_none() && w.audited {
                        return Err(NotPorted("metadata audit: attribute values"));
                    }
                    let p = payload(&target, &patched(&target, object, body)?)?;
                    w.update(&persisted, p).await?;
                    // the patched object came with its own
                    if let Some(after) = &mut w.audit {
                        after.created = w.before.take().and_then(|before| before.created);
                    }
                }
                (Operation::Delete, _) => w.delete(&persisted).await?,
                (Operation::Sharing, _) => w.set_sharing(&persisted, body).await?,
                _ => w.set_translations(&persisted, body).await?,
            }
            (persisted.id, uid)
        }
    };
    let audited = w.audit.take();
    let audit = audited.as_ref().zip(sinks.as_ref()).map(|(state, sinks)| {
        let audit = Audit {
            audit_type: operation.audit_type(),
            created_by: &identity.username,
            klass: &schema.klass,
            uid: &uid,
            code: state.code(),
            attribute_values: target.has("attributeValues"),
            data: state.audit_data(&target, &uid),
        };
        (audit, sinks)
    });
    if let Some((audit, sinks)) = &audit {
        audit.insert(sinks, &mut tx).await.map_err(db)?;
    }
    tx.commit().await.map_err(db)?;
    if let Some((audit, sinks)) = &audit {
        audit.log(sinks);
    }
    invalidation
        .publish(operation.change(), &schema.klass, id)
        .await;
    Ok(answer(operation, schema, &uid, parts))
}

/// `postObject`/`objectReport`: the `ObjectReport` of an import without errors. Setting the
/// sharing or the translations has no answer.
fn answer(
    operation: Operation,
    schema: &RegisteredSchema,
    uid: &str,
    parts: &RequestParts,
) -> Response {
    let (status, name) = match operation {
        Operation::Create => (StatusCode::CREATED, "Created"),
        Operation::Sharing | Operation::Translations => {
            return StatusCode::NO_CONTENT.into_response();
        }
        _ => (StatusCode::OK, "OK"),
    };
    let mut r = json_response(format!(
        r#"{{"httpStatus":"{name}","httpStatusCode":{},"status":"OK","response":{{"uid":{},"klass":"{}","errorReports":[],"responseType":"ObjectReport"}}}}"#,
        status.as_u16(),
        json::string_literal(uid),
        schema.klass
    ));
    *r.status_mut() = status;
    if operation == Operation::Create {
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

/// An object's state, as Java audits it. Times in milliseconds, users by uid.
#[derive(Debug, Clone)]
struct ObjectState {
    values: BTreeMap<&'static str, Stored>,
    sharing: dhis_acl::Sharing,
    translations: Vec<Value>,
    /// Whether it has attribute values, or null in their place; what is written never has.
    attribute_values: bool,
    created: Option<String>,
    created_by: Option<String>,
    last_updated: Option<String>,
    last_updated_by: Option<String>,
}

impl ObjectState {
    /// Changed in Hibernate's eyes, without what `PostUpdateAuditListener` ignores. (`created` and
    /// `createdBy` are not updatable.)
    fn differs(&self, other: &Self) -> bool {
        self.values != other.values
            || sharing_json(&self.sharing) != sharing_json(&other.sharing)
            || self.translations != other.translations
            || self.attribute_values != other.attribute_values
    }

    fn code(&self) -> Option<&str> {
        match self.values.get("code") {
            Some(Stored::Text(code)) => code.as_deref(),
            _ => None,
        }
    }

    /// `AbstractHibernateListener#createAuditEntry`: what is set, by field name.
    fn audit_data(&self, target: &Target, uid: &str) -> BTreeMap<String, String> {
        let mut data = BTreeMap::from([
            ("uid".to_string(), json::string_literal(uid)),
            (
                "translations".to_string(),
                Value::from(self.translations.clone()).to_string(),
            ),
        ]);
        if target.has("attributeValues") {
            data.insert("attributeValues".into(), "[]".into());
        }
        if target.has("sharing") {
            data.insert("sharing".into(), sharing_json(&self.sharing).to_string());
        }
        for (name, value) in [
            ("created", &self.created),
            ("createdBy", &self.created_by),
            ("lastUpdated", &self.last_updated),
            ("lastUpdatedBy", &self.last_updated_by),
        ] {
            if let Some(value) = value {
                data.insert(name.into(), json::string_literal(value));
            }
        }
        for f in &target.fields {
            let value = match self.values.get(f.name) {
                Some(Stored::Double(n)) => json::double_to_string(*n),
                Some(Stored::Int(n)) => n.to_string(),
                Some(Stored::Bool(b)) => b.to_string(),
                // TrimNameEventListener, and the trigger trg_trim_name for the row
                Some(Stored::Text(Some(s))) if f.name == "name" => {
                    json::string_literal(s.trim_matches([' ', '\t', '\n', '\r', '\x0c', '\x0b']))
                }
                Some(Stored::Text(Some(s))) => json::string_literal(s),
                _ => continue,
            };
            let name = f.property.field_name.as_deref().unwrap_or(f.name);
            data.insert(name.into(), value);
        }
        data
    }
}

/// One write: its transaction, the type and the current user.
struct Writer<'a> {
    tx: &'a mut PgConnection,
    target: &'a Target,
    user: &'a dhis_acl::User<'a>,
    /// Whether what is written has to be audited.
    audited: bool,
    /// The state to audit, and for an update the one before.
    audit: Option<ObjectState>,
    before: Option<ObjectState>,
}

impl Writer<'_> {
    /// `getEntity`: the object, if the user can read it; locked until the transaction ends.
    async fn lock(&mut self, uid: &str) -> Result<Persisted, NotPorted> {
        let optional = |field| match self.target.optional_column(field) {
            Some(column) => format!("e.{column}"),
            None => "null".into(),
        };
        let sql = format!(
            "select e.{id}, {sharing}::text, u.uid from {table} e left join userinfo u \
             on u.userinfoid = {creator} where e.{uid} = $1 for update of e",
            id = self.target.id_column,
            sharing = optional("sharing"),
            creator = optional("createdBy"),
            uid = self.target.column("uid")?,
            table = self.target.table,
        );
        let row: Option<(i64, Option<String>, Option<String>)> = sqlx::query_as(AssertSqlSafe(sql))
            .bind(uid)
            .fetch_optional(&mut *self.tx)
            .await
            .map_err(db)?;
        let (id, sharing, creator) = row.ok_or(NotPorted("object not found"))?;
        let sharing = acl_sharing(sharing.as_deref()).ok_or(NotPorted("sharing"))?;
        if !dhis_acl::can_read(self.user, self.target.schema, &sharing) {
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
        &mut self,
        given: Option<dhis_acl::Sharing>,
        owner: Option<&str>,
    ) -> Result<dhis_acl::Sharing, NotPorted> {
        let schema = self.target.schema;
        if !self.target.has("sharing") {
            return Ok(dhis_acl::Sharing::default());
        }
        let given = given.unwrap_or_default();
        let (public, private) = (
            dhis_acl::can_make_public(self.user, schema),
            dhis_acl::can_make_private(self.user, schema),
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
        if !self.user.superuser {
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
            .fetch_one(&mut *self.tx)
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

    /// The current user's database id, unless an attribute is mandatory for the type
    /// (`MandatoryAttributesCheck`; the payload has no attribute values).
    async fn prepare_write(&mut self) -> Result<i64, NotPorted> {
        if !self.target.has("attributeValues") {
            return self.user_id().await;
        }
        let attribute = hibernate::entity(ATTRIBUTE).ok_or(NotPorted("not mapped"))?;
        let flag = |t: &str| flag_sql(attribute, "a", t).ok_or(NotPorted("attribute types"));
        let upper = |s: &str| s.replace('_', "").to_ascii_uppercase();
        let constant = OBJECT_TYPES
            .iter()
            .find(|t| upper(t) == upper(&self.target.schema.singular))
            .ok_or(NotPorted("attribute types"))?;
        let sql = format!(
            "select (select userinfoid from userinfo where uid = $1), \
         exists(select 1 from attribute a where a.mandatory and {})",
            flag(constant)?
        );
        let (id, mandatory): (Option<i64>, bool) = sqlx::query_as(AssertSqlSafe(sql))
            .bind(self.user.uid)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
        if mandatory {
            return Err(NotPorted("mandatory attribute"));
        }
        id.ok_or(NotPorted("current user not found"))
    }

    /// `handleCreates` with `IdentifiableObjectBundleHook#preCreate`.
    async fn insert(&mut self, payload: Payload) -> Result<(i64, String), NotPorted> {
        if !dhis_acl::can_create(self.user, self.target.schema) {
            return Err(NotPorted("not allowed"));
        }
        let uid = payload.uid.unwrap_or_else(generate_uid);
        if !is_valid_uid(&uid) {
            return Err(NotPorted("payload: id"));
        }
        let user_id = self.prepare_write().await?;
        let mut sharing = self.new_sharing(payload.sharing, None).await?;
        if self.target.has("sharing") {
            sharing
                .owner
                .get_or_insert_with(|| self.user.uid.to_string());
        }
        let now = time::now_millis();
        let created = time::format_iso_millis(payload.created.unwrap_or(now));
        if self.audited {
            self.audit = Some(ObjectState {
                values: payload.values.clone(),
                sharing: sharing.clone(),
                translations: Vec::new(),
                attribute_values: false,
                created: Some(created.clone()),
                created_by: (self.target.has("createdBy")).then(|| self.user.uid.to_string()),
                last_updated: Some(time::format_iso_millis(now)),
                last_updated_by: Some(self.user.uid.to_string()),
            });
        }
        // the controller clears the translations of a new object
        let mut a = Assignments::payload(self.target, user_id, now, &sharing, &[], payload.values)?;
        a.add(self.target.column("uid")?, uid.clone(), "")?;
        a.add(self.target.column("created")?, created, "::timestamp")?;
        if let Some(column) = self.target.optional_column("createdBy") {
            a.add(column, user_id, "")?;
        }
        let sql = format!(
            "insert into {} ({}, {}) values (nextval('hibernate_sequence'), {}) returning {}",
            self.target.table,
            self.target.id_column,
            a.columns.join(", "),
            a.values.join(", "),
            self.target.id_column
        );
        // UniquenessCheck, for the id too: every unique property has a unique constraint
        let (id,): (i64,) = sqlx::query_as_with(AssertSqlSafe(sql), a.arguments)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
        Ok((id, uid))
    }

    /// `handleUpdates` with `IdentifiableObjectBundleHook#preUpdate` and `DefaultMetadataMergeService`:
    /// everything is replaced but the id, the creation and the owner. (The merge ends with
    /// `setUser(createdBy)`, which makes the creator the owner whatever the payload says.)
    async fn update(&mut self, persisted: &Persisted, payload: Payload) -> Result<(), NotPorted> {
        self.can_update(persisted)?;
        let user_id = self.prepare_write().await?;
        let sharing = self
            .new_sharing(payload.sharing, persisted.creator.as_deref())
            .await?;
        let now = time::now_millis();
        if self.audited {
            let before = self.state(persisted).await?;
            let after = ObjectState {
                values: payload.values.clone(),
                sharing: sharing.clone(),
                translations: payload.translations.clone(),
                attribute_values: false,
                // not stored, but this is what Java audits
                created: Some(time::format_iso_millis(payload.created.unwrap_or(now))),
                created_by: persisted.creator.clone(),
                last_updated: Some(time::format_iso_millis(now)),
                last_updated_by: Some(self.user.uid.to_string()),
            };
            self.audit = after.differs(&before).then_some(after);
            self.before = Some(before);
        }
        let a = Assignments::payload(
            self.target,
            user_id,
            now,
            &sharing,
            &payload.translations,
            payload.values,
        )?;
        self.execute_update(persisted, a).await
    }

    async fn execute_update(
        &mut self,
        persisted: &Persisted,
        mut a: Assignments,
    ) -> Result<(), NotPorted> {
        a.arguments
            .add(persisted.id)
            .map_err(|_| NotPorted("parameter"))?;
        let set: Vec<String> = (a.columns.iter().zip(&a.values))
            .map(|(c, v)| format!("{c} = {v}"))
            .collect();
        let sql = format!(
            "update {} set {} where {} = ${}",
            self.target.table,
            set.join(", "),
            self.target.id_column,
            a.arguments.len()
        );
        sqlx::query_with(AssertSqlSafe(sql), a.arguments)
            .execute(&mut *self.tx)
            .await
            .map_err(db)?;
        Ok(())
    }

    async fn delete(&mut self, persisted: &Persisted) -> Result<(), NotPorted> {
        if !dhis_acl::can_delete(self.user, self.target.schema, &persisted.sharing) {
            return Err(NotPorted("not allowed"));
        }
        if self.audited {
            let mut state = self.state_without_attributes(persisted).await?;
            // set on the object before it goes
            state.last_updated_by = Some(self.user.uid.to_string());
            self.audit = Some(state);
        }
        let sql = format!(
            "delete from {} where {} = $1",
            self.target.table, self.target.id_column
        );
        sqlx::query(AssertSqlSafe(sql))
            .bind(persisted.id)
            .execute(&mut *self.tx)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// The stored state.
    async fn state(&mut self, persisted: &Persisted) -> Result<ObjectState, NotPorted> {
        let (object, attribute_values) = self.members(persisted).await?;
        // read from a payload it would be null
        if object.0.iter().any(|(_, v)| v.get() == r#""""#) {
            return Err(NotPorted("metadata audit: empty string stored"));
        }
        let stored = payload(self.target, &object)?;
        let sql = format!(
            "select date_trunc('milliseconds', e.{})::text, date_trunc('milliseconds', e.{})::text, \
             u.uid from {} e left join userinfo u on u.userinfoid = e.{} where e.{} = $1",
            self.target.column("created")?,
            self.target.column("lastUpdated")?,
            self.target.table,
            self.target.column("lastUpdatedBy")?,
            self.target.id_column
        );
        type Row = (Option<String>, Option<String>, Option<String>);
        let (created, last_updated, last_updated_by): Row = sqlx::query_as(AssertSqlSafe(sql))
            .bind(persisted.id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
        Ok(ObjectState {
            values: stored.values,
            sharing: persisted.sharing.clone(),
            translations: stored.translations,
            attribute_values: attribute_values != Some(false),
            created: created.as_deref().map(iso_millis),
            created_by: persisted.creator.clone(),
            last_updated: last_updated.as_deref().map(iso_millis),
            last_updated_by,
        })
    }

    /// The stored state, for an audit that would have to show attribute values.
    async fn state_without_attributes(
        &mut self,
        persisted: &Persisted,
    ) -> Result<ObjectState, NotPorted> {
        let state = self.state(persisted).await?;
        if state.attribute_values {
            return Err(NotPorted("metadata audit: attribute values"));
        }
        Ok(state)
    }

    /// The object as the JSON `JsonPatchManager` applies a patch to, without what an update
    /// keeps anyway; and whether it has attribute values
    /// (`None` where the column is null).
    async fn members(
        &mut self,
        persisted: &Persisted,
    ) -> Result<(Members, Option<bool>), NotPorted> {
        let mut columns: Vec<(&str, &str)> = (self.target.fields.iter())
            .map(|f| (f.name, f.column))
            .collect();
        columns.push(("translations", self.target.column("translations")?));
        if let Some(column) = self.target.optional_column("sharing") {
            columns.push(("sharing", column));
        }
        let object: Vec<String> = (columns.iter())
            .map(|(name, column)| format!("'{name}', e.{column}"))
            .collect();
        let sql = format!(
            "select json_build_object({})::text, {} from {} e where e.{} = $1",
            object.join(", "),
            (self.target.optional_column("attributeValues"))
                .map_or("false".into(), |column| format!("e.{column} <> '{{}}'")),
            self.target.table,
            self.target.id_column
        );
        let (text, attribute_values): (String, Option<bool>) = sqlx::query_as(AssertSqlSafe(sql))
            .bind(persisted.id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
        Ok((members(text.as_bytes())?, attribute_values))
    }

    /// `setSharing`/`DefaultSharingService#saveSharing`.
    async fn set_sharing(&mut self, persisted: &Persisted, body: &[u8]) -> Result<(), NotPorted> {
        let text = std::str::from_utf8(body).map_err(|_| NotPorted("payload: not UTF-8"))?;
        let raw: &RawValue =
            serde_json::from_str(text).map_err(|_| NotPorted("payload: sharing"))?;
        if !self.target.schema.shareable {
            return Err(NotPorted("type without sharing"));
        }
        let given = sharing(raw)?
            .filter(|s| s.public.is_some())
            .ok_or(NotPorted("payload: sharing"))?;
        self.can_update(persisted)?;
        if !dhis_acl::can_make_public(self.user, self.target.schema) {
            return Err(NotPorted("sharing not allowed"));
        }
        let accesses = std::iter::once(&given.public)
            .chain(given.users.iter().chain(&given.user_groups).map(|(_, a)| a));
        if !self.target.schema.data_shareable
            && accesses.flatten().any(|a| a.get(2..4) != Some("--"))
        {
            return Err(NotPorted("data sharing"));
        }
        let sharing = self.new_sharing(Some(given), None).await?;
        let mut a = Assignments::default();
        a.add(
            self.target.column("sharing")?,
            sharing_json(&sharing).to_string(),
            "::jsonb",
        )?;
        self.store(persisted, a, |state| state.sharing = sharing)
            .await
    }

    /// `replaceTranslations`.
    async fn set_translations(
        &mut self,
        persisted: &Persisted,
        body: &[u8],
    ) -> Result<(), NotPorted> {
        let Members(members) = members(body)?;
        let [(name, raw)] = &members[..] else {
            return Err(NotPorted("payload: translations"));
        };
        if name != "translations" {
            return Err(NotPorted("payload: translations"));
        }
        let translations = translations(raw, false)?;
        self.can_update(persisted)?;
        if self.target.has("sharing") && persisted.sharing.owner.is_none() {
            return Err(NotPorted("object without owner"));
        }
        let mut a = Assignments::default();
        a.add(
            self.target.column("translations")?,
            Value::from(translations.clone()).to_string(),
            "::jsonb",
        )?;
        self.store(persisted, a, |state| state.translations = translations)
            .await
    }

    fn can_update(&self, persisted: &Persisted) -> Result<(), NotPorted> {
        if self.target.has("createdBy") && persisted.creator.is_none() {
            return Err(NotPorted("object without creator"));
        }
        dhis_acl::can_update(self.user, self.target.schema, &persisted.sharing)
            .then_some(())
            .ok_or(NotPorted("not allowed"))
    }

    async fn user_id(&mut self) -> Result<i64, NotPorted> {
        let id = sqlx::query_scalar("select userinfoid from userinfo where uid = $1")
            .bind(self.user.uid)
            .fetch_optional(&mut *self.tx)
            .await
            .map_err(db)?;
        id.ok_or(NotPorted("current user not found"))
    }

    /// `HibernateIdentifiableObjectStore#update`: the changed columns and who changed them.
    async fn store(
        &mut self,
        persisted: &Persisted,
        mut a: Assignments,
        change: impl FnOnce(&mut ObjectState),
    ) -> Result<(), NotPorted> {
        let user_id = self.user_id().await?;
        let now = time::now_millis();
        a.changed(self.target, user_id, now)?;
        if self.audited {
            let before = self.state_without_attributes(persisted).await?;
            let mut after = before.clone();
            change(&mut after);
            after.last_updated = Some(time::format_iso_millis(now));
            after.last_updated_by = Some(self.user.uid.to_string());
            self.audit = after.differs(&before).then_some(after);
        }
        self.execute_update(persisted, a).await
    }
}

fn sharing_json(s: &dhis_acl::Sharing) -> Value {
    let accesses = |v: &[(String, Option<String>)]| -> Value {
        v.iter()
            .map(|(id, a)| (id.clone(), serde_json::json!({"id": id, "access": a})))
            .collect::<serde_json::Map<_, _>>()
            .into()
    };
    let mut v = serde_json::json!({
        "users": accesses(&s.users),
        "userGroups": accesses(&s.user_groups),
    });
    // null is left out
    for (name, value) in [("owner", &s.owner), ("public", &s.public)] {
        if let Some(value) = value {
            v[name] = value.clone().into();
        }
    }
    v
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

    /// When and by whom.
    fn changed(&mut self, target: &Target, user_id: i64, now: i64) -> Result<(), NotPorted> {
        let now = time::format_iso_millis(now);
        self.add(target.column("lastUpdated")?, now, "::timestamp")?;
        self.add(target.column("lastUpdatedBy")?, user_id, "")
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
                Some(Stored::Int(n)) => a.add(f.column, *n, "")?,
                Some(Stored::Bool(b)) => a.add(f.column, *b, "")?,
                Some(Stored::Text(s)) => a.add(f.column, s.clone(), "")?,
                None => return Err(NotPorted("payload: property")),
            }
        }
        a.changed(target, user_id, now)?;
        if let Some(column) = target.optional_column("sharing") {
            a.add(column, sharing_json(sharing).to_string(), "::jsonb")?;
        }
        a.add(
            target.column("translations")?,
            Value::from(translations.to_vec()).to_string(),
            "::jsonb",
        )?;
        if let Some(column) = target.optional_column("attributeValues") {
            a.add(column, "{}", "::jsonb")?;
        }
        Ok(a)
    }
}

/// PostgreSQL's `2027-01-01 06:08:58.84` as the API writes it.
fn iso_millis(timestamp: &str) -> String {
    let (seconds, fraction) = timestamp.split_once('.').unwrap_or((timestamp, ""));
    format!("{}.{fraction:0<3}", seconds.replacen(' ', "T", 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Target {
        Target::of(registered::by_singular("constant").unwrap()).unwrap()
    }

    fn read(json: &str) -> Result<Payload, &'static str> {
        members(json.as_bytes())
            .and_then(|m| payload(&target(), &m))
            .map_err(|e| e.0)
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
                "lastUpdated",
                "lastUpdatedBy",
                "translations",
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
    fn patches() {
        let patch = |body: &str| {
            let object = members(br#"{"name":"a","code":"c","value":1}"#).unwrap();
            patched(&target(), object, body.as_bytes())
                .map(|Members(m)| {
                    let m: Vec<_> = m.iter().map(|(k, v)| format!("{k}={}", v.get())).collect();
                    m.join(",")
                })
                .map_err(|e| e.0)
        };
        assert_eq!(
            patch(
                r#"[{"op":"remove","path":"/code"},{"op":"replace","path":"/value","value":2.50},
                    {"op":"add","path":"/description","value":null}]"#
            ),
            Ok(r#"name="a",value=2.50,description=null"#.into())
        );
        for (body, reason) in [
            (r#"{"name":"b"}"#, "patch: not understood"),
            (
                r#"[{"op":"replace","path":"/nosuch","value":1}]"#,
                "patch: path",
            ),
            (
                r#"[{"op":"replace","path":"/sharing/public","value":"x"}]"#,
                "patch: path",
            ),
            (r#"[{"op":"replace","path":"/name"}]"#, "patch: operation"),
            (
                r#"[{"op":"move","path":"/name","value":1}]"#,
                "patch: operation",
            ),
        ] {
            assert_eq!(patch(body), Err(reason), "{body}");
        }
    }

    #[test]
    fn database_times() {
        assert_eq!(iso_millis("2027-01-01 06:08:58"), "2027-01-01T06:08:58.000");
        assert_eq!(
            iso_millis("2027-01-01 06:08:58.84"),
            "2027-01-01T06:08:58.840"
        );
    }

    #[test]
    fn import_parameters() {
        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let ok = |h: &HeaderMap, q| check_request(Operation::Replace, h, q).is_ok();
        assert!(ok(&h, None) && ok(&h, Some("importReportMode=ERRORS&mergeMode=REPLACE")));
        assert!(!ok(&h, Some("importReportMode=ERRORS_NOT_OWNER")));
        assert!(!ok(&h, Some("skipSharing=true")));
        h.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!ok(&h, None));
    }
}
