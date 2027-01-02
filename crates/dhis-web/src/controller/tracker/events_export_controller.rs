//! Ported from `org.hisp.dhis.webapi.controller.tracker.export.event.EventsExportController`
//! (partial).
//!
//! | Java handler | Mapping below `/api/tracker/events` | Status |
//! |---|---|---|
//! | `getEventByUid` | `GET /{uid}` | events of programs without registration |
//! | all others | | Java |
//!
//! Java's too: events of tracked entities, relationships where there are any, identifiers other
//! than UIDs, several category options (their order is that of a set), transformers in `fields`,
//! and all that is refused before the event is looked for.
//!
//! Who can read an event (`SingleEventOperationParamsMapper`, `JdbcSingleEventStore`): who can
//! read its program and stage and the data of both, has its organisation unit
//! in the search scope (in the capture scope if the program is protected or closed), and can read
//! the data of its category options. Values of data elements the user cannot read are left out.
//!
//! Measured against Java at the pinned ref (ci/e2e/compare-tracker.py).

use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use dhis_acl::{Access, get_access};
use dhis_auth::{CurrentUser, JsonMembers};
use dhis_core_model::java::hash::{Construction, hash_order, string_hash_code};
use dhis_core_model::uid::is_valid_uid;
use dhis_schema::registered::by_klass;
use dhis_tracker::fields::Fields;
use dhis_tracker::geometry::geo_json;
use dhis_tracker::view::{View, object};
use serde::Deserialize;
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, FromRow, PgPool, Row};

use crate::controller::me_controller::json_only;
use crate::controller::metadata_object::{NotPorted, acl_sharing};
use crate::http::web_message::WebMessage;
use crate::http::{fallback, json_response};
use crate::params::Params;
use crate::{AppState, Authenticated};

const PATH: &str = "/api/tracker/events/";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/tracker/events/{uid}", get(get_event_by_uid))
}

/// Whether the path is one of this controller, which has to know who the user is.
pub fn is_path(normalized_path: &str) -> bool {
    normalized_path
        .strip_prefix(PATH)
        .is_some_and(|uid| !uid.contains('/'))
}

/// Java's default is `*,!relationships`.
fn fields(params: &Params) -> Result<Fields, NotPorted> {
    let fields = match &params.all("fields")[..] {
        [] | [""] => "*,!relationships".to_string(),
        several => several.join(","),
    };
    Fields::parse(&fields).ok_or(NotPorted("fields"))
}

/// `TrackerIdSchemeParams`
fn only_uids(params: &Params) -> bool {
    params
        .names()
        .filter(|name| name.to_ascii_lowercase().contains("idscheme"))
        .all(|name| params.all(name) == ["UID"])
}

/// A row by the names of its columns.
macro_rules! row {
    (struct $name:ident { $($field:ident: $type:ty,)* }) => {
        struct $name { $($field: $type,)* }

        impl FromRow<'_, PgRow> for $name {
            fn from_row(row: &PgRow) -> sqlx::Result<Self> {
                Ok(Self { $($field: row.try_get(stringify!($field))?,)* })
            }
        }
    };
}

row!(
    struct Event {
        id: i64,
        status: String,
        program: String,
        program_sharing: Option<String>,
        stage: String,
        stage_sharing: Option<String>,
        org_unit: String,
        occurred: String,
        created: String,
        created_at_client: Option<String>,
        updated: String,
        updated_at_client: Option<String>,
        option_combo: String,
        options: Vec<String>,
        completed_by: Option<String>,
        completed: Option<String>,
        geometry: Option<Vec<u8>>,
        created_by: Option<String>,
        updated_by: Option<String>,
        values: String,
        related: bool,
        assigned: Option<i64>,
    }
);

row!(
    struct Note {
        uid: String,
        created: String,
        text: Option<String>,
        by: Option<i64>,
    }
);

row!(
    struct User {
        userinfoid: i64,
        uid: Option<String>,
        username: Option<String>,
        firstname: Option<String>,
        surname: Option<String>,
        name: Option<String>,
    }
);

