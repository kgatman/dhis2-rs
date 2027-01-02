//! Ported from `org.hisp.dhis.webapi.controller.AnalyticsController` (partial).
//!
//! | Java handler | Mapping below `/api/analytics` | Status |
//! |---|---|---|
//! | `getJson` | `GET` | totals of data elements by period and organisation unit |
//! | all others | | Java |
//!
//! Rust answers when `dx`, `pe` and `ou` are each given once, `dx` as a dimension: numeric data
//! elements that are summed, averaged, counted, or of which the lowest or highest value counts;
//! months, quarters, half-years and years; organisation units by uid. Everything else is Java's,
//! and so is whatever it refuses.
//!
//! The tables are made by Java. When they are not in this database, it answers.
//!
//! Rows and items are in the order of Java's hash tables. For rows that depends on how many
//! processors Java has, so the order can differ there; no client can rely on it.
//!
//! Measured against Java at the pinned ref (ci/e2e/compare-analytics.py).

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::response::Response;
use axum::routing::get;
use dhis_acl::get_access;
use dhis_analytics::period::{Period, short_type_days};
use dhis_analytics::query::{Aggregation, Dimension, Query};
use dhis_analytics::value::rounded_text;
use dhis_auth::CurrentUser;
use dhis_core_model::java::hash::{Construction, hash_order, string_hash_code};
use dhis_core_model::java::json::write_string;
use dhis_core_model::jsonb::translate;
use dhis_core_model::locale::Locale;
use dhis_core_model::settings::Settings;
use dhis_core_model::uid::is_valid_uid;
use dhis_schema::registered::by_klass;
use http::{HeaderValue, header};
use sqlx::{AssertSqlSafe, PgPool, Row};

use super::me_controller::json_only;
use super::metadata_controller::translation_locale;
use super::metadata_object::{NotPorted, acl_sharing};
use super::settings_controller::system_settings;
use crate::http::{fallback, json_response};
use crate::params::Params;
use crate::{AppState, Authenticated};

pub const PATH: &str = "/api/analytics";

/// Java refuses when one of its queries finds more rows.
const MAX_LIMIT: &str = "keyAnalyticsMaxLimit";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route(PATH, get(get_json))
}

fn db(e: sqlx::Error) -> NotPorted {
    // also when there are no analytics tables
    tracing::warn!(error = %e, "analytics query failed");
    NotPorted("database")
}

/// Which of the three dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Data,
    Period,
    OrgUnit,
}

