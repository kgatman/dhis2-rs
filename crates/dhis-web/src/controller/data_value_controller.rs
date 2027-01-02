//! Ported from `org.hisp.dhis.webapi.controller.datavalue.DataValueController` (partial).
//!
//! | Java handler | Mapping | Status |
//! |---|---|---|
//! | `getDataValue` | `GET /api/dataValues` | ported |
//! | `saveDataValue`, `saveDataValueWithBody` | `POST /api/dataValues` | ported |
//! | `deleteDataValue` | `DELETE /api/dataValues` | ported |
//! | `setDataValueFollowUp`, `setDataValuesFollowUp` | `PUT /api/dataValues/followup[s]` | ported |
//! | `saveFileDataValue`, `getDataValueFile` | `/api/dataValues/file[s]` | Java |
//!
//! Java answers all that it refuses, a value that is not there included, and what
//! [`dhis_aggregate`] leaves to it: some types of periods and values.
//!
//! Measured against Java at the pinned ref (ci/e2e/compare-datavalues.py).

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use dhis_aggregate::data_entry::{self, Refused, User, Value};
use dhis_aggregate::period::Period;
use dhis_auth::CurrentUser;
use dhis_auth::sessions::Identity;
use dhis_core_model::java::json::string_literal;
use dhis_core_model::uid::is_valid_uid;
use http::{HeaderMap, StatusCode, header};
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::value::RawValue;
use sqlx::{AssertSqlSafe, PgConnection};

use super::datastore_controller::{no_store, single};
use super::me_controller::json_only;
use super::metadata_object::NotPorted;
use super::metadata_object::write::{Operation, check_request};
use crate::http::{fallback, json_response};
use crate::metadata_audit::AggregateAudits;
use crate::params::Params;
use crate::{AppState, Authenticated};

const PATH: &str = "/api/dataValues";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(PATH, get(get_value).post(save).delete(delete))
        .route("/api/dataValues/followup", put(follow_up))
        .route("/api/dataValues/followups", put(follow_ups))
}

/// Whether the path is one of this controller, which has to know who the user is.
pub fn is_path(normalized_path: &str) -> bool {
    [
        PATH,
        "/api/dataValues/followup",
        "/api/dataValues/followups",
    ]
    .contains(&normalized_path)
}

fn refused(Refused(reason): Refused) -> NotPorted {
    NotPorted(reason)
}

fn db(e: sqlx::Error) -> NotPorted {
    tracing::warn!(error = %e, "data value query failed");
    NotPorted("database")
}

fn answer(result: Result<Response, NotPorted>) -> Response {
    result.unwrap_or_else(|NotPorted(reason)| fallback(reason))
}

/// `DataEntryValue.Input`, as far as these endpoints have it.
#[derive(Debug, Default, PartialEq)]
struct Input {
    data_element: Option<String>,
    period: Option<String>,
    org_unit: Option<String>,
    category_option_combo: Option<String>,
    attribute_option_combo: Option<String>,
    /// A category combo with the options of one of its combos.
    attribute: Option<(String, Vec<String>)>,
    value: Option<String>,
    comment: Option<String>,
    follow_up: Option<bool>,
}

/// A request to change one value (`saveDataValue`).
#[derive(Debug, Default, PartialEq)]
struct Entry {
    input: Input,
    data_set: Option<String>,
    force: bool,
}

fn boolean(params: &Params, name: &str) -> Result<Option<bool>, NotPorted> {
    match single(params, name)? {
        None | Some("") => Ok(None),
        Some("true") => Ok(Some(true)),
        Some("false") => Ok(Some(false)),
        Some(_) => Err(NotPorted("data value: boolean parameter")),
    }
}

/// `cp.split(";")`, which `Set.of` takes only without duplicates.
fn options(text: &str) -> Result<Vec<String>, NotPorted> {
    let mut options: Vec<String> = text.split(';').map(String::from).collect();
    options.sort();
    let count = options.len();
    options.dedup();
    match options.len() == count && !text.ends_with(';') {
        true => Ok(options),
        false => Err(NotPorted("data value: category options")),
    }
}

/// A category combo without options, or the other way round.
fn attribute(
    combo: Option<String>,
    options: Option<Vec<String>>,
) -> Result<Option<(String, Vec<String>)>, NotPorted> {
    match (combo.filter(|combo| !combo.is_empty()), options) {
        (None, _) => Ok(None),
        (Some(combo), Some(options)) => Ok(Some((combo, options))),
        (Some(_), None) => Err(NotPorted("data value: category options")),
    }
}