/// `UserInfoSnapshot`
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Snapshot {
    #[serde(rename = "id")]
    _id: Option<i64>,
    #[serde(rename = "code")]
    _code: Option<String>,
    uid: Option<String>,
    username: Option<String>,
    first_name: Option<String>,
    surname: Option<String>,
}

/// `EventDataValue`; Java replaces missing dates with the current one.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DataValue {
    created: String,
    last_updated: String,
    value: Option<String>,
    provided_elsewhere: Option<bool>,
    created_by_user_info: Option<Snapshot>,
    last_updated_by_user_info: Option<Snapshot>,
}

fn db(e: sqlx::Error) -> NotPorted {
    tracing::warn!(error = %e, "tracker query failed");
    NotPorted("database")
}

fn text(value: Option<&String>) -> Option<View> {
    value.map(|v| View::text(v))
}

fn snapshot(user: &Snapshot) -> View {
    object([
        ("uid", text(user.uid.as_ref())),
        ("username", text(user.username.as_ref())),
        ("firstName", text(user.first_name.as_ref())),
        ("surname", text(user.surname.as_ref())),
    ])
}

fn snapshot_of(json: Option<&String>) -> Result<Option<View>, NotPorted> {
    let Some(json) = json else {
        return Ok(None);
    };
    let user: Option<Snapshot> =
        serde_json::from_str(json).map_err(|_| NotPorted("user of an event"))?;
    Ok(user.as_ref().map(snapshot))
}

fn user(users: &[User], id: Option<i64>) -> Option<View> {
    let user = users.iter().find(|u| Some(u.userinfoid) == id)?;
    Some(object([
        ("uid", text(user.uid.as_ref())),
        ("username", text(user.username.as_ref())),
        ("firstName", text(user.firstname.as_ref())),
        ("surname", text(user.surname.as_ref())),
        ("displayName", text(user.name.as_ref())),
    ]))
}

/// Milliseconds are always stored; anything else Java would have to parse.
fn date(stored: &str) -> Result<View, NotPorted> {
    let as_written = stored.len() == 23
        && stored.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b'T',
            13 | 16 => b == b':',
            19 => b == b'.',
            _ => b.is_ascii_digit(),
        });
    match as_written {
        true => Ok(View::text(stored)),
        false => Err(NotPorted("date of a data value")),
    }
}

/// The values the user can read, in the order of Java's set.
fn data_values(values: &JsonMembers, readable: impl Fn(&str) -> bool) -> Result<View, NotPorted> {
    // EventDataValue#hashCode: Objects.hash(dataElement)
    let hashes: Vec<i32> = values
        .keys()
        .map(|element| string_hash_code(element).wrapping_add(31))
        .collect();
    let order =
        hash_order(&hashes, Construction::Default).ok_or(NotPorted("order of data values"))?;
    let mut views = Vec::with_capacity(order.len());
    for (element, json) in order.into_iter().map(|i| &values.0[i]) {
        let value: DataValue =
            serde_json::from_str(json).map_err(|_| NotPorted("stored data value"))?;
        if !readable(element) {
            continue;
        }
        views.push(object([
            ("createdAt", Some(date(&value.created)?)),
            ("updatedAt", Some(date(&value.last_updated)?)),
            (
                "providedElsewhere",
                Some(View::flag(value.provided_elsewhere.unwrap_or(false))),
            ),
            ("dataElement", Some(View::text(element))),
            ("value", text(value.value.as_ref())),
            (
                "createdBy",
                value.created_by_user_info.as_ref().map(snapshot),
            ),
            (
                "updatedBy",
                value.last_updated_by_user_info.as_ref().map(snapshot),
            ),
        ]));
    }
    Ok(View::List(views))
}