impl Kind {
    fn id(self) -> &'static str {
        match self {
            Self::Data => "dx",
            Self::Period => "pe",
            Self::OrgUnit => "ou",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Data => "Data",
            Self::Period => "Period",
            Self::OrgUnit => "Organisation unit",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Requested {
    kind: Kind,
    filter: bool,
    items: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct Criteria {
    /// The data, then the other dimensions, then the filters, in the order of the request.
    dimensions: Vec<Requested>,
    skip_meta: bool,
    skip_data: bool,
    ignore_limit: bool,
    short_names: bool,
}

fn flag(params: &Params, name: &str) -> Result<bool, NotPorted> {
    match params.all(name)[..] {
        [] | ["false"] => Ok(false),
        ["true"] => Ok(true),
        _ => Err(NotPorted("parameter value")),
    }
}

fn criteria(params: &Params) -> Result<Criteria, NotPorted> {
    let known = |name: &str| {
        matches!(
            name,
            "dimension" | "filter" | "skipMeta" | "skipData" | "ignoreLimit" | "displayProperty"
        )
    };
    if !params.names().all(known) {
        return Err(NotPorted("parameter"));
    }
    let mut dimensions: Vec<Requested> = Vec::with_capacity(3);
    for (name, filter) in [("dimension", false), ("filter", true)] {
        for text in params.string_set(name).unwrap_or_default() {
            let (id, items) = text.split_once(':').ok_or(NotPorted("dimension"))?;
            let kind = match id {
                "dx" => Kind::Data,
                "pe" => Kind::Period,
                "ou" => Kind::OrgUnit,
                _ => return Err(NotPorted("dimension")),
            };
            if dimensions.iter().any(|d| d.kind == kind) || (kind == Kind::Data && filter) {
                return Err(NotPorted("dimension"));
            }
            let mut distinct: Vec<String> = Vec::new();
            for item in items.split(';') {
                let simple = match kind {
                    Kind::Period => Period::parse(item).is_some(),
                    _ => is_valid_uid(item),
                };
                if !simple {
                    return Err(NotPorted("dimension item"));
                }
                if !distinct.iter().any(|d| d == item) {
                    distinct.push(item.to_string());
                } else if kind == Kind::Data {
                    return Err(NotPorted("repeated data element"));
                }
            }
            dimensions.push(Requested {
                kind,
                filter,
                items: distinct,
            });
        }
    }
    if dimensions.len() != 3 {
        return Err(NotPorted("dimensions"));
    }
    // DataQueryParams#addDimension
    dimensions.sort_by_key(|d| d.kind != Kind::Data);
    Ok(Criteria {
        dimensions,
        skip_meta: flag(params, "skipMeta")?,
        skip_data: flag(params, "skipData")?,
        ignore_limit: flag(params, "ignoreLimit")?,
        short_names: match params.all("displayProperty")[..] {
            [] | ["NAME"] => false,
            ["SHORTNAME"] => true,
            _ => return Err(NotPorted("parameter value")),
        },
    })
}

/// `WebCache#getCacheControlFor`
fn cache_control(settings: &Settings) -> Result<String, NotPorted> {
    if settings.system_string("keyAnalyticsCacheTtlMode") != "FIXED" {
        return Err(NotPorted("progressive caching"));
    }
    let seconds = match settings.system_string("keyCacheStrategy").as_str() {
        "NO_CACHE" => return Ok("no-cache".to_string()),
        "CACHE_1_MINUTE" => 60,
        "CACHE_5_MINUTES" => 300,
        "CACHE_10_MINUTES" => 600,
        "CACHE_15_MINUTES" => 900,
        "CACHE_30_MINUTES" => 1800,
        "CACHE_1_HOUR" => 3600,
        "CACHE_TWO_WEEKS" => 1_209_600,
        _ => return Err(NotPorted("cache strategy")),
    };
    match settings.system_string("keyCacheability").as_str() {
        "PUBLIC" => Ok(format!("max-age={seconds}, public")),
        "PRIVATE" => Ok(format!("max-age={seconds}, private")),
        _ => Err(NotPorted("cacheability")),
    }
}

/// A name and a short name, as the user sees them.
struct Labels<'a> {
    locale: &'a Locale,
    short: bool,
}

impl Labels<'_> {
    fn of(
        &self,
        translations: Option<&String>,
        name: &str,
        short_name: Option<&String>,
    ) -> Result<String, NotPorted> {
        let translations = translations.map(String::as_str);
        let translated = |key, default| {
            translate(translations, self.locale, key, default).ok_or(NotPorted("translations"))
        };
        if self.short
            && let Some(short) = translated("SHORT_NAME", short_name.map(String::as_str))?
        {
            return Ok(short);
        }
        translated("NAME", Some(name))?.ok_or(NotPorted("name"))
    }
}

/// A data element or an organisation unit.
struct Item {
    uid: String,
    label: String,
}

/// uid, name, short name, translations
type Named = (String, String, Option<String>, Option<String>);

/// The same, path, level
type Placed = (String, String, Option<String>, Option<String>, String, i32);

const NUMERIC: [&str; 7] = [
    "NUMBER",
    "UNIT_INTERVAL",
    "PERCENTAGE",
    "INTEGER",
    "INTEGER_POSITIVE",
    "INTEGER_NEGATIVE",
    "INTEGER_ZERO_OR_POSITIVE",
];

/// `AnalyticsAggregationType`, those where the period is aggregated like the organisation unit.
fn function(aggregation: &str) -> Option<&'static str> {
    Some(match aggregation {
        "SUM" => "sum",
        "AVERAGE" => "avg",
        "COUNT" => "count",
        "MIN" => "min",
        "MAX" => "max",
        _ => return None,
    })
}