impl Entry {
    fn of_parameters(params: &Params) -> Result<Self, NotPorted> {
        let text = |name| single(params, name).map(|v| v.map(String::from));
        let input = Input {
            data_element: text("de")?,
            period: text("pe")?,
            org_unit: text("ou")?,
            category_option_combo: text("co")?,
            attribute_option_combo: None,
            attribute: attribute(text("cc")?, single(params, "cp")?.map(options).transpose()?)?,
            value: text("value")?,
            comment: text("comment")?,
            follow_up: boolean(params, "followUp")?,
        };
        Ok(Self {
            input,
            data_set: text("ds")?,
            force: boolean(params, "force")?.unwrap_or(false),
        })
    }

    /// `DataValuePostParams`
    fn of_json(body: &[u8]) -> Result<Self, NotPorted> {
        let body = Body::parse(body)?;
        // Java would read it as a date
        if body.has("created") || body.has("lastUpdated") {
            return Err(NotPorted("data value: dates"));
        }
        body.text("storedBy")?;
        let mut input = body.input()?;
        input.attribute_option_combo = None;
        input.value = body.text("value")?;
        input.comment = body.text("comment")?;
        input.follow_up = Some(body.boolean("followUp")?.unwrap_or(false));
        Ok(Self {
            input,
            data_set: body.text("dataSet")?,
            force: body.boolean("force")?.unwrap_or(false),
        })
    }
}

/// An object as Jackson reads it: of a name given twice the last one counts.
#[derive(Deserialize)]
struct Body<'a>(#[serde(borrow)] HashMap<String, &'a RawValue>);

impl<'a> Body<'a> {
    fn parse(body: &'a [u8]) -> Result<Self, NotPorted> {
        serde_json::from_slice(body).map_err(|_| NotPorted("payload: not an object"))
    }

    fn has(&self, name: &str) -> bool {
        self.0.get(name).is_some_and(|raw| raw.get() != "null")
    }

    /// A text, none if it is empty (`EmptyStringToNullStdDeserializer`); of a number or a boolean
    /// what is written there.
    fn text(&self, name: &str) -> Result<Option<String>, NotPorted> {
        let Some(raw) = self.0.get(name).map(|raw| raw.get()) else {
            return Ok(None);
        };
        match raw.as_bytes()[0] {
            b'"' => {
                let text: String =
                    serde_json::from_str(raw).map_err(|_| NotPorted("payload: text"))?;
                Ok((!text.is_empty()).then_some(text))
            }
            b'n' => Ok(None),
            b'{' | b'[' => Err(NotPorted("payload: text")),
            _ => Ok(Some(raw.to_string())),
        }
    }

    fn boolean(&self, name: &str) -> Result<Option<bool>, NotPorted> {
        match self.0.get(name).map(|raw| raw.get()) {
            None | Some("null") => Ok(None),
            Some("true") => Ok(Some(true)),
            Some("false") => Ok(Some(false)),
            Some(_) => Err(NotPorted("payload: boolean")),
        }
    }

    /// The members that `DataValuePostParams` and `DataValueFollowUpRequest` share.
    fn input(&self) -> Result<Input, NotPorted> {
        let attribute = match self.0.get("attribute") {
            Some(raw) if raw.get() != "null" => {
                let member = Body::parse(raw.get().as_bytes())?;
                let list: Option<Vec<String>> = match member.0.get("options") {
                    Some(raw) => serde_json::from_str(raw.get())
                        .map_err(|_| NotPorted("payload: category options"))?,
                    None => None,
                };
                let list = list.ok_or(NotPorted("data value: category options"))?;
                // joined and split again by Java, or taken as a set
                if list.iter().any(|o| o.is_empty() || o.contains(';')) {
                    return Err(NotPorted("data value: category options"));
                }
                let mut list = list;
                list.sort();
                list.dedup();
                attribute(member.text("combo")?, Some(list))?
            }
            _ => None,
        };
        Ok(Input {
            data_element: self.text("dataElement")?,
            period: self.text("period")?,
            org_unit: self.text("orgUnit")?,
            category_option_combo: self.text("categoryOptionCombo")?,
            attribute_option_combo: self.text("attributeOptionCombo")?,
            attribute,
            ..Input::default()
        })
    }
}

fn uid(id: Option<String>) -> Result<Option<String>, NotPorted> {
    match id.filter(|id| !id.is_empty()) {
        Some(id) if !is_valid_uid(&id) => Err(NotPorted("data value: no uid")),
        id => Ok(id),
    }
}