/// The event by its uid `$1`. Its organisation unit is below one of `$3` or, if the program is
/// protected or closed, `$4`; its category options are readable by the user `$5` with the groups
/// `$6` (`HibernateAccessControlStore#createDataReadableAocQuery`). None of it for superusers, `$2`.
fn event_sql() -> String {
    let date = |column: &str| {
        format!("to_char(date_trunc('milliseconds', ev.{column}), 'YYYY-MM-DD\"T\"HH24:MI:SS.MS')")
    };
    let below = |units: &str| {
        format!(
            "ou.path like any (select concat(o.path, '%') from organisationunit o where o.uid = any({units}))"
        )
    };
    format!(
        "select ev.eventid id, ev.status, p.uid program, p.sharing::text program_sharing, \
           ps.uid stage, ps.sharing::text stage_sharing, ou.uid org_unit, {occurred} occurred, \
           {created} created, {created_at_client} created_at_client, {updated} updated, \
           {updated_at_client} updated_at_client, aoc.uid option_combo, \
           array(select co.uid from categoryoptioncombos_categoryoptions x \
             join categoryoption co on co.categoryoptionid = x.categoryoptionid \
             where x.categoryoptioncomboid = aoc.categoryoptioncomboid) options, \
           ev.completedby completed_by, {completed} completed, ST_AsBinary(ev.geometry) geometry, \
           ev.createdbyuserinfo::text created_by, ev.lastupdatedbyuserinfo::text updated_by, \
           ev.eventdatavalues::text \"values\", ev.assigneduserid assigned, \
           exists (select 1 from relationshipitem r where r.singleeventid = ev.eventid) related \
         from singleevent ev \
         join programstage ps on ps.programstageid = ev.programstageid \
         join program p on p.programid = ps.programid \
         join organisationunit ou on ou.organisationunitid = ev.organisationunitid \
         join categoryoptioncombo aoc on aoc.categoryoptioncomboid = ev.attributeoptioncomboid \
         where ev.uid = $1 and not ev.deleted and p.type = 'WITHOUT_REGISTRATION' and ($2 or ( \
           (p.accesslevel in ('OPEN', 'AUDITED') and {search} \
             or p.accesslevel in ('PROTECTED', 'CLOSED') and {capture}) \
           and exists (select 1 from categorycombos_optioncombos ccoc \
             join categorycombo cc on cc.categorycomboid = ccoc.categorycomboid \
             where ccoc.categoryoptioncomboid = aoc.categoryoptioncomboid \
               and (cc.name = 'default' or cc.datadimensiontype = 'ATTRIBUTE' and not exists ( \
                 select 1 from categoryoptioncombos_categoryoptions x \
                 join categoryoption co on co.categoryoptionid = x.categoryoptionid \
                 where x.categoryoptioncomboid = aoc.categoryoptioncomboid \
                   and not coalesce(co.sharing->>'owner' is null or co.sharing->>'owner' = $5 \
                     or co.sharing->>'public' like '__r_____' or co.sharing->>'public' is null \
                     or (jsonb_has_user_id(co.sharing, $5) \
                       and jsonb_check_user_access(co.sharing, $5, '__r_____')) \
                     or ($6 <> '{{}}' and jsonb_has_user_group_ids(co.sharing, $6) \
                       and jsonb_check_user_groups_access(co.sharing, '__r_____', $6)), false)))) \
         ))",
        occurred = date("occurreddate"),
        created = date("created"),
        created_at_client = date("createdatclient"),
        updated = date("lastupdated"),
        updated_at_client = date("lastupdatedatclient"),
        completed = date("completeddate"),
        search = below("$3"),
        capture = below("$4"),
    )
}

fn access(user: &dhis_acl::User, class: &str, sharing: Option<&str>) -> Result<Access, NotPorted> {
    let schema = by_klass(class).ok_or(NotPorted("schema"))?;
    let sharing = acl_sharing(sharing).ok_or(NotPorted("stored sharing"))?;
    get_access(user, schema, &sharing).ok_or(NotPorted("access"))
}