struct Elements {
    items: Vec<Item>,
    aggregations: Vec<Aggregation>,
}

/// The data elements, which the user has to be able to read.
async fn elements(
    pool: &PgPool,
    current: &CurrentUser,
    uids: &[String],
    shortest_period: i32,
    labels: &Labels<'_>,
) -> Result<Elements, NotPorted> {
    let identity = (current.identity.as_ref()).ok_or(NotPorted("session identity unknown"))?;
    let authorities = (current.authorities.as_deref()).ok_or(NotPorted("authorities"))?;
    let acl_user = dhis_acl::User {
        superuser: current.is_super() == Some(true),
        uid: &identity.uid,
        group_ids: &identity.group_ids,
        authorities,
    };
    let schema = by_klass("org.hisp.dhis.dataelement.DataElement").ok_or(NotPorted("schema"))?;
    let rows = sqlx::query(
        "select uid, name, shortname, translations::text, sharing::text, domaintype, valuetype, aggregationtype, \
           array(select distinct pt.name from datasetelement e join dataset ds on ds.datasetid = e.datasetid \
             join periodtype pt on pt.periodtypeid = ds.periodtypeid where e.dataelementid = de.dataelementid) periods \
         from dataelement de where uid = any($1)",
    )
    .bind(uids)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    let mut found = Elements {
        items: Vec::with_capacity(uids.len()),
        aggregations: Vec::new(),
    };
    for uid in uids {
        // indicators and program indicators, and what does not exist or cannot be read
        let row = (rows.iter())
            .find(|r| r.try_get::<&str, _>("uid").is_ok_and(|u| u == uid))
            .ok_or(NotPorted("data item"))?;
        let text = |column: &str| row.try_get::<Option<String>, _>(column).map_err(db);
        let sharing = acl_sharing(text("sharing")?.as_deref()).ok_or(NotPorted("sharing"))?;
        let access = get_access(&acl_user, schema, &sharing).ok_or(NotPorted("access"))?;
        if !access.read {
            return Err(NotPorted("data item"));
        }
        let value_type = text("valuetype")?.unwrap_or_default();
        if text("domaintype")?.as_deref() != Some("AGGREGATE")
            || !NUMERIC.contains(&value_type.as_str())
        {
            return Err(NotPorted("type of data element"));
        }
        let function = text("aggregationtype")?
            .as_deref()
            .and_then(function)
            .ok_or(NotPorted("aggregation type"))?;
        if function == "avg" {
            // QueryPlannerUtils#isDisaggregation: data of longer periods than asked for
            let periods: Vec<String> = row.try_get("periods").map_err(db)?;
            let same = |p: &String| short_type_days(p).is_some_and(|days| days <= shortest_period);
            if !periods.iter().all(same) {
                return Err(NotPorted("average of longer periods"));
            }
        }
        let name = text("name")?.ok_or(NotPorted("name"))?;
        found.items.push(Item {
            uid: uid.clone(),
            label: labels.of(
                text("translations")?.as_ref(),
                &name,
                text("shortname")?.as_ref(),
            )?,
        });
        let group = (found.aggregations.iter_mut()).find(|a| a.function == function);
        match group {
            Some(group) => group.elements.push(uid.clone()),
            None => found.aggregations.push(Aggregation {
                function,
                elements: vec![uid.clone()],
            }),
        }
    }
    Ok(found)
}

struct OrgUnit {
    item: Item,
    level: i32,
}