/// `decodeGroup`, for ids that are uids.
async fn decode(connection: &mut PgConnection, input: Input) -> Result<Value, NotPorted> {
    let needed = |id: Option<String>| uid(id)?.ok_or(NotPorted("data value: key"));
    let period =
        (input.period.as_deref().and_then(Period::parse)).ok_or(NotPorted("data value: period"))?;
    let category = uid(input.category_option_combo)?;
    let attribute = match (uid(input.attribute_option_combo)?, input.attribute) {
        (Some(combo), _) => Some(combo),
        (None, Some((combo, options))) => Some(
            data_entry::option_combo(connection, &combo, &options)
                .await
                .map_err(refused)?,
        ),
        (None, None) => None,
    };
    let default = match category.is_none() || attribute.is_none() {
        true => data_entry::default_option_combo(connection)
            .await
            .map_err(refused)?,
        false => String::new(),
    };
    Ok(Value {
        data_element: needed(input.data_element)?,
        org_unit: needed(input.org_unit)?,
        category_option_combo: category.unwrap_or_else(|| default.clone()),
        attribute_option_combo: attribute.unwrap_or(default),
        period,
        value: input.value,
        comment: input.comment,
        follow_up: input.follow_up,
        deleted: None,
    })
}

fn identity(user: &CurrentUser) -> Result<&Identity, NotPorted> {
    (user.identity.as_ref()).ok_or(NotPorted("session identity unknown"))
}

/// Periods are those of the ISO calendar here.
async fn check_calendar(connection: &mut PgConnection) -> Result<(), NotPorted> {
    let other: bool = sqlx::query_scalar(
        "select exists (select 1 from systemsetting where name = 'keyCalendar' and value <> 'iso8601')",
    )
    .fetch_one(connection)
    .await
    .map_err(db)?;
    match other {
        true => Err(NotPorted("another calendar")),
        false => Ok(()),
    }
}

/// What a write does to the values it is about.
#[derive(Clone, Copy, PartialEq)]
enum Change {
    Upsert,
    /// An upsert of values that must be there.
    FollowUp,
    Delete,
}

async fn write(
    state: &AppState,
    user: &CurrentUser,
    inputs: Vec<Input>,
    change: Change,
    data_set: Option<String>,
    force: bool,
) -> Result<(), NotPorted> {
    // no Java server keeps data values, but one may be told to write everything itself
    if state.invalidation.is_none() {
        return Err(NotPorted("writes are Java's"));
    }
    let audits = AggregateAudits::configured(&state.config).map_err(NotPorted)?;
    let who = identity(user)?;
    let is_super = user.is_super().ok_or(NotPorted("authorities unknown"))?;
    let who = User {
        username: &who.username,
        uid: &who.uid,
        group_uids: &who.group_ids,
        is_super,
        may_edit_expired: user.is_authorized("F_EDIT_EXPIRED") == Some(true),
    };
    let data_set = uid(data_set)?;
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let mut tx = pool.begin().await.map_err(db)?;
    check_calendar(&mut tx).await?;
    let mut values = Vec::with_capacity(inputs.len());
    for input in inputs {
        let mut value = decode(&mut tx, input).await?;
        match change {
            Change::Delete => value = value.to_deleted(),
            Change::Upsert | Change::FollowUp => data_entry::keep_unspecified(&mut tx, &mut value)
                .await
                .map_err(refused)?,
        }
        if change == Change::FollowUp && value.value.is_none() && value.deleted != Some(true) {
            return Err(NotPorted("data value: not there"));
        }
        values.push(value);
    }
    // `upsertGroup` audits the values as they came, `deleteValue` has none
    data_entry::store(&mut tx, &who, force, data_set.as_deref(), &values)
        .await
        .map_err(refused)?;
    audits
        .insert(who.username, &values, &mut tx)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)?;
    audits.log(who.username, &values);
    Ok(())
}

fn may_enter(user: &CurrentUser) -> Result<(), NotPorted> {
    match user.is_authorized("F_DATAVALUE_ADD") {
        Some(true) => Ok(()),
        _ => Err(NotPorted("data value: authority")),
    }
}

/// Whether the body has parameters, as Tomcat reads them; those of the query come first.
fn is_form(headers: &HeaderMap) -> bool {
    let content_type = headers.get(header::CONTENT_TYPE);
    content_type.and_then(|v| v.to_str().ok()).is_some_and(|v| {
        let v = v.to_ascii_lowercase().replace(' ', "");
        v.strip_suffix(";charset=utf-8").unwrap_or(&v) == "application/x-www-form-urlencoded"
    })
}

async fn save(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    req: Request,
) -> Response {
    answer(try_save(&state, &user, req).await)
}