/// `None`: there is no such event for this user.
async fn event(
    pool: &PgPool,
    uid: &str,
    current: &CurrentUser,
    fields: &Fields,
) -> Result<Option<View>, NotPorted> {
    let identity = (current.identity.as_ref()).ok_or(NotPorted("session identity unknown"))?;
    let details = (identity.details.as_ref()).ok_or(NotPorted("session identity unknown"))?;
    let authorities = (current.authorities.as_deref()).ok_or(NotPorted("authorities"))?;
    let superuser = current.is_super() == Some(true);
    let acl_user = dhis_acl::User {
        superuser,
        uid: &identity.uid,
        group_ids: &identity.group_ids,
        authorities,
    };

    let search: Vec<&String> = (details.org_units.iter())
        .chain(&details.search_org_units)
        .collect();
    let event: Option<Event> = sqlx::query_as(AssertSqlSafe(event_sql()))
        .bind(uid)
        .bind(superuser)
        .bind(search)
        .bind(&details.org_units)
        .bind(&identity.uid)
        .bind(format!("{{{}}}", identity.group_ids.join(",")))
        .fetch_optional(pool)
        .await
        .map_err(db)?;
    let Some(event) = event else {
        return Ok(None);
    };
    let program = access(
        &acl_user,
        "org.hisp.dhis.program.Program",
        event.program_sharing.as_deref(),
    )?;
    let stage = access(
        &acl_user,
        "org.hisp.dhis.program.ProgramStage",
        event.stage_sharing.as_deref(),
    )?;
    let data = |access: &Access| access.data.is_some_and(|(read, _)| read);
    // the programs are those of `ProgramService#getAllPrograms`, which the user can read
    if !program.read || !data(&program) || !stage.read || !data(&stage) {
        return Ok(None);
    }
    if event.related && fields.has("relationships") {
        return Err(NotPorted("relationships"));
    }
    if event.options.len() > 1 {
        return Err(NotPorted("order of category options"));
    }

    let values: JsonMembers =
        serde_json::from_str(&event.values).map_err(|_| NotPorted("stored data values"))?;
    let elements: Vec<&str> = values.keys().collect();
    let found: Vec<(String, Option<String>)> =
        sqlx::query_as("select uid, sharing::text from dataelement where uid = any($1)")
            .bind(elements)
            .fetch_all(pool)
            .await
            .map_err(db)?;
    let mut readable = Vec::with_capacity(found.len());
    for (uid, sharing) in &found {
        let class = "org.hisp.dhis.dataelement.DataElement";
        if access(&acl_user, class, sharing.as_deref())?.read {
            readable.push(uid.as_str());
        }
    }

    let notes: Vec<Note> = sqlx::query_as(
        "select uid, to_char(date_trunc('milliseconds', created), 'YYYY-MM-DD\"T\"HH24:MI:SS.MS') created, \
           notetext \"text\", lastupdatedby \"by\" \
         from note where singleeventid = $1 order by note.created, noteid",
    )
    .bind(event.id)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    let ids: Vec<i64> = (notes.iter().filter_map(|n| n.by))
        .chain(event.assigned)
        .collect();
    let users: Vec<User> = sqlx::query_as(
        "select userinfoid, uid, username, firstname, surname, name from userinfo \
         where userinfoid = any($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    let notes = notes.iter().map(|note| {
        object([
            ("note", Some(View::text(&note.uid))),
            ("storedAt", Some(View::text(&note.created))),
            ("value", text(note.text.as_ref())),
            ("createdBy", user(&users, note.by)),
        ])
    });

    let geometry = match &event.geometry {
        None => None,
        Some(wkb) => Some(View::Json(geo_json(wkb).ok_or(NotPorted("geometry"))?)),
    };
    Ok(Some(object([
        ("event", Some(View::text(uid))),
        ("status", Some(View::text(&event.status))),
        ("program", Some(View::text(&event.program))),
        ("programStage", Some(View::text(&event.stage))),
        ("orgUnit", Some(View::text(&event.org_unit))),
        ("relationships", Some(View::List(vec![]))),
        ("occurredAt", Some(View::text(&event.occurred))),
        ("followUp", Some(View::flag(false))),
        ("deleted", Some(View::flag(false))),
        ("createdAt", Some(View::text(&event.created))),
        ("createdAtClient", text(event.created_at_client.as_ref())),
        ("updatedAt", Some(View::text(&event.updated))),
        ("updatedAtClient", text(event.updated_at_client.as_ref())),
        (
            "attributeOptionCombo",
            Some(View::text(&event.option_combo)),
        ),
        ("attributeCategoryOptions", text(event.options.first())),
        ("completedBy", text(event.completed_by.as_ref())),
        ("completedAt", text(event.completed.as_ref())),
        ("geometry", geometry),
        ("assignedUser", user(&users, event.assigned)),
        ("createdBy", snapshot_of(event.created_by.as_ref())?),
        ("updatedBy", snapshot_of(event.updated_by.as_ref())?),
        (
            "dataValues",
            Some(data_values(&values, |element| readable.contains(&element))?),
        ),
        ("notes", Some(View::List(notes.collect()))),
    ])))
}