/// The organisation units, which have to be below those whose data the user can view
/// (`DefaultAnalyticsSecurityManager#decideAccess`).
async fn org_units(
    pool: &PgPool,
    uids: &[String],
    visible: &[String],
    max_level: Option<i32>,
    labels: &Labels<'_>,
) -> Result<Vec<OrgUnit>, NotPorted> {
    let rows: Vec<Placed> = sqlx::query_as(
        "select uid, name, shortname, translations::text, path, hierarchylevel from organisationunit \
         where uid = any($1)",
    )
    .bind(uids)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    uids.iter()
        .map(|uid| {
            let (_, name, short, translations, path, level) =
                (rows.iter())
                    .find(|r| r.0 == *uid)
                    .ok_or(NotPorted("organisation unit"))?;
            let refused = !visible.is_empty()
                && (!path.split('/').any(|p| visible.iter().any(|v| v == p))
                    || max_level.is_some_and(|max| *level > max));
            if refused {
                return Err(NotPorted("organisation unit out of the user's view"));
            }
            Ok(OrgUnit {
                item: Item {
                    uid: uid.clone(),
                    label: labels.of(translations.as_ref(), name, short.as_ref())?,
                },
                level: *level,
            })
        })
        .collect()
}

/// `{"name": ...}` of everything that occurs, like a `HashMap`: a later entry replaces the name
/// of an earlier one in its place.
#[derive(Default)]
struct Items(Vec<(String, String)>);

impl Items {
    fn put(&mut self, key: &str, name: &str) {
        match self.0.iter_mut().find(|(k, _)| k == key) {
            Some((_, old)) => *old = name.to_string(),
            None => self.0.push((key.to_string(), name.to_string())),
        }
    }
}

/// The order of a hash table with these keys, as far as it is known here: Java makes trees of
/// full bins. No client can rely on it.
fn order<'a>(keys: impl Iterator<Item = &'a str>, construction: Construction) -> Vec<usize> {
    let hashes: Vec<i32> = keys.map(string_hash_code).collect();
    hash_order(&hashes, construction).unwrap_or_else(|| (0..hashes.len()).collect())
}

fn write_array<'a>(out: &mut String, items: impl Iterator<Item = &'a str>) {
    out.push('[');
    for (i, item) in items.enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_string(out, item);
    }
    out.push(']');
}

/// `MetadataHandler#addMetaData`
async fn write_metadata(
    out: &mut String,
    pool: &PgPool,
    criteria: &Criteria,
    elements: &[Item],
    units: &[OrgUnit],
    labels: &Labels<'_>,
) -> Result<(), NotPorted> {
    // DataElement#getCategoryOptionCombos: also those of other combinations in data sets
    let combos: Vec<(String, Named)> = sqlx::query_as::<_, (String, String, String, Option<String>)>(
        "select distinct de.uid, coc.uid, coc.name, coc.translations::text from dataelement de \
         join categorycombos_optioncombos x on x.categorycomboid = de.categorycomboid \
           or x.categorycomboid in (select e.categorycomboid from datasetelement e where e.dataelementid = de.dataelementid) \
         join categoryoptioncombo coc on coc.categoryoptioncomboid = x.categoryoptioncomboid \
         where de.uid = any($1)",
    )
    .bind(elements.iter().map(|e| &e.uid).collect::<Vec<_>>())
    .fetch_all(pool)
    .await
    .map_err(db)?
    .into_iter()
    // the short name is the name
    .map(|(de, uid, name, translations)| (de, (uid, name.clone(), Some(name), translations)))
    .collect();

    let mut items = Items::default();
    let mut combo_ids: Vec<&str> = Vec::new();
    for dimension in &criteria.dimensions {
        match dimension.kind {
            Kind::Data => {
                for element in elements {
                    items.put(&element.uid, &element.label);
                    for (_, (uid, name, short, translations)) in
                        combos.iter().filter(|(de, _)| *de == element.uid)
                    {
                        let label = labels.of(translations.as_ref(), name, short.as_ref())?;
                        items.put(uid, &label);
                        if !combo_ids.contains(&uid.as_str()) {
                            combo_ids.push(uid);
                        }
                    }
                }
            }
            Kind::Period => {
                for period in dimension.items.iter().filter_map(|i| Period::parse(i)) {
                    items.put(&period.iso, &period.name());
                }
            }
            Kind::OrgUnit => {
                for unit in units {
                    items.put(&unit.item.uid, &unit.item.label);
                }
                // no ancestors: Java looks for them in a list that it never fills
            }
        }
        items.put(dimension.kind.id(), dimension.kind.name());
    }

    out.push_str("{\"items\":{");
    let sequence = order(
        items.0.iter().map(|(k, _)| k.as_str()),
        Construction::Default,
    );
    for (i, (key, name)) in sequence.into_iter().map(|i| &items.0[i]).enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_string(out, key);
        out.push_str(":{\"name\":");
        write_string(out, name);
        out.push('}');
    }
    out.push_str("},\"dimensions\":{");
    for kind in [Kind::Data, Kind::Period, Kind::OrgUnit] {
        let of_kind = criteria.dimensions.iter().filter(|d| d.kind == kind);
        write_string(out, kind.id());
        out.push(':');
        write_array(out, of_kind.flat_map(|d| &d.items).map(String::as_str));
        out.push(',');
    }
    out.push_str("\"co\":");
    let sequence = order(combo_ids.iter().copied(), Construction::Presized);
    write_array(out, sequence.into_iter().map(|i| combo_ids[i]));
    out.push_str("}}");
    Ok(())
}