async fn try_save(
    state: &AppState,
    user: &CurrentUser,
    req: Request,
) -> Result<Response, NotPorted> {
    may_enter(user)?;
    check_request(Operation::Delete, req.headers(), None)?;
    if !json_only(&req) {
        return Err(NotPorted("content negotiation"));
    }
    let (parts, body) = req.into_parts();
    let body = body.collect().await.map_err(|_| NotPorted("body"))?;
    let body = body.to_bytes();
    let query = parts.uri.query().unwrap_or("");
    let has_key = |params: &Params| {
        ["de", "pe", "ou"]
            .iter()
            .all(|name| params.first(name).is_some())
    };
    let entry = if is_form(&parts.headers) {
        let form = std::str::from_utf8(&body).map_err(|_| NotPorted("body"))?;
        let params = Params::parse(Some(&format!("{query}&{form}")));
        Entry::of_parameters(&params)?
    } else if parts.headers.contains_key(header::CONTENT_TYPE) {
        check_request(Operation::Create, &parts.headers, None)?;
        // both handlers would fit
        if has_key(&Params::parse(Some(query))) {
            return Err(NotPorted("data value: parameters and a body"));
        }
        Entry::of_json(&body)?
    } else if body.is_empty() {
        Entry::of_parameters(&Params::parse(Some(query)))?
    } else {
        return Err(NotPorted("content type"));
    };
    let Entry {
        input,
        data_set,
        force,
    } = entry;
    let deletes =
        input.value.as_deref() == Some("") && input.comment.is_none() && input.follow_up.is_none();
    let change = match deletes {
        true => Change::Delete,
        false => Change::Upsert,
    };
    write(state, user, vec![input], change, data_set, force).await?;
    Ok(StatusCode::CREATED.into_response())
}

async fn delete(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    req: Request,
) -> Response {
    answer(try_delete(&state, &user, req).await)
}