async fn answer(
    state: &AppState,
    user: &CurrentUser,
    uid: &str,
    json: bool,
    params: Params,
) -> Result<Response, NotPorted> {
    if !json {
        return Err(NotPorted("content negotiation"));
    }
    if !is_valid_uid(uid) {
        return Err(NotPorted("invalid uid"));
    }
    let fields = fields(&params)?;
    if !only_uids(&params) {
        return Err(NotPorted("identifier scheme"));
    }
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let of_tracked_entity: bool =
        sqlx::query_scalar("select exists (select 1 from trackerevent where uid = $1)")
            .bind(uid)
            .fetch_one(pool)
            .await
            .map_err(db)?;
    if of_tracked_entity {
        return Err(NotPorted("event of a tracked entity"));
    }
    let details = (user.identity.as_ref())
        .and_then(|identity| identity.details.as_ref())
        .ok_or(NotPorted("session identity unknown"))?;
    // OperationsParamsValidator#validateUserScope refuses, for superusers too; the service takes
    // that for a mistake of its own
    if details.org_units.is_empty() && details.search_org_units.is_empty() {
        let message = "this must be a bug in how the EventOperationParams are built";
        return Ok(WebMessage::bad_request(message).into_response());
    }
    Ok(match event(pool, uid, user, &fields).await? {
        Some(event) => json_response(event.to_json(&fields)),
        None => WebMessage::not_found(format!("Event with id {uid} could not be found."))
            .into_response(),
    })
}

async fn get_event_by_uid(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    path: Result<Path<String>, PathRejection>,
    req: Request,
) -> Response {
    let Ok(Path(uid)) = path else {
        return fallback("path variable");
    };
    let params = Params::parse(req.uri().query());
    (answer(&state, &user, &uid, json_only(&req), params).await)
        .unwrap_or_else(|NotPorted(reason)| fallback(reason))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_values_in_the_order_of_the_set() {
        let value = r#"{"value":"1","created":"2026-05-04T10:20:30.123","lastUpdated":"2026-05-04T10:20:30.123","providedElsewhere":false}"#;
        let stored = format!(r#"{{"Crp0DEl0000":{value},"Crp0DEl0001":{value}}}"#);
        let values: JsonMembers = serde_json::from_str(&stored).unwrap();
        let json = |readable: fn(&str) -> bool| {
            data_values(&values, readable)
                .unwrap()
                .to_json(&Fields::parse("dataElement").unwrap())
        };
        // measured
        let both = r#"[{"dataElement":"Crp0DEl0001"},{"dataElement":"Crp0DEl0000"}]"#;
        assert_eq!(json(|_| true), both);
        assert_eq!(
            json(|e| e.ends_with('0')),
            r#"[{"dataElement":"Crp0DEl0000"}]"#
        );
    }

    #[test]
    fn identifier_schemes() {
        let uids = |query| only_uids(&Params::parse(Some(query)));
        assert!(uids("fields=*") && uids("idScheme=UID&orgUnitIdScheme=UID"));
        assert!(!uids("idScheme=CODE") && !uids("dataElementIdScheme=") && !uids("idScheme=uid"));
    }

    #[test]
    fn paths() {
        assert!(is_path("/api/tracker/events/CrpTrkEvnt1"));
        assert!(!is_path("/api/tracker/events") && !is_path("/api/tracker/events/a/changeLogs"));
    }
}