fn write_header(out: &mut String, name: &str, column: &str, meta: bool) {
    if !out.ends_with('[') {
        out.push(',');
    }
    let (value_type, class) = match meta {
        true => ("TEXT", "String"),
        false => ("NUMBER", "Double"),
    };
    out.push_str(&format!(
        "{{\"name\":\"{name}\",\"column\":\"{column}\",\"valueType\":\"{value_type}\",\
         \"type\":\"java.lang.{class}\",\"hidden\":false,\"meta\":{meta}}}"
    ));
}

/// The rows: the items of the dimensions, and the value.
async fn values(
    pool: &PgPool,
    criteria: &Criteria,
    elements: &Elements,
    units: &[OrgUnit],
    limit: Option<i64>,
) -> Result<Vec<Vec<String>>, NotPorted> {
    let periods: Vec<Period> = (criteria.dimensions.iter())
        .filter(|d| d.kind == Kind::Period)
        .flat_map(|d| d.items.iter().filter_map(|i| Period::parse(i)))
        .collect();
    let dimensions: Vec<Option<Dimension>> = (criteria.dimensions.iter())
        .map(|d| match d.kind {
            Kind::Data => None,
            Kind::Period => Some(Dimension::of(
                d.filter,
                (periods.iter()).map(|p| (p.kind.column().to_string(), p.iso.as_str())),
            )),
            Kind::OrgUnit => Some(Dimension::of(
                d.filter,
                (units.iter()).map(|u| (format!("uidlevel{}", u.level), u.item.uid.as_str())),
            )),
        })
        .collect();
    let width = criteria.dimensions.iter().filter(|d| !d.filter).count();
    let mut years: Vec<i32> = periods.iter().map(|p| p.year).collect();
    years.sort_unstable();
    years.dedup();
    let query = Query {
        dimensions,
        aggregations: elements.aggregations.clone(),
        years,
    };
    let mut sql = query.sql();
    if let Some(limit) = limit {
        sql.push_str(&format!(" limit {}", limit + 1));
    }
    let found = sqlx::query(AssertSqlSafe(sql))
        .fetch_all(pool)
        .await
        .map_err(db)?;
    if limit.is_some_and(|limit| found.len() as i64 > limit) {
        return Err(NotPorted("more rows than allowed"));
    }
    let mut keys = Vec::with_capacity(found.len());
    let mut rows = Vec::with_capacity(found.len());
    for row in &found {
        let mut cells = (0..width)
            .map(|i| row.try_get(i))
            .collect::<sqlx::Result<Vec<String>>>()
            .map_err(db)?;
        keys.push(cells.join("-"));
        cells.push(rounded_text(row.try_get(width).map_err(db)?));
        rows.push(cells);
    }
    let sequence = order(keys.iter().map(String::as_str), Construction::Default);
    Ok(sequence
        .into_iter()
        .map(|i| std::mem::take(&mut rows[i]))
        .collect())
}