async fn try_delete(
    state: &AppState,
    user: &CurrentUser,
    req: Request,
) -> Result<Response, NotPorted> {
    may_enter(user)?;
    check_request(Operation::Delete, req.headers(), None)?;
    if !json_only(&req) {
        return Err(NotPorted("content negotiation"));
    }
    let Entry {
        input,
        data_set,
        force,
    } = Entry::of_parameters(&Params::parse(req.uri().query()))?;
    write(state, user, vec![input], Change::Delete, data_set, force).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn follow_up(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    req: Request,
) -> Response {
    answer(try_follow_up(&state, &user, req, false).await)
}

async fn follow_ups(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    req: Request,
) -> Response {
    answer(try_follow_up(&state, &user, req, true).await)
}

async fn try_follow_up(
    state: &AppState,
    user: &CurrentUser,
    req: Request,
    several: bool,
) -> Result<Response, NotPorted> {
    check_request(Operation::Replace, req.headers(), None)?;
    if !json_only(&req) {
        return Err(NotPorted("content negotiation"));
    }
    let body = req.into_body().collect().await;
    let body = body.map_err(|_| NotPorted("body"))?.to_bytes();
    let body = Body::parse(&body)?;
    let requests: Vec<Body> = match several {
        false => vec![body],
        true => {
            let values = body.0.get("values").ok_or(NotPorted("payload: values"))?;
            serde_json::from_str(values.get()).map_err(|_| NotPorted("payload: values"))?
        }
    };
    let mut inputs = Vec::with_capacity(requests.len());
    for request in requests {
        let follow_up = request.boolean("followup")?;
        inputs.push(Input {
            follow_up: Some(follow_up.ok_or(NotPorted("data value: no follow-up"))?),
            ..request.input()?
        });
    }
    write(state, user, inputs, Change::FollowUp, None, false).await?;
    Ok(StatusCode::OK.into_response())
}

async fn get_value(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    req: Request,
) -> Response {
    answer(try_get_value(&state, &user, req).await)
}

async fn try_get_value(
    state: &AppState,
    user: &CurrentUser,
    req: Request,
) -> Result<Response, NotPorted> {
    if !json_only(&req) {
        return Err(NotPorted("content negotiation"));
    }
    let params = Params::parse(req.uri().query());
    let entry = Entry::of_parameters(&params)?;
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let mut connection = pool.acquire().await.map_err(db)?;
    check_calendar(&mut connection).await?;
    let key = decode(&mut connection, entry.input).await?;
    if user.is_super() != Some(true) {
        check_read(&mut connection, identity(user)?, &key).await?;
    }
    let value: Option<Option<String>> = sqlx::query_scalar(
        "select dv.value from datavalue dv join dataelement de using (dataelementid) \
         join period pe using (periodid) join organisationunit ou on ou.organisationunitid = dv.sourceid \
         join categoryoptioncombo coc on coc.categoryoptioncomboid = dv.categoryoptioncomboid \
         join categoryoptioncombo aoc on aoc.categoryoptioncomboid = dv.attributeoptioncomboid \
         where not dv.deleted and de.uid = $1 and pe.iso = $2 and ou.uid = $3 and coc.uid = $4 and aoc.uid = $5",
    )
    .bind(&key.data_element)
    .bind(&key.period.iso)
    .bind(&key.org_unit)
    .bind(&key.category_option_combo)
    .bind(&key.attribute_option_combo)
    .fetch_optional(&mut *connection)
    .await
    .map_err(db)?;
    let value = value.ok_or(NotPorted("data value: not there"))?;
    // Java fails to list nothing
    let value = value.ok_or(NotPorted("data value: a comment only"))?;
    Ok(no_store(json_response(format!(
        "[{}]",
        string_literal(&value)
    ))))
}

/// `DefaultDataExportService#validateAccess` and `getNotReadableCategoryOptions`.
async fn check_read(
    connection: &mut PgConnection,
    who: &Identity,
    key: &Value,
) -> Result<(), NotPorted> {
    let details = (who.details.as_ref()).ok_or(NotPorted("user details unknown"))?;
    let sharing = data_entry::sharing_sql("co.sharing");
    let sql = format!(
        "select not exists (select 1 from categoryoptioncombo coc \
             join categoryoptioncombos_categoryoptions using (categoryoptioncomboid) \
             join categoryoption co using (categoryoptionid) \
             where coc.uid in ($4, $5) and not {sharing}) \
         and exists (select 1 from categoryoptioncombo aoc \
             join categorycombos_optioncombos using (categoryoptioncomboid) \
             join categorycombo cc using (categorycomboid) \
             where aoc.uid = $5 and (cc.name = 'default' or cc.datadimensiontype = 'ATTRIBUTE')) \
         and exists (select 1 from organisationunit ou, organisationunit own \
             where ou.uid = $6 and own.uid = any($7) \
               and (ou.path = own.path or ou.path like own.path || '/%'))"
    );
    let may: bool = sqlx::query_scalar(AssertSqlSafe(sql))
        .bind(&who.uid)
        .bind(data_entry::group_array(&who.group_ids))
        .bind("__r_____")
        .bind(&key.category_option_combo)
        .bind(&key.attribute_option_combo)
        .bind(&key.org_unit)
        .bind(&details.org_units)
        .fetch_one(connection)
        .await
        .map_err(db)?;
    may.then_some(())
        .ok_or(NotPorted("data value: read access"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(query: &str) -> Result<Entry, NotPorted> {
        Entry::of_parameters(&Params::parse(Some(query)))
    }

    #[test]
    fn parameters() {
        let e = entry("de=a&pe=202401&ou=b&cc=c&cp=y;x&value=&followUp=true&force=false").unwrap();
        assert_eq!(e.input.value.as_deref(), Some(""));
        assert_eq!(e.input.follow_up, Some(true));
        assert_eq!(
            e.input.attribute,
            Some(("c".into(), vec!["x".into(), "y".into()]))
        );
        assert!(!e.force);
        for refused in [
            "de=a&de=b",
            "cc=c",
            "cc=c&cp=x;x",
            "cp=x;",
            "force=1",
            "followUp=yes",
        ] {
            assert!(entry(refused).is_err(), "{refused}");
        }
        assert_eq!(entry("cp=x").unwrap(), Entry::default());
    }

    #[test]
    fn bodies() {
        let e = Entry::of_json(
            br#"{"dataElement": "a", "value": 1.50, "comment": null, "force": true, "x": {},
                "attribute": {"combo": "c", "options": ["y", "x"]}}"#,
        )
        .unwrap();
        assert_eq!(e.input.value.as_deref(), Some("1.50"));
        assert_eq!((e.input.comment, e.input.follow_up), (None, Some(false)));
        assert_eq!(
            e.input.attribute,
            Some(("c".into(), vec!["x".into(), "y".into()]))
        );
        assert!(e.force);
        for refused in [
            "",
            "[]",
            r#"{"value": {}}"#,
            r#"{"created": "2024-01-01"}"#,
            r#"{"followUp": "true"}"#,
            r#"{"attribute": {"combo": "c"}}"#,
        ] {
            assert!(Entry::of_json(refused.as_bytes()).is_err(), "{refused}");
        }
    }
}