async fn answer(
    state: &AppState,
    user: &CurrentUser,
    json: bool,
    params: Params,
) -> Result<Response, NotPorted> {
    if !json {
        return Err(NotPorted("content negotiation"));
    }
    let criteria = criteria(&params)?;
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let settings = system_settings(state).await?;
    let cache_control = cache_control(&settings)?;
    // SystemSettings#isHideUnapprovedDataInAnalytics
    if settings.as_int("keyIgnoreAnalyticsApprovalYearThreshold", -1) >= 0 {
        return Err(NotPorted("data approval"));
    }
    if settings.system_string("keyCalendar") != "iso8601" {
        return Err(NotPorted("calendar"));
    }
    let ui_locale = (user.settings.as_ref())
        .and_then(|s| s.get("keyUiLocale"))
        .ok_or(NotPorted("locale"))?;
    if ui_locale != "\"en\"" {
        return Err(NotPorted("names of periods"));
    }
    let locale = translation_locale(user, "").ok_or(NotPorted("locale"))?;
    let locale = Locale::parse(&locale).map_err(|_| NotPorted("locale"))?;
    let labels = Labels {
        locale: &locale,
        short: criteria.short_names,
    };

    let identity = (user.identity.as_ref()).ok_or(NotPorted("session identity unknown"))?;
    let details = (identity.details.as_ref()).ok_or(NotPorted("session identity unknown"))?;
    let constraints: Option<(Option<i32>, bool)> = sqlx::query_as(
        "select dataviewmaxorgunitlevel, exists (select 1 from users_catdimensionconstraints c where c.userid = u.userinfoid) \
           or exists (select 1 from users_cogsdimensionconstraints c where c.userid = u.userinfoid) \
         from userinfo u where uid = $1",
    )
    .bind(&identity.uid)
    .fetch_optional(pool)
    .await
    .map_err(db)?;
    let Some((max_level, false)) = constraints else {
        return Err(NotPorted("dimension constraints"));
    };

    let of_kind = |kind| {
        (criteria.dimensions.iter())
            .find(|d| d.kind == kind)
            .map(|d| &d.items[..])
            .unwrap_or_default()
    };
    let shortest_period = (of_kind(Kind::Period).iter())
        .filter_map(|p| Some(Period::parse(p)?.kind.days()))
        .min()
        .unwrap_or_default();
    let units = org_units(
        pool,
        of_kind(Kind::OrgUnit),
        &details.data_org_units,
        max_level,
        &labels,
    )
    .await?;
    let elements = elements(pool, user, of_kind(Kind::Data), shortest_period, &labels).await?;

    let limit = Some(i64::from(settings.as_int(MAX_LIMIT, 100_000)))
        .filter(|limit| *limit > 0 && !criteria.ignore_limit);
    let rows = match criteria.skip_data {
        true => vec![],
        false => values(pool, &criteria, &elements, &units, limit).await?,
    };

    let mut body = String::from("{\"headers\":[");
    let mut width = 0;
    if !criteria.skip_data {
        for dimension in criteria.dimensions.iter().filter(|d| !d.filter) {
            write_header(&mut body, dimension.kind.id(), dimension.kind.name(), true);
            width += 1;
        }
        write_header(&mut body, "value", "Value", false);
        width += 1;
    }
    body.push_str("],\"metaData\":");
    if criteria.skip_meta {
        body.push_str("{}");
    } else {
        let elements = &elements.items;
        write_metadata(&mut body, pool, &criteria, elements, &units, &labels).await?;
    }
    body.push_str(&format!(
        ",\"rowContext\":{{}},\"headerWidth\":{width},\"rows\":["
    ));
    for (i, row) in rows.iter().enumerate() {
        if i > 0 {
            body.push(',');
        }
        write_array(&mut body, row.iter().map(String::as_str));
    }
    // ListGrid#getWidth: of the first row
    let row_width = rows.first().map_or(0, Vec::len);
    body.push_str(&format!(
        "],\"height\":{},\"width\":{row_width}}}",
        rows.len()
    ));
    let mut response = json_response(body);
    let value = HeaderValue::from_str(&cache_control).map_err(|_| NotPorted("cache control"))?;
    response.headers_mut().insert(header::CACHE_CONTROL, value);
    Ok(response)
}

async fn get_json(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    req: Request,
) -> Response {
    let params = Params::parse(req.uri().query());
    (answer(&state, &user, json_only(&req), params).await)
        .unwrap_or_else(|NotPorted(reason)| fallback(reason))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(query: &str) -> Result<Criteria, NotPorted> {
        criteria(&Params::parse(Some(query)))
    }

    #[test]
    fn requests_for_rust() {
        let c = read("filter=ou:Crp0OrgU001&dimension=pe:202501;2025;202501&dimension=dx:CrpAnaDEl01&skipMeta=true").unwrap();
        let kinds: Vec<(Kind, bool)> = c.dimensions.iter().map(|d| (d.kind, d.filter)).collect();
        assert_eq!(
            kinds,
            [
                (Kind::Data, false),
                (Kind::Period, false),
                (Kind::OrgUnit, true)
            ]
        );
        assert_eq!(c.dimensions[1].items, ["202501", "2025"]);
        assert!(c.skip_meta && !c.skip_data && !c.short_names);
    }

    #[test]
    fn requests_for_java() {
        let base = "dimension=pe:202501&dimension=ou:Crp0OrgU001";
        for more in [
            "",
            "&dimension=dx:CrpAnaDEl01&dimension=co",
            "&filter=dx:CrpAnaDEl01",
            "&dimension=dx:CrpAnaDEl01.HllvX50cXC0",
            "&dimension=dx:CrpAnaDEl01;CrpAnaDEl01",
            "&dimension=dx:CrpAnaDEl01;",
            "&dimension=dx",
            "&dimension=dx:CrpAnaDEl01&filter=ou:Crp0OrgU002",
            "&dimension=dx:CrpAnaDEl01&order=ASC",
            "&dimension=dx:CrpAnaDEl01&skipMeta=yes",
            "&dimension=dx:CrpAnaDEl01&displayProperty=name",
        ] {
            assert!(read(&format!("{base}{more}")).is_err(), "{more}");
        }
        for (pe, ou) in [
            ("LAST_12_MONTHS", "Crp0OrgU001"),
            ("202501", "USER_ORGUNIT"),
            ("202501", "LEVEL-2"),
        ] {
            let query = format!("dimension=dx:CrpAnaDEl01&dimension=pe:{pe}&dimension=ou:{ou}");
            assert!(read(&query).is_err(), "{query}");
        }
    }

    #[test]
    fn caching() {
        let of = |rows: &[(&str, &str)]| {
            cache_control(&Settings::of(rows.iter().map(|(k, v)| (*k, Some(*v))))).ok()
        };
        assert_eq!(of(&[]).as_deref(), Some("max-age=60, public"));
        assert_eq!(
            of(&[("keyCacheStrategy", "NO_CACHE")]).as_deref(),
            Some("no-cache")
        );
        assert_eq!(
            of(&[
                ("keyCacheStrategy", "CACHE_1_HOUR"),
                ("keyCacheability", "PRIVATE")
            ])
            .as_deref(),
            Some("max-age=3600, private")
        );
        assert_eq!(of(&[("keyCacheStrategy", "CACHE_6AM_TOMORROW")]), None);
        assert_eq!(of(&[("keyAnalyticsCacheTtlMode", "PROGRESSIVE")]), None);
    }
}
