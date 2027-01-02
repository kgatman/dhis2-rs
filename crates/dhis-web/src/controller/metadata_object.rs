//! `AbstractFullReadOnlyController#getObject`: `GET /api/{type}/{uid}`, for the types in
//! [`GIST_TYPES`](super::metadata_controller::GIST_TYPES).
//!
//! Java loads the entity (sharing-filtered: an unreadable object is a 404), fills `access` and the
//! sharing display names when they are requested, and serialises it with the field filter's copy of
//! its JSON mapper (`FieldFilterService`). Here the entity's row is read with SQL built from the
//! generated mappings, turned into a [`Node`] tree in the mapper's property order
//! (`dhis_schema::jackson`) and filtered with the ported `FieldPathHelper`.
//!
//! Supported so far: simple persisted properties, `sharing` (with display names), `translations`,
//! `attributeValues`, references to users (`UserPropertyTransformer`) and the ids of other
//! references, `displayName`/`displayShortName`/`displayDescription`/`displayFormName`, `user`,
//! `access`, `href`; fields of referenced objects and collections at any depth and of the attributes
//! in `attributeValues` ([`nested`]). Anything else that the requested fields include goes to Java.

use std::collections::HashSet;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use dhis_auth::CurrentUser;
use dhis_core_model::criteria::{Criteria, FILTER_PERIOD, Item};
use dhis_core_model::jsonb::{self, RenderKind};
use dhis_core_model::locale::Locale;
use dhis_query::attribute_flags::{OBJECT_TYPES, flag_sql, object_type, object_types_column};
use dhis_query::field_filter::{Node, Transforms, select};
use dhis_query::gist::output::Cell;
use dhis_query::gist::plan::ColumnType;
use dhis_schema::hibernate::{self, Entity};
use dhis_schema::registered::{self, RegisteredSchema};
use dhis_schema::{Property, jackson};
use http::{HeaderValue, header};
use serde_json::Value;

use super::metadata_controller::{
    GIST_TYPES, decode, java_date, json_requested, translation_locale,
};
use crate::http::paths::api_path;
use crate::http::web_message::WebMessage;
use crate::http::{RequestContext, fallback, json_response};
use crate::params::Params;
use crate::{AppState, Authenticated};

pub(crate) mod csv;
pub(crate) mod list;
pub(crate) mod me;
mod nested;
pub mod sharing;
pub(crate) mod users;
pub mod write;

use nested::Child;

pub fn routes() -> Router<Arc<AppState>> {
    let mut r = Router::new();
    for singular in GIST_TYPES {
        let schema = registered::by_singular(singular).expect("registered schema");
        let endpoint = schema.controller_path();
        r = r.route(
            &format!("/api{endpoint}/{{uid}}"),
            get(
                move |state: State<Arc<AppState>>,
                      user: Authenticated,
                      uid: Path<String>,
                      req: Request| { get_object(state, user, uid, req, schema) },
            ),
        );
        // the last two have a route of their own for other methods
        for property in ["{property}", "sharing", "translations"] {
            r = r.route(
                &format!("/api{endpoint}/{{uid}}/{property}"),
                get(
                    move |state: State<Arc<AppState>>, user: Authenticated, req: Request| {
                        get_object_property(state, user, req, schema)
                    },
                ),
            );
        }
    }
    r
}

/// `/api/{type}/{uid}` paths the handler serves (authentication needs the settings for the
/// translation locale).
pub fn is_object_path(normalized_path: &str) -> bool {
    GIST_TYPES.iter().any(|s| {
        registered::by_singular(s)
            .map(|schema| schema.controller_path())
            .is_some_and(|e| {
                normalized_path
                    .strip_prefix("/api")
                    .and_then(|p| p.strip_prefix(e.as_str()))
                    .and_then(|p| p.strip_prefix('/'))
                    .is_some_and(is_uid_segment)
            })
    })
}

/// `/api/{type}/{uid}/{property}`.
pub fn is_property_path(normalized_path: &str) -> bool {
    normalized_path
        .rsplit_once('/')
        .is_some_and(|(object, _)| is_object_path(object))
}

/// The mapping's pattern `{uid:[a-zA-Z0-9]{11}}`.
fn is_uid_segment(s: &str) -> bool {
    s.len() == 11 && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct NotPorted(pub &'static str);

/// What each written property needs.
enum Source {
    /// A selected column.
    Column(usize),
    Sharing(usize),
    Translations(usize),
    AttributeValues(usize),
    /// `UserPropertyTransformer`: columns of a joined `userinfo` row.
    User(UserCols),
    /// The id of a referenced object (`{"id": ...}`); `?` marks one not reproducible here.
    RefId(usize),
    /// `getTranslation(key, base)`.
    Translated {
        key: &'static str,
        base: Base,
    },
    Access,
    Href,
    /// A collection selected as a JSON array (`json_agg`).
    Collection {
        index: usize,
        kind: CollectionKind,
    },
    /// A fixed value (constant getters, defaults of unmapped fields).
    Fixed(Node),
    /// A collection only reproduced when empty (its row count); otherwise the request goes to Java.
    EmptyOnly(usize, &'static str),
    /// A text value computed in SQL; `?` marks a value not reproducible here.
    Unanimous(usize),
    /// A value that is only reproduced when null (left out); otherwise the request goes to Java.
    NullOnly(usize),
    /// `getUid()` (`getDimensionItem()`).
    Uid(usize),
    /// A boolean computed in SQL.
    Bool(usize),
    /// `Attribute#getObjectTypes()`: an `EnumSet`'s names collected into a `HashSet`.
    ObjectTypes(usize),
    /// `isDefault()`: `"default".equals(name)`.
    IsDefault(usize),
    /// `getLegendSet()`: the first of the legend sets, as a reference.
    FirstRef(usize),
    /// `jbObjectStyle`: an `ObjectStyle`.
    Style(usize),
    /// `jbSectionRenderType`, `jbValueRenderType`: a `DeviceRenderTypeMap`; its serializer writes
    /// only the `type` of each device.
    RenderType(usize, RenderKind),
    /// `jsbBlockedOperators` ([`jsonb::query_operators`]).
    Operators(usize),
    /// `jsbProgramCategoryMappings` ([`jsonb::category_mappings`]).
    CategoryMappings(usize),
    /// `jbTrackerDataView`: a `TrackerDataView`.
    TrackerDataView(usize),
    /// `jsbString`, `jbSet`: a `Set<String>` stored as a JSON array.
    StringSet(usize),
    /// `jbList`: a `List<String>` stored as a JSON array.
    StringList(usize),
    /// `FavoritableObject#isFavorite()`: whether the stored set has the user.
    Favorite(usize),
    /// The evaluation environments of a rule action ([`jsonb::evaluation_environments`]).
    Environments(usize),
    /// The translated names (or short names) of two referenced objects: for each its
    /// `[name, translations]`, null without the object.
    TwoNames {
        cells: [usize; 2],
        key: &'static str,
    },
    /// `Report#getRelatives()`: the flags of [`RELATIVE_PERIODS`] from the stored names.
    RelativePeriods(usize),
    /// `ReportParamsUserType`: reporting period and organisation unit, null when both are.
    ReportParams([usize; 2]),
    /// The criteria of saved filters.
    Criteria(usize, Criteria),
    /// The getters of `TrackedEntityFilter` that read its query criteria.
    OfEntityQuery(usize, EntityQueryGetter),
    /// `DataSet#getDataInputPeriods()`: `[iso period, opening date, closing date]` rows.
    InputPeriods(usize),
}

/// `RelativePeriods#setRelativePeriodsFromEnums`: each flag and its `RelativePeriodEnum`.
pub(crate) const RELATIVE_PERIODS: [(&str, &str); 45] = [
    ("thisDay", "TODAY"),
    ("yesterday", "YESTERDAY"),
    ("last3Days", "LAST_3_DAYS"),
    ("last7Days", "LAST_7_DAYS"),
    ("last14Days", "LAST_14_DAYS"),
    ("last30Days", "LAST_30_DAYS"),
    ("last60Days", "LAST_60_DAYS"),
    ("last90Days", "LAST_90_DAYS"),
    ("last180Days", "LAST_180_DAYS"),
    ("thisMonth", "THIS_MONTH"),
    ("lastMonth", "LAST_MONTH"),
    ("thisBimonth", "THIS_BIMONTH"),
    ("lastBimonth", "LAST_BIMONTH"),
    ("thisQuarter", "THIS_QUARTER"),
    ("lastQuarter", "LAST_QUARTER"),
    ("thisSixMonth", "THIS_SIX_MONTH"),
    ("lastSixMonth", "LAST_SIX_MONTH"),
    ("weeksThisYear", "WEEKS_THIS_YEAR"),
    ("monthsThisYear", "MONTHS_THIS_YEAR"),
    ("biMonthsThisYear", "BIMONTHS_THIS_YEAR"),
    ("quartersThisYear", "QUARTERS_THIS_YEAR"),
    ("thisYear", "THIS_YEAR"),
    ("monthsLastYear", "MONTHS_LAST_YEAR"),
    ("quartersLastYear", "QUARTERS_LAST_YEAR"),
    ("lastYear", "LAST_YEAR"),
    ("last5Years", "LAST_5_YEARS"),
    ("last10Years", "LAST_10_YEARS"),
    ("last12Months", "LAST_12_MONTHS"),
    ("last6Months", "LAST_6_MONTHS"),
    ("last3Months", "LAST_3_MONTHS"),
    ("last6BiMonths", "LAST_6_BIMONTHS"),
    ("last4Quarters", "LAST_4_QUARTERS"),
    ("last2SixMonths", "LAST_2_SIXMONTHS"),
    ("thisFinancialYear", "THIS_FINANCIAL_YEAR"),
    ("lastFinancialYear", "LAST_FINANCIAL_YEAR"),
    ("last5FinancialYears", "LAST_5_FINANCIAL_YEARS"),
    ("last10FinancialYears", "LAST_10_FINANCIAL_YEARS"),
    ("thisWeek", "THIS_WEEK"),
    ("lastWeek", "LAST_WEEK"),
    ("thisBiWeek", "THIS_BIWEEK"),
    ("lastBiWeek", "LAST_BIWEEK"),
    ("last4Weeks", "LAST_4_WEEKS"),
    ("last4BiWeeks", "LAST_4_BIWEEKS"),
    ("last12Weeks", "LAST_12_WEEKS"),
    ("last52Weeks", "LAST_52_WEEKS"),
];

#[derive(Clone, Copy)]
enum EntityQueryGetter {
    /// `getEnrollmentStatus()`
    Status,
    /// `isFollowup()`: false without criteria
    Followup,
    /// `getEnrollmentCreatedPeriod()`: the buffers of a relative date filter
    CreatedPeriod,
}

#[derive(Clone, Copy)]
enum CollectionKind {
    /// Identifiable items: `[{"id": ...}]`.
    Refs,
    /// Users through `UserPropertyTransformer`.
    Users,
    /// `[{"id": ...}]` written whatever the field filter says (no schema for the item type).
    IdMaps,
    /// Plain values (`Set<String>` iterates in hash order).
    Values { string_set: bool },
}

enum Base {
    Column(usize),
    Null,
    /// `getFormNameFallback()`: the form name unless empty, else the display name.
    FormNameFallback {
        form_name: usize,
        name: usize,
    },
}

#[derive(Clone, Copy)]
struct UserCols {
    uid: usize,
    code: usize,
    name: usize,
    first: usize,
    surname: usize,
    username: usize,
    /// `None`: the type has no translations (`User` is not translatable).
    translations: Option<usize>,
}

struct Select<'u> {
    columns: Vec<(String, ColumnType)>,
    joins: Vec<String>,
    /// The references and collections written with more than the id.
    children: Vec<Child<'u>>,
    acl_user: dhis_acl::User<'u>,
    locale: Locale,
}

impl Select<'_> {
    fn add(&mut self, expr: String, ty: ColumnType) -> usize {
        if let Some(i) = self.columns.iter().position(|(e, _)| *e == expr) {
            return i;
        }
        self.columns.push((expr, ty));
        self.columns.len() - 1
    }
}

fn mapped_column(entity: &Entity, field: &str) -> Option<String> {
    let m = entity.properties.get(field)?;
    let getter = m.getter && !name_getter(entity, field);
    (m.kind == "property" && !m.formula && !getter && m.column_table.is_none())
        .then(|| m.column.clone())
        .flatten()
}

/// `CategoryOptionCombo#getName()`: the stored name, which `prepare_with` requires (without one
/// Java builds the name from the category options).
fn name_getter(entity: &Entity, field: &str) -> bool {
    field == "name" && entity.table.as_deref() == Some("categoryoptioncombo")
}

fn column_type(p: &Property, entity: &Entity) -> Result<(String, ColumnType), NotPorted> {
    let field = p.field_name.as_deref().ok_or(NotPorted("no field"))?;
    let m = entity
        .properties
        .get(field)
        .ok_or(NotPorted("property not mapped"))?;
    let getter = m.getter && !name_getter(entity, field);
    if m.kind != "property" || m.formula || getter || m.column_table.is_some() {
        return Err(NotPorted("mapping kind"));
    }
    let col = m.column.clone().ok_or(NotPorted("no column"))?;
    if p.property_type.name() == "CONSTANT" {
        return match m.hibernate_type.as_deref() {
            Some("enum-string") => Ok((format!("e.{col}"), ColumnType::Text)),
            _ => dhis_query::gist::plan::serialized_enum(entity, p, "e")
                .map(|name| (name, ColumnType::Text))
                .ok_or(NotPorted("enum mapping")),
        };
    }
    let ty = match p.klass.as_deref() {
        Some("java.lang.String") => ColumnType::Text,
        Some("java.lang.Double" | "double") => ColumnType::Double,
        Some("java.lang.Integer" | "int") => ColumnType::Int,
        Some("java.lang.Long" | "long") => ColumnType::Long,
        Some("java.lang.Boolean" | "boolean") => ColumnType::Bool,
        Some("java.util.Date") => ColumnType::Timestamp,
        _ => return Err(NotPorted("property type")),
    };
    let ok = match m.hibernate_type.as_deref() {
        None => true,
        Some("text" | "string") => ty == ColumnType::Text,
        Some("timestamp" | "date") => ty == ColumnType::Timestamp,
        Some("double") => ty == ColumnType::Double,
        Some("integer") => ty == ColumnType::Int,
        Some("long") => ty == ColumnType::Long,
        Some("boolean" | "java.lang.Boolean") => ty == ColumnType::Bool,
        _ => false,
    };
    if !ok {
        return Err(NotPorted("hibernate type"));
    }
    Ok((format!("e.{col}"), ty))
}

/// The entity's own and joined columns for the written properties that are included.
fn plan_sources(
    schema: &'static RegisteredSchema,
    entity: &'static Entity,
    includes: &std::collections::BTreeSet<String>,
    sel: &mut Select<'_>,
) -> Result<Vec<(&'static str, Source)>, NotPorted> {
    let props = jackson::properties(&schema.klass).ok_or(NotPorted("no jackson properties"))?;
    let translations_col = mapped_column(entity, "translations");
    let mut user_joins: Vec<(String, UserCols)> = Vec::new();
    let mut user_ref = |sel: &mut Select<'_>, fk: &str| -> Result<UserCols, NotPorted> {
        if let Some((_, c)) = user_joins.iter().find(|(k, _)| k == fk) {
            return Ok(*c);
        }
        let user = hibernate::entity("org.hisp.dhis.user.User").ok_or(NotPorted("user mapping"))?;
        let id = &user.id.as_ref().ok_or(NotPorted("user id"))?.column;
        let alias = format!("u{}", user_joins.len());
        sel.joins.push(format!(
            " left join {} {alias} on {alias}.{id} = e.{fk}",
            user.table.as_deref().ok_or(NotPorted("user table"))?
        ));
        let c = |f: &str| -> Result<String, NotPorted> {
            Ok(format!(
                "{alias}.{}",
                mapped_column(user, f).ok_or(NotPorted("user column"))?
            ))
        };
        let cols = UserCols {
            uid: sel.add(c("uid")?, ColumnType::Text),
            code: sel.add(c("code")?, ColumnType::Text),
            name: sel.add(c("name")?, ColumnType::Text),
            first: sel.add(c("firstName")?, ColumnType::Text),
            surname: sel.add(c("surname")?, ColumnType::Text),
            username: sel.add(c("username")?, ColumnType::Text),
            translations: mapped_column(user, "translations")
                .map(|t| sel.add(format!("{alias}.{t}::text"), ColumnType::Text)),
        };
        user_joins.push((fk.to_string(), cols));
        Ok(cols)
    };
    let created_by_fk = entity
        .properties
        .get("createdBy")
        .filter(|m| m.kind == "many-to-one")
        .and_then(|m| m.column.clone());

    let mut out = Vec::new();
    for jp in props {
        let name = jp.name.as_str();
        if !includes.contains(name) {
            continue;
        }
        let key: &'static str = &jp.name;
        let translate = |sel: &mut Select<'_>, tkey: &'static str, base: &str| {
            sel.add(
                format!(
                    "e.{}",
                    translations_col
                        .as_deref()
                        .ok_or(NotPorted("no translations"))?
                ) + "::text",
                ColumnType::Text,
            );
            // an unmapped base field (e.g. Option#shortName) is null
            let base = match mapped_column(entity, base) {
                Some(col) => Base::Column(sel.add(format!("e.{col}"), ColumnType::Text)),
                None if schema.property(base).is_some_and(|p| !p.persisted) => Base::Null,
                None => return Err(NotPorted("translation base")),
            };
            Ok::<_, NotPorted>(Source::Translated { key: tkey, base })
        };
        if let Some(o) = class_override(schema, entity, name, sel, includes)? {
            if let Some(src) = o {
                out.push((key, src));
            }
            continue;
        }
        let src = match name {
            "displayName" => translate(sel, "NAME", "name")?,
            "displayShortName" => translate(sel, "SHORT_NAME", "shortName")?,
            "displayDescription" => translate(sel, "DESCRIPTION", "description")?,
            "displayFormName" if mapped_column(entity, "formName").is_none() => {
                // no form name: getFormNameFallback() is the display name
                let n = mapped_column(entity, "name").ok_or(NotPorted("name"))?;
                sel.add(
                    format!(
                        "e.{}::text",
                        translations_col.as_deref().ok_or(NotPorted("tr"))?
                    ),
                    ColumnType::Text,
                );
                let name = sel.add(format!("e.{n}"), ColumnType::Text);
                Source::Translated {
                    key: "FORM_NAME",
                    base: Base::FormNameFallback {
                        form_name: usize::MAX,
                        name,
                    },
                }
            }
            "displayFormName" => {
                let form = mapped_column(entity, "formName").ok_or(NotPorted("form name"))?;
                let n = mapped_column(entity, "name").ok_or(NotPorted("name"))?;
                sel.add(
                    format!(
                        "e.{}::text",
                        translations_col.as_deref().ok_or(NotPorted("tr"))?
                    ),
                    ColumnType::Text,
                );
                Source::Translated {
                    key: "FORM_NAME",
                    base: Base::FormNameFallback {
                        form_name: sel.add(format!("e.{form}"), ColumnType::Text),
                        name: sel.add(format!("e.{n}"), ColumnType::Text),
                    },
                }
            }
            "user" => match created_by_fk.as_deref() {
                Some(fk) => Source::User(user_ref(sel, fk)?),
                // the field is not mapped for this type: always null
                None => continue,
            },
            "dimensionItem" => Source::Uid(sel.add(
                format!(
                    "e.{}",
                    mapped_column(entity, "uid").ok_or(NotPorted("uid"))?
                ),
                ColumnType::Text,
            )),
            // the field of the base class, which nothing sets
            "dimensionItemType" if schema.simple_name() == "ValidationRule" => continue,
            "dimensionItemType" => Source::Fixed(Node::Scalar(Value::String(
                dimension_item_type(&schema.klass)
                    .ok_or(NotPorted("dimension item type"))?
                    .into(),
            ))),
            "queryMods" => continue,
            "formType" => Source::Column(sel.add(form_type_sql(schema, entity)?, ColumnType::Text)),
            "optionSetValue" => {
                let fk = entity
                    .properties
                    .get("optionSet")
                    .filter(|m| m.kind == "many-to-one")
                    .and_then(|m| m.column.as_deref())
                    .ok_or(NotPorted("optionSet"))?;
                Source::Bool(sel.add(format!("e.{fk} is not null"), ColumnType::Bool))
            }
            "isDefault" if DEFAULT_NAMED.contains(&schema.klass.as_str()) => {
                Source::IsDefault(sel.add(
                    format!(
                        "e.{}",
                        mapped_column(entity, "name").ok_or(NotPorted("name"))?
                    ),
                    ColumnType::Text,
                ))
            }
            "legendSet" if schema.property("legendSets").is_some_and(|p| p.persisted) => {
                let p = schema
                    .property("legendSets")
                    .ok_or(NotPorted("legendSets"))?;
                let (expr, _) = collection_sql(entity, p)?;
                Source::FirstRef(sel.add(expr, ColumnType::Text))
            }
            "access" => {
                // without mapped sharing the object keeps `new Sharing()`
                if let Some(col) = mapped_column(entity, "sharing") {
                    sel.add(format!("e.{col}::text"), ColumnType::Text);
                }
                Source::Access
            }
            "href" => Source::Href,
            // BaseNameableObject#getFormName returns a field that types without a mapped form
            // name (e.g. Constant) never set: always null, so never written
            "formName" if mapped_column(entity, "formName").is_none() => continue,
            _ => {
                let p = schema.property(name).ok_or(NotPorted("unknown property"))?;
                if !p.persisted {
                    // inherited fields the type does not map keep their initial value
                    if p.field_name
                        .as_deref()
                        .is_none_or(|f| !entity.properties.contains_key(f))
                    {
                        match name {
                            "sharing" => {
                                out.push((key, Source::Fixed(empty_sharing())));
                                continue;
                            }
                            "attributeValues" => {
                                out.push((key, Source::Fixed(attribute_values_node(vec![]))));
                                continue;
                            }
                            "translations" => {
                                out.push((key, Source::Fixed(Node::Array(vec![]))));
                                continue;
                            }
                            "createdBy" | "lastUpdatedBy" | "shortName" | "code"
                            | "description" => {
                                continue;
                            }
                            _ => {}
                        }
                    }
                    tracing::debug!(class = %schema.klass, property = name, "computed property not ported");
                    return Err(NotPorted("computed property"));
                }
                if let Some(m) = p
                    .field_name
                    .as_deref()
                    .and_then(|f| entity.properties.get(f))
                {
                    // sets and lists stored as a JSON array
                    let json_set = match m.hibernate_type.as_deref() {
                        Some("jsbString" | "jbSet") => {
                            Some(Source::StringSet as fn(usize) -> Source)
                        }
                        Some("jbList") => Some(Source::StringList as _),
                        Some("jsbBlockedOperators") => Some(Source::Operators as _),
                        Some("jsbProgramCategoryMappings") => Some(Source::CategoryMappings as _),
                        _ => None,
                    };
                    if let Some(source) = json_set {
                        let col = m.column.as_deref().ok_or(NotPorted("col"))?;
                        let i = sel.add(format!("e.{col}::text"), ColumnType::Text);
                        out.push((key, source(i)));
                        continue;
                    }
                    // criteria stored as JSON: an object, or the list of event filters
                    if let Some(c) = m.hibernate_type.as_deref().and_then(Criteria::of_type) {
                        let col = m.column.as_deref().ok_or(NotPorted("col"))?;
                        let i = sel.add(format!("e.{col}::text"), ColumnType::Text);
                        out.push((key, Source::Criteria(i, c)));
                        continue;
                    }
                    if m.element_class.as_deref() == Some("org.hisp.dhis.dataset.DataInputPeriod") {
                        let owner = &entity.id.as_ref().ok_or(NotPorted("id"))?.column;
                        let fk = m.key_column.as_deref().ok_or(NotPorted("key"))?;
                        let date = |c: &str| format!("to_char(i.{c}, 'YYYY-MM-DD HH24:MI:SS.US')");
                        let i = sel.add(
                            format!(
                                "(select json_agg(json_build_array(p.iso, {}, {})) from datainputperiod i \
                                 join period p on p.periodid = i.periodid where i.{fk} = e.{owner})::text",
                                date("openingdate"),
                                date("closingdate")
                            ),
                            ColumnType::Text,
                        );
                        out.push((key, Source::InputPeriods(i)));
                        continue;
                    }
                }
                if p.collection
                    && !matches!(
                        entity
                            .properties
                            .get(p.field_name.as_deref().unwrap_or(""))
                            .and_then(|m| m.hibernate_type.as_deref()),
                        Some("jblTranslations")
                    )
                {
                    let (expr, kind) = match collection_sql(entity, p) {
                        Ok(x) => x,
                        // still reproducible when empty: `[]`
                        Err(e) => match collection_count_sql(entity, p) {
                            Some(count) => {
                                out.push((
                                    key,
                                    Source::EmptyOnly(sel.add(count, ColumnType::Long), e.0),
                                ));
                                continue;
                            }
                            None => return Err(e),
                        },
                    };
                    out.push((
                        key,
                        Source::Collection {
                            index: sel.add(expr, ColumnType::Text),
                            kind,
                        },
                    ));
                    continue;
                }
                let field = p.field_name.as_deref().ok_or(NotPorted("no field"))?;
                let m = entity
                    .properties
                    .get(field)
                    .ok_or(NotPorted("property not mapped"))?;
                match (m.kind.as_str(), m.hibernate_type.as_deref()) {
                    ("property", Some("jsbObjectSharing")) => {
                        let col = m.column.as_deref().ok_or(NotPorted("col"))?;
                        Source::Sharing(sel.add(format!("e.{col}::text"), ColumnType::Text))
                    }
                    ("property", Some("jblTranslations")) => {
                        let col = m.column.as_deref().ok_or(NotPorted("col"))?;
                        Source::Translations(sel.add(format!("e.{col}::text"), ColumnType::Text))
                    }
                    ("property", Some("jsbAttributeValues")) => {
                        let col = m.column.as_deref().ok_or(NotPorted("col"))?;
                        Source::AttributeValues(sel.add(format!("e.{col}::text"), ColumnType::Text))
                    }
                    ("many-to-one", _) => {
                        let fk = m.column.as_deref().ok_or(NotPorted("fk"))?;
                        // Jackson finds the serializer on `IdentifiableObject#getLastUpdatedBy`
                        // also where an override (`Section`) hides the transformer from the schema
                        if (p.property_transformer || field == "lastUpdatedBy")
                            && m.column_table.is_none()
                            && p.klass.as_deref() == Some("org.hisp.dhis.user.User")
                        {
                            Source::User(user_ref(sel, fk)?)
                        } else if p.klass.as_deref() == Some("org.hisp.dhis.period.PeriodType") {
                            // JacksonPeriodTypeSerializer: getName(), the discriminator
                            Source::Column(sel.add(
                                format!(
                                    "(select t.name from periodtype t where t.periodtypeid = e.{fk})"
                                ),
                                ColumnType::Text,
                            ))
                        } else if let Some((_, tid)) = m.class.as_deref().and_then(embedded_entity)
                        {
                            // read by its database id (see `nested`)
                            let target = m.class.as_deref().and_then(hibernate::entity);
                            let table = target
                                .and_then(|t| t.table.as_deref())
                                .ok_or(NotPorted("table"))?;
                            Source::RefId(sel.add(
                                format!(
                                    "(select t.{tid}::text from {table} t where t.{tid} = e.{fk})"
                                ),
                                ColumnType::Text,
                            ))
                        } else {
                            let target = m
                                .class
                                .as_deref()
                                .and_then(hibernate::entity)
                                .filter(|t| t.is_plain_class())
                                .ok_or(NotPorted("reference target"))?;
                            let uid =
                                mapped_column(target, "uid").ok_or(NotPorted("target uid"))?;
                            let tid = &target.id.as_ref().ok_or(NotPorted("target id"))?.column;
                            let table = target.table.as_deref().ok_or(NotPorted("table"))?;
                            let expr = match &m.column_table {
                                None => {
                                    format!(
                                        "(select t.{uid} from {table} t where t.{tid} = e.{fk})"
                                    )
                                }
                                // the join column kept in a secondary table of this type
                                Some(st) => {
                                    let id = &entity.id.as_ref().ok_or(NotPorted("id"))?.column;
                                    let key = match entity.secondary_tables.get(st) {
                                        Some(k) => k.as_deref().unwrap_or(id),
                                        None => return Err(NotPorted("secondary table")),
                                    };
                                    format!(
                                        "(select t.{uid} from {table} t join {st} s on s.{fk} = t.{tid} where s.{key} = e.{id})"
                                    )
                                }
                            };
                            Source::RefId(sel.add(expr, ColumnType::Text))
                        }
                    }
                    // geometries (GeoJSON through Jackson) not reproduced yet: only absence
                    ("property", None)
                        if p.klass.as_deref() == Some("org.locationtech.jts.geom.Geometry") =>
                    {
                        let col = m.column.as_deref().ok_or(NotPorted("col"))?;
                        Source::NullOnly(sel.add(
                            format!("case when e.{col} is null then null else 'x' end"),
                            ColumnType::Text,
                        ))
                    }
                    (
                        "property",
                        Some(
                            t @ ("jbObjectStyle"
                            | "jbSectionRenderType"
                            | "jbValueRenderType"
                            | "jbTrackerDataView"
                            | "jsbProgramRuleEvaluationEnvironments"),
                        ),
                    ) => {
                        let col = m.column.as_deref().ok_or(NotPorted("col"))?;
                        let i = sel.add(format!("e.{col}::text"), ColumnType::Text);
                        match t {
                            "jbObjectStyle" => Source::Style(i),
                            "jbSectionRenderType" => Source::RenderType(i, RenderKind::Section),
                            "jbValueRenderType" => Source::RenderType(i, RenderKind::Value),
                            "jbTrackerDataView" => Source::TrackerDataView(i),
                            _ => Source::Environments(i),
                        }
                    }
                    // JsonBinaryPlainStringType: the JSON text itself
                    ("property", Some("jbPlainString")) => {
                        let col = m.column.as_deref().ok_or(NotPorted("col"))?;
                        Source::Column(sel.add(format!("e.{col}::text"), ColumnType::Text))
                    }
                    // JSON values not reproduced yet: only their absence is
                    ("property", Some("jbValueTypeOptions")) => {
                        let col = m.column.as_deref().ok_or(NotPorted("col"))?;
                        Source::NullOnly(sel.add(format!("e.{col}::text"), ColumnType::Text))
                    }
                    ("property", _) => {
                        let (expr, ty) = column_type(p, entity)?;
                        Source::Column(sel.add(super_select(&expr, ty), ty))
                    }
                    _ => return Err(NotPorted("property kind")),
                }
            }
        };
        out.push((key, src));
    }
    nested::plan_children(schema, entity, includes, &mut out, sel)?;
    Ok(out)
}

/// An object without a uid that is written inside its owner (`EmbeddedObject`, not
/// identifiable), like `DataSetElement`: its schema and id column.
fn embedded_entity(klass: &str) -> Option<(&'static RegisteredSchema, &'static str)> {
    let schema = registered::by_klass(klass)?;
    let entity = hibernate::entity(klass).filter(|e| e.is_plain_class())?;
    // DataElementOperand has computed identity (`getUid()`)
    if schema.identifiable_object
        || entity.properties.contains_key("uid")
        || klass == "org.hisp.dhis.dataelement.DataElementOperand"
    {
        return None;
    }
    Some((schema, entity.id.as_ref()?.column.as_str()))
}

/// `getFormType()` of `DataSet` and `ProgramStage`.
fn form_type_sql(schema: &RegisteredSchema, entity: &Entity) -> Result<String, NotPorted> {
    let (sections, needs_html) = match schema.simple_name() {
        "DataSet" => ("sections", true),
        "ProgramStage" => ("programStageSections", false),
        _ => return Err(NotPorted("form type")),
    };
    let form = entity
        .properties
        .get("dataEntryForm")
        .and_then(|m| m.column.as_deref())
        .ok_or(NotPorted("form"))?;
    let sections = schema.property(sections).ok_or(NotPorted("sections"))?;
    let count = collection_count_sql(entity, sections).ok_or(NotPorted("sections"))?;
    // DataEntryForm#hasForm(): String#trim strips every character up to a space
    let custom = if needs_html {
        format!(
            "exists (select 1 from dataentryform f where f.dataentryformid = e.{form} \
             and f.htmlcode ~ '[^\\x01-\\x20]')"
        )
    } else {
        format!("e.{form} is not null")
    };
    Ok(format!(
        "case when {custom} then 'CUSTOM' when {count} > 0 then 'SECTION' else 'DEFAULT' end"
    ))
}

/// The objects `DashboardItem#getEmbeddedItem()` looks at, in its order: their column, and the one
/// of `interpretation` that refers to the same object.
const DASHBOARD_EMBEDDED: [(&str, &str); 5] = [
    ("visualizationid", "visualizationid"),
    ("eventchartid", "eventchartid"),
    ("eventreport", "eventreportid"),
    ("eventvisualizationid", "eventvisualizationid"),
    ("mapid", "mapid"),
];

/// The link tables of `DashboardItem`, in the order `getType()` looks at them.
const DASHBOARD_LINKS: [(&str, &str); 3] = [
    ("dashboarditem_users", "USERS"),
    ("dashboarditem_reports", "REPORTS"),
    ("dashboarditem_resources", "RESOURCES"),
];

/// `DashboardItem#getType()`.
fn dashboard_item_type_sql() -> String {
    let set = |column: &str, ty: &str| format!(" when e.{column} is not null then '{ty}'");
    let mut sql = String::from("(case");
    for (column, ty) in [
        ("visualizationid", "VISUALIZATION"),
        ("eventchartid", "EVENT_CHART"),
        ("eventreport", "EVENT_REPORT"),
        ("eventvisualizationid", "EVENT_VISUALIZATION"),
        ("mapid", "MAP"),
        ("textcontent", "TEXT"),
    ] {
        sql += &set(column, ty);
    }
    for (table, ty) in DASHBOARD_LINKS {
        sql += &format!(
            " when exists (select 1 from {table} j where j.dashboarditemid = e.dashboarditemid) \
             then '{ty}'"
        );
    }
    sql + &set("messages", "MESSAGES") + &set("appkey", "APP") + " end)"
}

/// `DashboardItem#getContentCount()`.
fn dashboard_item_count_sql() -> String {
    let mut sql = String::from(
        "num_nonnulls(e.visualizationid, e.eventvisualizationid, e.eventchartid, e.mapid, \
         e.eventreport, e.textcontent, e.messages, e.appkey)",
    );
    for (table, _) in DASHBOARD_LINKS {
        sql += &format!(
            " + (select count(*) from {table} j where j.dashboarditemid = e.dashboarditemid)"
        );
    }
    format!("({sql})::bigint")
}

/// `getDisplay…()` getters of single types: the translation key and the untranslated property.
fn translated_label(simple_name: &str, name: &str) -> Option<(&'static str, &'static str)> {
    Some(match (simple_name, name) {
        ("ProgramStage", "displayExecutionDateLabel") => {
            ("EXECUTION_DATE_LABEL", "executionDateLabel")
        }
        ("ProgramStage", "displayDueDateLabel") => ("DUE_DATE_LABEL", "dueDateLabel"),
        ("ProgramStage", "displayProgramStageLabel") => {
            ("PROGRAM_STAGE_LABEL", "programStageLabel")
        }
        ("ProgramStage", "displayEventLabel") => ("EVENT_LABEL", "eventLabel"),
        ("ProgramStage", "displayEventsLabel") => ("EVENTS_LABEL", "eventsLabel"),
        ("Program", "displayEnrollmentDateLabel") => {
            ("ENROLLMENT_DATE_LABEL", "enrollmentDateLabel")
        }
        ("Program", "displayIncidentDateLabel") => ("INCIDENT_DATE_LABEL", "incidentDateLabel"),
        ("Program", "displayEnrollmentLabel") => ("ENROLLMENT_LABEL", "enrollmentLabel"),
        ("Program", "displayEnrollmentsLabel") => ("ENROLLMENTS_LABEL", "enrollmentsLabel"),
        ("Program", "displayFollowUpLabel") => ("FOLLOW_UP_LABEL", "followUpLabel"),
        ("Program", "displayOrgUnitLabel") => ("ORG_UNIT_LABEL", "orgUnitLabel"),
        ("Program", "displayRelationshipLabel") => ("RELATIONSHIP_LABEL", "relationshipLabel"),
        ("Program", "displayRelationshipsLabel") => ("RELATIONSHIPS_LABEL", "relationshipsLabel"),
        ("Program", "displayNoteLabel") => ("NOTE_LABEL", "noteLabel"),
        ("Program", "displayNotesLabel") => ("NOTES_LABEL", "notesLabel"),
        ("Program", "displayTrackedEntityAttributeLabel") => (
            "TRACKED_ENTITY_ATTRIBUTE_LABEL",
            "trackedEntityAttributeLabel",
        ),
        ("Program", "displayTrackedEntityAttributesLabel") => (
            "TRACKED_ENTITY_ATTRIBUTES_LABEL",
            "trackedEntityAttributesLabel",
        ),
        ("Program", "displayProgramStageLabel") => ("PROGRAM_STAGE_LABEL", "programStageLabel"),
        ("Program", "displayProgramStagesLabel") => ("PROGRAM_STAGES_LABEL", "programStagesLabel"),
        ("Program", "displayEventLabel") => ("EVENT_LABEL", "eventLabel"),
        ("Program", "displayEventsLabel") => ("EVENTS_LABEL", "eventsLabel"),
        ("ProgramRuleAction", "displayContent") => ("CONTENT", "content"),
        (
            "DataSetNotificationTemplate" | "ProgramNotificationTemplate",
            "displayMessageTemplate",
        ) => ("MESSAGE_TEMPLATE", "messageTemplate"),
        (
            "DataSetNotificationTemplate" | "ProgramNotificationTemplate",
            "displaySubjectTemplate",
        ) => ("SUBJECT_TEMPLATE", "subjectTemplate"),
        ("DashboardItem", "displayText") => ("TEXT", "text"),
        ("ValidationRule", "displayInstruction") => ("INSTRUCTION", "instruction"),
        ("ExternalMapLayer", "displayAttribution") => ("ATTRIBUTION", "attribution"),
        ("TrackedEntityType", "displayTrackedEntityTypesLabel") => {
            ("TRACKED_ENTITY_TYPES_LABEL", "trackedEntityTypesLabel")
        }
        ("RelationshipType", "displayFromToName") => ("RELATIONSHIP_FROM_TO_NAME", "fromToName"),
        ("RelationshipType", "displayToFromName") => ("RELATIONSHIP_TO_FROM_NAME", "toFromName"),
        _ => return None,
    })
}

/// Getters that particular classes override (read from their Java source). `Some(None)`: the
/// value is always null (not written); `None`: no override.
#[allow(clippy::type_complexity)]
fn class_override(
    schema: &RegisteredSchema,
    entity: &Entity,
    name: &str,
    sel: &mut Select<'_>,
    includes: &std::collections::BTreeSet<String>,
) -> Result<Option<Option<Source>>, NotPorted> {
    let simple = schema.simple_name();
    if let Some((key, base)) = translated_label(simple, name) {
        let tr = mapped_column(entity, "translations").ok_or(NotPorted("translations"))?;
        sel.add(format!("e.{tr}::text"), ColumnType::Text);
        let col = mapped_column(entity, base).ok_or(NotPorted("label"))?;
        return Ok(Some(Some(Source::Translated {
            key,
            base: Base::Column(sel.add(format!("e.{col}"), ColumnType::Text)),
        })));
    }
    Ok(Some(match (simple, name) {
        // no name is mapped, and nothing sets one
        (
            "ProgramRuleAction" | "ProgramStageDataElement" | "AnalyticsPeriodBoundary",
            "name" | "displayName",
        ) => None,
        // "{type or program} {attribute}"; they have no translations of their own
        (
            "TrackedEntityTypeAttribute" | "ProgramTrackedEntityAttribute",
            "name" | "displayName" | "displayShortName",
        ) => {
            let (key, column) = match name {
                "displayShortName" => ("SHORT_NAME", "shortName"),
                _ => ("NAME", "name"),
            };
            let mut part = |field: &str| -> Result<usize, NotPorted> {
                let m = entity.properties.get(field).ok_or(NotPorted("name part"))?;
                let target = m
                    .class
                    .as_deref()
                    .and_then(hibernate::entity)
                    .ok_or(NotPorted("name part"))?;
                let col = |f: &str| mapped_column(target, f).ok_or(NotPorted("name part"));
                Ok(sel.add(
                    format!(
                        "(select json_build_array(t.{}, t.{}::text)::text from {} t where t.{} = e.{})",
                        col(column)?,
                        col("translations")?,
                        target.table.as_deref().ok_or(NotPorted("table"))?,
                        target.id.as_ref().ok_or(NotPorted("id"))?.column,
                        m.column.as_deref().ok_or(NotPorted("name part"))?
                    ),
                    ColumnType::Text,
                ))
            };
            Some(Source::TwoNames {
                cells: if simple == "TrackedEntityTypeAttribute" {
                    [part("trackedEntityType")?, part("trackedEntityAttribute")?]
                } else {
                    [part("program")?, part("attribute")?]
                },
                key,
            })
        }
        ("Program", "registration" | "withoutRegistration") => {
            let col = mapped_column(entity, "programType").ok_or(NotPorted("program type"))?;
            let ty = if name == "registration" {
                "WITH_REGISTRATION"
            } else {
                "WITHOUT_REGISTRATION"
            };
            Some(Source::Bool(sel.add(
                format!("coalesce(e.{col} = '{ty}', false)"),
                ColumnType::Bool,
            )))
        }
        // transient; the controller sets it for some `fields` (see `prepare`)
        ("TrackedEntityAttribute", "trigramIndexed") => {
            Some(Source::Fixed(Node::Scalar(Value::Bool(false))))
        }
        ("TrackedEntityTypeAttribute" | "ProgramTrackedEntityAttribute", "valueType") => {
            Some(Source::Column(
                sel.add(
                    "(select t.valuetype from trackedentityattribute t \
             where t.trackedentityattributeid = e.trackedentityattributeid)"
                        .into(),
                    ColumnType::Text,
                ),
            ))
        }
        // DataSet: query modifiers and aggregation type are never set here
        ("DataSet", "aggregationType") => None,
        ("ProgramRuleAction", "templateUid") => {
            let fk = entity
                .properties
                .get("notificationTemplate")
                .and_then(|m| m.column.as_deref())
                .ok_or(NotPorted("template"))?;
            Some(Source::Column(sel.add(
                format!(
                    "(select t.uid from programnotificationtemplate t \
                     where t.programnotificationtemplateid = e.{fk})"
                ),
                ColumnType::Text,
            )))
        }
        // Section#getCategoryCombos(): each data element's combination in the section's data set
        // (DataElement#getDataElementCategoryCombo)
        ("Section", "categoryCombos") => {
            let ds = entity
                .properties
                .get("dataSet")
                .and_then(|m| m.column.as_deref())
                .ok_or(NotPorted("data set"))?;
            let id = &entity.id.as_ref().ok_or(NotPorted("id"))?.column;
            Some(Source::Collection {
                index: sel.add(
                    format!(
                        "(select json_agg(distinct c.uid) from sectiondataelements j \
                         join dataelement d on d.dataelementid = j.dataelementid \
                         left join datasetelement x on x.dataelementid = d.dataelementid \
                         and x.datasetid = e.{ds} join categorycombo c on \
                         c.categorycomboid = coalesce(x.categorycomboid, d.categorycomboid) \
                         where j.sectionid = e.{id})::text"
                    ),
                    ColumnType::Text,
                ),
                kind: CollectionKind::Refs,
            })
        }
        // fields of the base classes, which these types neither map nor set
        (
            "ValidationRule" | "ExpressionDimensionItem",
            "legendSet"
            | "aggregationType"
            | "aggregateExportCategoryOptionCombo"
            | "aggregateExportAttributeOptionCombo",
        ) => None,
        ("ValidationRule" | "ExpressionDimensionItem", "legendSets") => {
            Some(Source::Fixed(Node::Array(vec![])))
        }
        // SqlView has no translations: getDisplayName() is the name
        ("SqlView", "displayName") => {
            let col = mapped_column(entity, "name").ok_or(NotPorted("name"))?;
            Some(Source::Column(
                sel.add(format!("e.{col}"), ColumnType::Text),
            ))
        }
        ("Report", "relativePeriods") => {
            let col = mapped_column(entity, "rawPeriods").ok_or(NotPorted("periods"))?;
            Some(Source::RelativePeriods(
                sel.add(format!("e.{col}::text"), ColumnType::Text),
            ))
        }
        ("TrackedEntityFilter", "enrollmentStatus" | "followup" | "enrollmentCreatedPeriod") => {
            let col = mapped_column(entity, "entityQueryCriteria").ok_or(NotPorted("criteria"))?;
            let getter = match name {
                "enrollmentStatus" => EntityQueryGetter::Status,
                "followup" => EntityQueryGetter::Followup,
                _ => EntityQueryGetter::CreatedPeriod,
            };
            Some(Source::OfEntityQuery(
                sel.add(format!("e.{col}::text"), ColumnType::Text),
                getter,
            ))
        }
        ("DashboardItem", "href") => Some(Source::Column(
            sel.add("'/dashboardItems/' || e.uid".into(), ColumnType::Text),
        )),
        ("DashboardItem", "type") => Some(Source::Column(
            sel.add(dashboard_item_type_sql(), ColumnType::Text),
        )),
        ("DashboardItem", "contentCount") => Some(Source::Column(
            sel.add(dashboard_item_count_sql(), ColumnType::Long),
        )),
        ("DashboardItem", "interpretationCount" | "interpretationLikeCount") => {
            let value = match name {
                "interpretationCount" => "count(*)",
                _ => "coalesce(sum(i.likes), 0)",
            };
            // `getEmbeddedItem()`: the first of these that is set
            let mut cases = String::new();
            for (column, fk) in DASHBOARD_EMBEDDED {
                cases += &format!(
                    " when e.{column} is not null then \
                     (select {value} from interpretation i where i.{fk} = e.{column})"
                );
            }
            Some(Source::Column(sel.add(
                format!("(case{cases} else 0 end)::bigint"),
                ColumnType::Long,
            )))
        }
        (_, "favorite") if schema.property("favorites").is_some_and(|p| p.persisted) => {
            let col = mapped_column(entity, "favorites").ok_or(NotPorted("favorites"))?;
            Some(Source::Favorite(
                sel.add(format!("e.{col}::text"), ColumnType::Text),
            ))
        }
        ("Dashboard", "itemCount") => {
            let id = &entity.id.as_ref().ok_or(NotPorted("id"))?.column;
            Some(Source::Column(sel.add(
                format!("(select count(*) from dashboard_items j where j.dashboardid = e.{id})"),
                ColumnType::Long,
            )))
        }
        // one property on two columns (`@Columns`), which the mapping export does not show
        ("Report", "reportParams") => Some(Source::ReportParams([
            sel.add("e.paramreportingmonth".into(), ColumnType::Bool),
            sel.add("e.paramorganisationunit".into(), ColumnType::Bool),
        ])),
        // transient: set only while a view is created
        ("SqlView", "updateJobId") => None,
        // transient: set only while the approval service resolves levels
        ("DataApprovalLevel", "orgUnitLevelName") => None,
        // User is not translatable: the display name is the name
        ("User", "displayName") => Some(Source::Column(sel.add(
            format!(
                "e.{}",
                mapped_column(entity, "name").ok_or(NotPorted("name"))?
            ),
            ColumnType::Text,
        ))),
        ("User", "emailVerified") => {
            let col = |f: &str| mapped_column(entity, f).ok_or(NotPorted("email"));
            Some(Source::Bool(sel.add(
                format!(
                    "(e.{0} is not null and e.{0} is not distinct from e.{1})",
                    col("email")?,
                    col("verifiedEmail")?
                ),
                ColumnType::Bool,
            )))
        }
        // CategoryOption: no aggregation type unless query modifiers (never set here)
        ("CategoryOption", "aggregationType" | "totalAggregationType") => None,
        ("CategoryOption", "hasAggregationType") => {
            Some(Source::Fixed(Node::Scalar(Value::Bool(false))))
        }
        // BaseDimensionalItemObject fields these types do not map: initial values
        (
            "DataElementGroup"
            | "OrganisationUnitGroup"
            | "OrganisationUnit"
            | "CategoryOptionCombo"
            | "CategoryOptionGroup"
            | "OptionGroup",
            "legendSets",
        ) => Some(Source::Fixed(Node::Array(vec![]))),
        (
            "Indicator"
            | "OrganisationUnitGroup"
            | "OrganisationUnit"
            | "CategoryOptionCombo"
            | "CategoryOptionGroup"
            | "OptionGroup",
            "aggregationType",
        ) => None,
        // Indicator: transient values, only set while exploding expressions
        ("Indicator", "explodedNumerator" | "explodedDenominator") => None,
        ("Indicator", "displayNumeratorDescription" | "displayDenominatorDescription") => {
            let (key, base) = if name == "displayNumeratorDescription" {
                ("NUMERATOR_DESCRIPTION", "numeratorDescription")
            } else {
                ("DENOMINATOR_DESCRIPTION", "denominatorDescription")
            };
            let tr = mapped_column(entity, "translations").ok_or(NotPorted("translations"))?;
            sel.add(format!("e.{tr}::text"), ColumnType::Text);
            let col = mapped_column(entity, base).ok_or(NotPorted("description"))?;
            Some(Source::Translated {
                key,
                base: Base::Column(sel.add(format!("e.{col}"), ColumnType::Text)),
            })
        }
        // getFeatureType(): from the geometry, null without one
        ("OrganisationUnitGroup" | "OrganisationUnit", "featureType") => {
            let col = mapped_column(entity, "geometry").ok_or(NotPorted("geometry"))?;
            Some(Source::NullOnly(sel.add(
                format!("case when e.{col} is null then null else 'x' end"),
                ColumnType::Text,
            )))
        }
        // the first of an always-empty legend set list
        (
            "DataElementGroup"
            | "OrganisationUnitGroup"
            | "OrganisationUnit"
            | "CategoryOptionCombo"
            | "CategoryOptionGroup"
            | "OptionGroup",
            "legendSet",
        ) => None,
        // OptionGroupSet#getDisplayShortName(): not supported, null even with a translation
        ("OptionGroupSet", "displayShortName") => None,
        // CategoryOptionCombo#getShortName(): the name
        ("CategoryOptionCombo", "displayShortName") => {
            let tr = mapped_column(entity, "translations").ok_or(NotPorted("translations"))?;
            sel.add(format!("e.{tr}::text"), ColumnType::Text);
            let col = mapped_column(entity, "name").ok_or(NotPorted("name"))?;
            Some(Source::Translated {
                key: "SHORT_NAME",
                base: Base::Column(sel.add(format!("e.{col}"), ColumnType::Text)),
            })
        }
        // isCompulsory(): false when null
        ("DataElementGroupSet" | "IndicatorGroupSet", "compulsory") => {
            let col = mapped_column(entity, "compulsory").ok_or(NotPorted("compulsory"))?;
            Some(Source::Bool(
                sel.add(format!("coalesce(e.{col}, false)"), ColumnType::Bool),
            ))
        }
        // IndicatorGroup#getGroupSet(): the first of a set, so any of them if there are several
        ("IndicatorGroup", "indicatorGroupSet") => {
            let sets = schema
                .property("groupSets")
                .ok_or(NotPorted("group sets"))?;
            let (expr, _) = collection_sql(entity, sets)?;
            Some(Source::RefId(sel.add(
                format!(
                    "(select case json_array_length(c.j) when 1 then c.j->>0 else '?' end \
                     from (select {expr}::json as j) c where c.j is not null)"
                ),
                ColumnType::Text,
            )))
        }
        // Attribute: `objectTypes` as a string set, and one boolean per constant of `ObjectType`
        ("Attribute", "objectTypes") => {
            let column = object_types_column(entity).ok_or(NotPorted("object types"))?;
            Some(Source::ObjectTypes(
                sel.add(format!("e.{column}::text"), ColumnType::Text),
            ))
        }
        ("Attribute", _) if object_type(name).is_some() => {
            let constant = object_type(name).ok_or(NotPorted("object type"))?;
            let sql = flag_sql(entity, "e", constant).ok_or(NotPorted("object types"))?;
            Some(Source::Bool(sel.add(sql, ColumnType::Bool)))
        }
        // OrganisationUnit: transient values set by some API calls only
        ("OrganisationUnit", "type" | "memberCount") => None,
        // OrganisationUnit#isLeaf(): no children
        ("OrganisationUnit", "leaf") => {
            let parent = entity
                .properties
                .get("parent")
                .and_then(|m| m.column.clone())
                .ok_or(NotPorted("parent"))?;
            let table = entity.table.as_deref().ok_or(NotPorted("table"))?;
            let id = &entity.id.as_ref().ok_or(NotPorted("id"))?.column;
            Some(Source::Bool(sel.add(
                format!("not exists (select 1 from {table} c where c.{parent} = e.{id})"),
                ColumnType::Bool,
            )))
        }
        // OrganisationUnit#getAncestors(): parents from the root down
        ("OrganisationUnit", "ancestors") => {
            let parent = entity
                .properties
                .get("parent")
                .and_then(|m| m.column.clone())
                .ok_or(NotPorted("parent"))?;
            let table = entity.table.as_deref().ok_or(NotPorted("table"))?;
            let id = &entity.id.as_ref().ok_or(NotPorted("id"))?.column;
            let uid = mapped_column(entity, "uid").ok_or(NotPorted("uid"))?;
            Some(Source::Collection {
                index: sel.add(
                    format!(
                        "(with recursive a(id, uid, depth) as (select p.{id}, p.{uid}, 1 from {table} p \
                         where p.{id} = e.{parent} union all select p.{id}, p.{uid}, a.depth + 1 \
                         from {table} p join {table} c on p.{id} = c.{parent} join a on c.{id} = a.id \
                         where a.depth < 100) select json_agg(uid order by depth desc) from a)::text"
                    ),
                    ColumnType::Text,
                ),
                kind: CollectionKind::Refs,
            })
        }
        // OptionGroupSet#getOptionSet() is a mapped field of its own
        ("OptionGroupSet", "optionSet") => return Ok(None),
        // unmapped in these types, never set
        (
            "DataElementGroupSet" | "OptionGroupSet" | "OrganisationUnitGroupSet",
            "dataDimensionType",
        ) => None,
        (_, "dimensionType") if group_set(simple).is_some() => {
            let (_, dimension_type) = group_set(simple).ok_or(NotPorted("group set"))?;
            Some(Source::Fixed(Node::Scalar(Value::String(
                dimension_type.into(),
            ))))
        }
        // BaseDimensionalObject values that only analytics requests set
        (
            "Category"
            | "CategoryOptionGroupSet"
            | "DataElementGroupSet"
            | "OptionGroupSet"
            | "OrganisationUnitGroupSet",
            "filter"
            | "valueType"
            | "optionSet"
            | "aggregationType"
            | "legendSet"
            | "programStage"
            | "program"
            | "dimensionItemKeywords"
            | "repetition"
            | "dimensionName"
            | "dimensionDisplayName",
        ) => None,
        (
            "Category"
            | "CategoryOptionGroupSet"
            | "DataElementGroupSet"
            | "OptionGroupSet"
            | "OrganisationUnitGroupSet",
            "dimension",
        ) => Some(Source::Uid(sel.add(
            format!(
                "e.{}",
                mapped_column(entity, "uid").ok_or(NotPorted("uid"))?
            ),
            ColumnType::Text,
        ))),
        (
            "Category"
            | "CategoryOptionGroupSet"
            | "DataElementGroupSet"
            | "OptionGroupSet"
            | "OrganisationUnitGroupSet",
            "allItems",
        ) => Some(Source::Fixed(Node::Scalar(Value::Bool(false)))),
        // getItems(): the category options or the groups, in list order
        // (written as `{"id": ...}`: Java's default expansion; other sub-fields go to Java)
        (
            "Category"
            | "CategoryOptionGroupSet"
            | "DataElementGroupSet"
            | "OptionGroupSet"
            | "OrganisationUnitGroupSet",
            "items",
        ) => {
            if includes
                .iter()
                .any(|i| i.starts_with("items.") && i != "items.id")
            {
                return Err(NotPorted("item fields"));
            }
            let members = group_set(simple).map_or("categoryOptions", |(members, _)| members);
            let options = schema.property(members).ok_or(NotPorted("items"))?;
            let (expr, _) = collection_sql(entity, options)?;
            Some(Source::Collection {
                index: sel.add(expr, ColumnType::Text),
                kind: CollectionKind::IdMaps,
            })
        }
        // DataElementGroup#getAggregationType(): the first member's (set order); reproduced when
        // the members agree, or there are none
        ("DataElementGroup", "aggregationType") => {
            let m = entity
                .properties
                .get("members")
                .ok_or(NotPorted("members"))?;
            let (t, k, el) = (
                m.table.as_deref().ok_or(NotPorted("members"))?,
                m.key_column.as_deref().ok_or(NotPorted("members"))?,
                m.element_column.as_deref().ok_or(NotPorted("members"))?,
            );
            let id = &entity.id.as_ref().ok_or(NotPorted("id"))?.column;
            Some(Source::Unanimous(sel.add(
                format!(
                    "(select case when count(*) = 0 then null when count(distinct d.aggregationtype) = 1 \
                     then min(d.aggregationtype) else '?' end from dataelement d join {t} g on \
                     d.dataelementid = g.{el} where g.{k} = e.{id})"
                ),
                ColumnType::Text,
            )))
        }
        // UserRole#getUsers(): the members
        ("UserRole", "users") => {
            // the mapped field behind getUsers() is `members`
            let mut p = schema.property("users").ok_or(NotPorted("users"))?.clone();
            p.field_name = Some("members".into());
            p.property_transformer = true;
            let (expr, kind) = collection_sql(entity, &p)?;
            Some(Source::Collection {
                index: sel.add(expr, ColumnType::Text),
                kind,
            })
        }
        _ => return Ok(None),
    }))
}

/// The group sets that are dimensions: the property holding the groups, and `getDimensionType()`.
fn group_set(simple_name: &str) -> Option<(&'static str, &'static str)> {
    Some(match simple_name {
        "CategoryOptionGroupSet" => ("categoryOptionGroups", "CATEGORY_OPTION_GROUP_SET"),
        "DataElementGroupSet" => ("dataElementGroups", "DATA_ELEMENT_GROUP_SET"),
        "OptionGroupSet" => ("optionGroups", "OPTION_GROUP_SET"),
        "OrganisationUnitGroupSet" => ("organisationUnitGroups", "ORGANISATION_UNIT_GROUP_SET"),
        _ => return None,
    })
}

/// Types whose `isDefault()` is `"default".equals(name)`.
const DEFAULT_NAMED: &[&str] = &[
    "org.hisp.dhis.category.Category",
    "org.hisp.dhis.category.CategoryCombo",
    "org.hisp.dhis.category.CategoryOption",
    "org.hisp.dhis.category.CategoryOptionCombo",
];

/// `getDimensionItemType()` of the types that return a constant.
fn dimension_item_type(klass: &str) -> Option<&'static str> {
    Some(match klass {
        "org.hisp.dhis.dataelement.DataElement" => "DATA_ELEMENT",
        "org.hisp.dhis.dataelement.DataElementGroup" => "DATA_ELEMENT_GROUP",
        "org.hisp.dhis.category.CategoryOption" => "CATEGORY_OPTION",
        "org.hisp.dhis.category.CategoryOptionGroup" => "CATEGORY_OPTION_GROUP",
        "org.hisp.dhis.category.CategoryOptionCombo" => "DATA_ELEMENT_OPERAND",
        "org.hisp.dhis.option.OptionGroup" => "OPTION_GROUP",
        "org.hisp.dhis.indicator.Indicator" => "INDICATOR",
        "org.hisp.dhis.organisationunit.OrganisationUnit" => "ORGANISATION_UNIT",
        "org.hisp.dhis.organisationunit.OrganisationUnitGroup" => "ORGANISATION_UNIT_GROUP",
        "org.hisp.dhis.dataset.DataSet" => "REPORTING_RATE",
        "org.hisp.dhis.program.ProgramIndicator" => "PROGRAM_INDICATOR",
        "org.hisp.dhis.expressiondimensionitem.ExpressionDimensionItem" => {
            "EXPRESSION_DIMENSION_ITEM"
        }
        "org.hisp.dhis.trackedentity.TrackedEntityAttribute" => "PROGRAM_ATTRIBUTE",
        _ => return None,
    })
}

/// `new Sharing()` as written: no owner/public (null), empty maps.
fn empty_sharing() -> Node {
    Node::Bean {
        klass: "org.hisp.dhis.user.sharing.Sharing",
        props: vec![
            ("users".into(), Node::Map(vec![])),
            ("userGroups".into(), Node::Map(vec![])),
        ],
    }
}

/// A persistent collection as `(select json_agg(...) ...)::text` and how to render it. Lists
/// follow their index column or `@OrderBy`; sets have no defined order in Java (diffcheck
/// compares them as sets).
fn collection_sql(entity: &Entity, p: &Property) -> Result<(String, CollectionKind), NotPorted> {
    let field = p.field_name.as_deref().ok_or(NotPorted("no field"))?;
    let m = entity
        .properties
        .get(field)
        .ok_or(NotPorted("collection not mapped"))?;
    let owner_id = &entity.id.as_ref().ok_or(NotPorted("id"))?.column;
    if m.kind == "element-collection" || (m.element_class.is_none() && m.element_column.is_some()) {
        let table = m.table.as_deref().ok_or(NotPorted("element table"))?;
        let key = m.key_column.as_deref().ok_or(NotPorted("key"))?;
        let elem = m.element_column.as_deref().ok_or(NotPorted("element"))?;
        let order = m
            .index_column
            .as_deref()
            .map_or(String::new(), |i| format!(" order by j.{i}"));
        let string_set = m.kind == "set";
        return Ok((
            format!(
                "(select json_agg(j.{elem}{order}) from {table} j where j.{key} = e.{owner_id})::text"
            ),
            CollectionKind::Values { string_set },
        ));
    }
    if !matches!(m.kind.as_str(), "set" | "list" | "bag") {
        return Err(NotPorted("collection kind"));
    }
    let item_klass = m
        .element_class
        .as_deref()
        .ok_or(NotPorted("element class"))?;
    let item = hibernate::entity(item_klass)
        .filter(|e| e.is_plain_class())
        .ok_or(NotPorted("item mapping"))?;
    let item_schema = registered::by_klass(item_klass).ok_or(NotPorted("item schema"))?;
    let embedded = embedded_entity(item_klass).map(|(_, id)| id);
    if !item_schema.identifiable_object && embedded.is_none() {
        return Err(NotPorted("non-identifiable items"));
    }
    let itable = item.table.as_deref().ok_or(NotPorted("item table"))?;
    let iid = &item.id.as_ref().ok_or(NotPorted("item id"))?.column;
    let users = item_klass == "org.hisp.dhis.user.User" && p.property_transformer;
    let value = if users {
        let c = |f: &str| mapped_column(item, f).ok_or(NotPorted("user column"));
        format!(
            "json_build_array(i.{}, i.{}, i.{}, i.{}, i.{}, i.{})",
            c("uid")?,
            c("code")?,
            c("name")?,
            c("firstName")?,
            c("surname")?,
            c("username")?
        )
    } else if let Some(id) = embedded {
        format!("i.{id}::text")
    } else {
        format!(
            "i.{}",
            mapped_column(item, "uid").ok_or(NotPorted("item uid"))?
        )
    };
    let kind = if users {
        CollectionKind::Users
    } else {
        CollectionKind::Refs
    };
    // the join rows: the collection's own table, the owning side of a JPA mappedBy, or the
    // item table (one-to-many)
    let (table, key, elem): (String, String, Option<String>) =
        match (&m.table, &m.key_column, &m.element_column, &m.mapped_by) {
            (Some(t), Some(k), Some(el), _) => (t.clone(), k.clone(), Some(el.clone())),
            (None, _, _, Some(mb)) => {
                let o = item.properties.get(mb).ok_or(NotPorted("mappedBy"))?;
                match (o.kind.as_str(), &o.table, &o.key_column, &o.element_column) {
                    ("set" | "list" | "bag", Some(t), Some(k), Some(el)) => {
                        (t.clone(), el.clone(), Some(k.clone()))
                    }
                    ("many-to-one", _, _, _) if o.column_table.is_none() => (
                        itable.to_string(),
                        o.column.clone().ok_or(NotPorted("fk"))?,
                        None,
                    ),
                    // the join column kept in a secondary table of the item, keyed by the item
                    // (e.g. CategoryOptionCombo#categoryCombo in categorycombos_optioncombos)
                    ("many-to-one", _, _, _) => {
                        let t = o.column_table.clone().ok_or(NotPorted("fk table"))?;
                        let pk = match item.secondary_tables.get(&t) {
                            Some(Some(k)) => k.clone(),
                            Some(None) => iid.to_string(),
                            None => return Err(NotPorted("secondary table")),
                        };
                        (t, o.column.clone().ok_or(NotPorted("fk"))?, Some(pk))
                    }
                    _ => return Err(NotPorted("mappedBy shape")),
                }
            }
            (None, Some(k), None, None) => (itable.to_string(), k.clone(), None),
            _ => return Err(NotPorted("collection shape")),
        };
    let order = match (&m.index_column, &m.order_by) {
        (Some(i), _) if elem.is_some() => format!(" order by j.{i}"),
        (Some(i), _) => format!(" order by i.{i}"),
        (None, Some(ob)) => {
            let (prop, dir) = ob.split_once(' ').unwrap_or((ob.as_str(), "ASC"));
            let col = mapped_column(item, prop).ok_or(NotPorted("order by"))?;
            let dir = if dir.eq_ignore_ascii_case("desc") {
                "desc"
            } else {
                "asc"
            };
            format!(" order by i.{col} {dir}")
        }
        (None, None) => String::new(),
    };
    let sql = match elem {
        Some(el) => format!(
            "(select json_agg({value}{order}) from {itable} i join {table} j on i.{iid} = j.{el} where j.{key} = e.{owner_id})::text"
        ),
        None => format!(
            "(select json_agg({value}{order}) from {itable} i where i.{key} = e.{owner_id})::text"
        ),
    };
    Ok((sql, kind))
}

/// The row count of a collection whose items are not rendered here (join table, one-to-many
/// through `mappedBy` or a plain key column on the item table).
fn collection_count_sql(entity: &Entity, p: &Property) -> Option<String> {
    let m = entity.properties.get(p.field_name.as_deref()?)?;
    let owner_id = &entity.id.as_ref()?.column;
    if let (Some(t), Some(k)) = (&m.table, &m.key_column) {
        return Some(format!(
            "(select count(*) from {t} j where j.{k} = e.{owner_id})"
        ));
    }
    let item = hibernate::entity(m.element_class.as_deref()?)?;
    let itable = item.table.as_deref()?;
    let fk = match (&m.key_column, &m.mapped_by) {
        (Some(k), None) => k.clone(),
        (None, Some(mb)) => {
            let o = item.properties.get(mb)?;
            if o.kind != "many-to-one" {
                return None;
            }
            // a join column kept in a secondary table: count there
            if let Some(t) = &o.column_table {
                let c = o.column.as_deref()?;
                return Some(format!(
                    "(select count(*) from {t} c where c.{c} = e.{owner_id})"
                ));
            }
            o.column.clone()?
        }
        _ => return None,
    };
    Some(format!(
        "(select count(*) from {itable} c where c.{fk} = e.{owner_id})"
    ))
}

fn super_select(expr: &str, ty: ColumnType) -> String {
    match ty {
        ColumnType::Timestamp => format!("to_char({expr}, 'YYYY-MM-DD HH24:MI:SS.US')"),
        _ => expr.to_string(),
    }
}

fn text(cells: &[Cell], i: usize) -> Option<&str> {
    match &cells[i] {
        Cell::Text(s) => Some(s),
        _ => None,
    }
}

fn s(v: Option<&str>) -> Node {
    v.map_or(Node::Scalar(Value::Null), |v| {
        Node::Scalar(Value::String(v.into()))
    })
}

struct RenderCtx<'a> {
    schema: &'static RegisteredSchema,
    locale: Locale,
    /// `None`: Java's `LinkService` does not reach the object.
    href: Option<String>,
    acl_user: dhis_acl::User<'a>,
    /// Display names of users and groups named in sharing.
    display_names: &'a std::collections::HashMap<String, Option<String>>,
    /// The referenced objects written with more than the id, by property and uid.
    children: &'a nested::Children,
}

impl RenderCtx<'_> {
    /// The object `uid` that `property` refers to.
    fn reference(&self, property: &str, uid: &str) -> Result<Node, NotPorted> {
        match self.children.get(property) {
            Some(nodes) => nodes
                .get(uid)
                .cloned()
                .ok_or(NotPorted("referenced object not found")),
            None => Ok(Node::Bean {
                klass: "",
                props: vec![("id".into(), Node::Scalar(Value::String(uid.into())))],
            }),
        }
    }
}

fn sharing_node(text: &str, ctx: &RenderCtx<'_>, with_names: bool) -> Option<Node> {
    let v = jsonb::Ordered::parse(text)?;
    let jsonb::Ordered::Object(_) = &v else {
        return None;
    };
    let string = |k: &str| match v.get(k) {
        None | Some(jsonb::Ordered::Null) => Some(None),
        Some(jsonb::Ordered::String(s)) => Some(Some(s.clone())),
        _ => None,
    };
    let mut props: Vec<(String, Node)> = Vec::new();
    if let Some(owner) = string("owner")? {
        props.push(("owner".into(), Node::Scalar(Value::String(owner))));
    }
    for name in ["users", "userGroups"] {
        let mut entries = Vec::new();
        if let Some(jsonb::Ordered::Object(m)) = v.get(name) {
            for (k, a) in m {
                let field = |f: &str| match a.get(f) {
                    None | Some(jsonb::Ordered::Null) => Some(None),
                    Some(jsonb::Ordered::String(s)) => Some(Some(s.clone())),
                    _ => None,
                };
                let id = field("id")?;
                let mut ap: Vec<(String, Node)> = Vec::new();
                if with_names
                    && let Some(n) = id
                        .as_ref()
                        .and_then(|i| ctx.display_names.get(i))
                        .cloned()
                        .flatten()
                {
                    ap.push(("displayName".into(), Node::Scalar(Value::String(n))));
                }
                if let Some(acc) = field("access")? {
                    ap.push(("access".into(), Node::Scalar(Value::String(acc))));
                }
                if let Some(id) = id {
                    ap.push(("id".into(), Node::Scalar(Value::String(id))));
                }
                let klass = if name == "users" {
                    "org.hisp.dhis.user.sharing.UserAccess"
                } else {
                    "org.hisp.dhis.user.sharing.UserGroupAccess"
                };
                entries.push((k.clone(), Node::Bean { klass, props: ap }));
            }
        } else if !matches!(v.get(name), None | Some(jsonb::Ordered::Null)) {
            return None;
        }
        props.push((name.to_string(), Node::Map(entries)));
    }
    if let Some(public) = string("public")? {
        props.push(("public".into(), Node::Scalar(Value::String(public))));
    }
    Some(Node::Bean {
        klass: "org.hisp.dhis.user.sharing.Sharing",
        props,
    })
}

pub(crate) fn acl_sharing(text: Option<&str>) -> Option<dhis_acl::Sharing> {
    let Some(text) = text else {
        return Some(dhis_acl::Sharing::default());
    };
    let v = jsonb::Ordered::parse(text)?;
    let str_of = |o: Option<&jsonb::Ordered>| o.and_then(|x| x.as_str()).map(str::to_string);
    let entries = |name: &str| -> Vec<(String, Option<String>)> {
        match v.get(name) {
            Some(jsonb::Ordered::Object(m)) => m
                .iter()
                .filter_map(|(_, a)| Some((str_of(a.get("id"))?, str_of(a.get("access")))))
                .collect(),
            _ => Vec::new(),
        }
    };
    Some(dhis_acl::Sharing {
        owner: str_of(v.get("owner")),
        public: str_of(v.get("public")),
        users: entries("users"),
        user_groups: entries("userGroups"),
    })
}

/// `AttributeValuesSerializer`: the array form, written raw.
fn attribute_values_node(values: Vec<(String, String)>) -> Node {
    let string = |v: String| Node::Scalar(Value::String(v));
    let items = values
        .into_iter()
        .map(|(k, v)| {
            Node::Map(vec![
                ("value".into(), string(v)),
                (
                    "attribute".into(),
                    Node::Map(vec![("id".into(), string(k))]),
                ),
            ])
        })
        .collect();
    Node::Raw(Node::Array(items).to_json_string())
}

/// `UserPropertyTransformer.JacksonSerialize`: always the five fields, nulls written.
fn user_node(cells: &[Cell], c: UserCols, locale: &Locale) -> Option<Node> {
    let Some(uid) = text(cells, c.uid) else {
        return Some(Node::Scalar(Value::Null));
    };
    // User#getName(): the name, or firstName + " " + surname for transient users
    let name = match text(cells, c.name) {
        Some(n) => n.to_string(),
        None => format!(
            "{} {}",
            text(cells, c.first).unwrap_or("null"),
            text(cells, c.surname).unwrap_or("null")
        ),
    };
    let display = jsonb::translate(
        c.translations.and_then(|i| text(cells, i)),
        locale,
        "NAME",
        Some(&name),
    )?;
    Some(Node::Map(vec![
        ("id".into(), s(Some(uid))),
        ("code".into(), s(text(cells, c.code))),
        ("name".into(), s(Some(&name))),
        ("displayName".into(), s(display.as_deref())),
        ("username".into(), s(text(cells, c.username))),
    ]))
}

fn render(
    sources: &[(&'static str, Source)],
    cells: &[Cell],
    ctx: &RenderCtx<'_>,
    sharing_col: Option<usize>,
    translations_col: Option<usize>,
) -> Result<Node, NotPorted> {
    let mut props: Vec<(String, Node)> = Vec::new();
    let bad = NotPorted("stored value not reproduced");
    for (name, src) in sources {
        let node = match src {
            Source::Column(i) => match &cells[*i] {
                Cell::Null => continue,
                Cell::Text(t) => Node::Scalar(Value::String(t.clone())),
                Cell::Double(d) => Node::Scalar(
                    serde_json::Number::from_f64(*d)
                        .map(Value::Number)
                        .ok_or(NotPorted("non-finite double"))?,
                ),
                Cell::Int(v) => Node::Scalar(Value::from(*v)),
                Cell::Bool(b) => Node::Scalar(Value::Bool(*b)),
                _ => return Err(bad),
            },
            Source::Sharing(i) => match text(cells, *i) {
                None => continue,
                Some(t) => sharing_node(t, ctx, true).ok_or(bad)?,
            },
            Source::Translations(i) => {
                let set = match text(cells, *i) {
                    None => continue,
                    Some(t) => jsonb::translations(t).ok_or(bad)?,
                };
                Node::Array(
                    set.into_iter()
                        .map(|t| {
                            let mut tp: Vec<(String, Node)> = Vec::new();
                            if let Some(l) = t.locale {
                                tp.push((
                                    "locale".into(),
                                    Node::Scalar(Value::String(l.to_string())),
                                ));
                            }
                            if let Some(p) = t.property {
                                tp.push(("property".into(), Node::Scalar(Value::String(p))));
                            }
                            if let Some(v) = t.value {
                                tp.push(("value".into(), Node::Scalar(Value::String(v))));
                            }
                            Node::Bean {
                                klass: "org.hisp.dhis.translation.Translation",
                                props: tp,
                            }
                        })
                        .collect(),
                )
            }
            Source::AttributeValues(i) => {
                let values = match text(cells, *i) {
                    None => continue,
                    Some(t) => jsonb::attribute_values(t).ok_or(bad)?,
                };
                attribute_values_node(values)
            }
            Source::User(c) => match user_node(cells, *c, &ctx.locale).ok_or(bad)? {
                Node::Scalar(Value::Null) => continue,
                n => n,
            },
            Source::RefId(i) => match text(cells, *i) {
                None => continue,
                Some("?") => return Err(NotPorted("one of several references")),
                Some(uid) => ctx.reference(name, uid)?,
            },
            Source::Translated { key, base } => {
                let tr = translations_col.and_then(|i| text(cells, i));
                let default = match base {
                    Base::Column(i) => text(cells, *i).map(str::to_string),
                    Base::Null => None,
                    Base::FormNameFallback { form_name, name } => {
                        let form = (*form_name != usize::MAX)
                            .then(|| text(cells, *form_name))
                            .flatten();
                        match form.filter(|f| !f.is_empty()) {
                            Some(f) => Some(f.to_string()),
                            None => jsonb::translate(tr, &ctx.locale, "NAME", text(cells, *name))
                                .ok_or(bad)?,
                        }
                    }
                };
                match jsonb::translate(tr, &ctx.locale, key, default.as_deref()).ok_or(bad)? {
                    None => continue,
                    Some(v) => Node::Scalar(Value::String(v)),
                }
            }
            Source::Access => {
                let sharing = acl_sharing(sharing_col.and_then(|i| text(cells, i))).ok_or(bad)?;
                let a = dhis_acl::get_access(&ctx.acl_user, ctx.schema, &sharing)
                    .ok_or(NotPorted("access of this type"))?;
                let mut ap: Vec<(String, Node)> = vec![
                    ("manage".into(), Node::Scalar(Value::Bool(a.manage))),
                    ("write".into(), Node::Scalar(Value::Bool(a.write))),
                    ("read".into(), Node::Scalar(Value::Bool(a.read))),
                    ("update".into(), Node::Scalar(Value::Bool(a.update))),
                    ("delete".into(), Node::Scalar(Value::Bool(a.delete))),
                ];
                if let Some((read, write)) = a.data {
                    ap.push((
                        "data".into(),
                        Node::Bean {
                            klass: "org.hisp.dhis.security.acl.AccessData",
                            props: vec![
                                ("write".into(), Node::Scalar(Value::Bool(write))),
                                ("read".into(), Node::Scalar(Value::Bool(read))),
                            ],
                        },
                    ));
                }
                Node::Bean {
                    klass: "org.hisp.dhis.security.acl.Access",
                    props: ap,
                }
            }
            Source::Href => match &ctx.href {
                None => continue,
                Some(href) => Node::Scalar(Value::String(href.clone())),
            },
            Source::Fixed(n) => n.clone(),
            Source::EmptyOnly(i, why) => match &cells[*i] {
                Cell::Int(0) => Node::Array(vec![]),
                _ => return Err(NotPorted(why)),
            },
            Source::Unanimous(i) => match text(cells, *i) {
                None => continue,
                Some("?") => return Err(NotPorted("members disagree")),
                Some(v) => Node::Scalar(Value::String(v.into())),
            },
            Source::NullOnly(i) => match &cells[*i] {
                Cell::Null => continue,
                _ => return Err(NotPorted("JSON value not reproduced")),
            },
            Source::Style(i) => {
                let Some(t) = text(cells, *i) else { continue };
                let json = jsonb::style_json(t).ok_or(bad)?;
                let v: Value = serde_json::from_str(&json).map_err(|_| bad)?;
                Node::Bean {
                    klass: "org.hisp.dhis.common.ObjectStyle",
                    props: ["color", "icon"]
                        .into_iter()
                        .filter(|k| !v[*k].is_null())
                        .map(|k| (k.into(), Node::Scalar(v[k].clone())))
                        .collect(),
                }
            }
            Source::Criteria(i, criteria) => {
                let Some(t) = text(cells, *i) else { continue };
                criteria_node(criteria.read(t).ok_or(bad)?)
            }
            Source::OfEntityQuery(i, getter) => {
                let query = match text(cells, *i) {
                    Some(t) => Some(Criteria::Entity.read(t).ok_or(bad)?),
                    None => None,
                };
                let value = match (getter, &query) {
                    (EntityQueryGetter::Followup, None) => Some(Item::Bool(false)),
                    (_, None) => None,
                    (EntityQueryGetter::Followup, Some(q)) => q.get("followUp").cloned(),
                    (EntityQueryGetter::Status, Some(q)) => q.get("enrollmentStatus").cloned(),
                    (EntityQueryGetter::CreatedPeriod, Some(q)) => q
                        .get("enrollmentCreatedDate")
                        .filter(|d| d.get("type") == Some(&Item::Text("RELATIVE".into())))
                        .map(|d| {
                            let buffer = |n| d.get(n).cloned().unwrap_or(Item::Int(0));
                            Item::Object(
                                FILTER_PERIOD,
                                vec![
                                    ("periodFrom", buffer("startBuffer")),
                                    ("periodTo", buffer("endBuffer")),
                                ],
                            )
                        }),
                };
                let Some(value) = value else { continue };
                criteria_node(value)
            }
            Source::RelativePeriods(i) => {
                let stored: Vec<Value> = match text(cells, *i) {
                    None => vec![],
                    Some(t) => serde_json::from_str(t).map_err(|_| bad)?,
                };
                Node::Bean {
                    klass: "org.hisp.dhis.period.RelativePeriods",
                    props: RELATIVE_PERIODS
                        .iter()
                        .map(|(name, constant)| {
                            let set = stored.iter().any(|p| p == constant);
                            ((*name).into(), Node::Scalar(Value::Bool(set)))
                        })
                        .collect(),
                }
            }
            Source::ReportParams(columns) => {
                let flag = |i: usize| match &cells[i] {
                    Cell::Bool(b) => Some(*b),
                    _ => None,
                };
                let [period, org_unit] = columns.map(flag);
                if period.is_none() && org_unit.is_none() {
                    continue;
                }
                let value = |b: bool| Node::Scalar(Value::Bool(b));
                Node::Bean {
                    klass: "org.hisp.dhis.visualization.ReportingParams",
                    props: vec![
                        // neither is stored
                        ("grandParentOrganisationUnit".into(), value(false)),
                        ("parentOrganisationUnit".into(), value(false)),
                        ("organisationUnit".into(), value(org_unit == Some(true))),
                        ("reportingPeriod".into(), value(period == Some(true))),
                    ],
                }
            }
            Source::Operators(i) => {
                let Some(t) = text(cells, *i) else { continue };
                let set = jsonb::query_operators(t).ok_or(bad)?;
                Node::Array(set.into_iter().map(|x| s(Some(x))).collect())
            }
            Source::CategoryMappings(i) => {
                let Some(t) = text(cells, *i) else { continue };
                let bean = |klass, props: Vec<(&str, &Option<String>)>| {
                    let props = props
                        .into_iter()
                        .filter(|(_, v)| v.is_some())
                        .map(|(k, v)| (k.into(), s(v.as_deref())))
                        .collect::<Vec<_>>();
                    (klass, props)
                };
                let mut items = Vec::new();
                for m in jsonb::category_mappings(t).ok_or(bad)? {
                    let (klass, mut props) = bean(
                        "org.hisp.dhis.program.ProgramCategoryMapping",
                        vec![
                            ("id", &m.id),
                            ("categoryId", &m.category_id),
                            ("mappingName", &m.mapping_name),
                        ],
                    );
                    let options = m.option_mappings.iter().map(|o| {
                        let (klass, props) = bean(
                            "org.hisp.dhis.program.ProgramCategoryOptionMapping",
                            vec![("optionId", &o.option_id), ("filter", &o.filter)],
                        );
                        Node::Bean { klass, props }
                    });
                    props.push(("optionMappings".into(), Node::Array(options.collect())));
                    items.push(Node::Bean { klass, props });
                }
                Node::Array(items)
            }
            Source::RenderType(i, kind) => {
                let Some(t) = text(cells, *i) else { continue };
                let devices = jsonb::render_type(t, *kind).ok_or(bad)?;
                let klass = match kind {
                    RenderKind::Section => "org.hisp.dhis.render.type.SectionRenderingObject",
                    RenderKind::Value => "org.hisp.dhis.render.type.ValueTypeRenderingObject",
                };
                let entries = devices
                    .into_iter()
                    .map(|(device, ty)| {
                        (
                            device,
                            Node::Bean {
                                klass,
                                props: vec![("type".into(), s(Some(&ty)))],
                            },
                        )
                    })
                    .collect();
                Node::Map(entries)
            }
            Source::TrackerDataView(i) => {
                let Some(t) = text(cells, *i) else { continue };
                let v: Value = serde_json::from_str(t).map_err(|_| bad)?;
                if !v.is_object() {
                    return Err(bad);
                }
                let mut view = Vec::new();
                for name in ["attributes", "dataElements"] {
                    // LinkedHashSets, empty when missing
                    let mut set: Vec<String> = match v.get(name) {
                        None => Vec::new(),
                        Some(a) => serde_json::from_value(a.clone()).map_err(|_| bad)?,
                    };
                    let mut seen = HashSet::new();
                    set.retain(|x| seen.insert(x.clone()));
                    if set.iter().any(String::is_empty) {
                        return Err(bad);
                    }
                    let items = set.iter().map(|x| s(Some(x))).collect();
                    view.push((name.into(), Node::Array(items)));
                }
                Node::Bean {
                    klass: "org.hisp.dhis.trackerdataview.TrackerDataView",
                    props: view,
                }
            }
            Source::StringSet(i) => {
                let Some(t) = text(cells, *i) else { continue };
                let set: Vec<String> = serde_json::from_str(t).map_err(|_| bad)?;
                let order = dhis_core_model::java::hash::hash_set_order(
                    set.iter().map(String::as_str),
                    dhis_core_model::java::hash::Construction::Default,
                )
                .ok_or(bad)?;
                Node::Array(order.into_iter().map(|x| s(Some(x))).collect())
            }
            Source::StringList(i) => {
                let Some(t) = text(cells, *i) else { continue };
                let list = string_list(t).ok_or(bad)?;
                Node::Array(list.iter().map(|x| s(Some(x))).collect())
            }
            Source::Favorite(i) => {
                let users = match text(cells, *i) {
                    Some(t) => string_list(t).ok_or(bad)?,
                    None => vec![],
                };
                Node::Scalar(Value::Bool(users.iter().any(|u| u == ctx.acl_user.uid)))
            }
            Source::Environments(i) => {
                let Some(t) = text(cells, *i) else { continue };
                let set = jsonb::evaluation_environments(t).ok_or(bad)?;
                Node::Array(set.into_iter().map(|x| s(Some(x))).collect())
            }
            Source::TwoNames { cells: parts, key } => {
                let mut names = Vec::new();
                for i in parts {
                    let Some(t) = text(cells, *i) else { continue };
                    let (name, tr): (Option<String>, Option<String>) =
                        serde_json::from_str(t).map_err(|_| bad)?;
                    let name = jsonb::translate(tr.as_deref(), &ctx.locale, key, name.as_deref())
                        .ok_or(bad)?;
                    names.push(name.unwrap_or_else(|| "null".into()));
                }
                // each but the last is followed by a space
                if names.len() != 2 {
                    return Err(bad);
                }
                s(Some(&names.join(" ")))
            }
            Source::InputPeriods(i) => {
                let rows: Vec<(String, Option<String>, Option<String>)> = match text(cells, *i) {
                    None => Vec::new(),
                    Some(t) => serde_json::from_str(t).map_err(|_| bad)?,
                };
                let mut items = Vec::new();
                for (iso, opening, closing) in rows {
                    // JacksonPeriodSerializer
                    let period = Node::Map(vec![("id".into(), s(Some(&iso)))]);
                    let mut item = vec![("period".into(), period)];
                    for (name, date) in [("openingDate", opening), ("closingDate", closing)] {
                        if let Some(d) = date {
                            let d = java_date(&d).ok_or(bad)?;
                            item.push((name.into(), s(Some(&d))));
                        }
                    }
                    items.push(Node::Bean {
                        klass: "org.hisp.dhis.dataset.DataInputPeriod",
                        props: item,
                    });
                }
                Node::Array(items)
            }
            Source::Uid(i) => s(text(cells, *i)),
            Source::Bool(i) => match &cells[*i] {
                Cell::Bool(b) => Node::Scalar(Value::Bool(*b)),
                _ => return Err(bad),
            },
            Source::ObjectTypes(i) => {
                let stored: Vec<String> =
                    serde_json::from_str(text(cells, *i).unwrap_or("[]")).map_err(|_| bad)?;
                if stored.iter().any(|s| !OBJECT_TYPES.contains(&s.as_str())) {
                    return Err(bad);
                }
                let declared = OBJECT_TYPES
                    .iter()
                    .copied()
                    .filter(|t| stored.iter().any(|s| s == t));
                let order = dhis_core_model::java::hash::hash_set_order(
                    declared,
                    dhis_core_model::java::hash::Construction::Default,
                )
                .ok_or(bad)?;
                Node::Array(order.into_iter().map(|t| s(Some(t))).collect())
            }
            Source::IsDefault(i) => Node::Scalar(Value::Bool(text(cells, *i) == Some("default"))),
            Source::FirstRef(i) => {
                let items: Vec<Value> = match text(cells, *i) {
                    None => continue,
                    Some(t) => serde_json::from_str(t).map_err(|_| bad)?,
                };
                match items.first().and_then(|v| v.as_str()) {
                    None => continue,
                    Some(uid) => ctx.reference(name, uid)?,
                }
            }
            Source::Collection { index, kind } => {
                let items: Vec<Value> = match text(cells, *index) {
                    None => Vec::new(),
                    Some(t) => serde_json::from_str(t).map_err(|_| bad)?,
                };
                match kind {
                    CollectionKind::Refs => Node::Array(
                        items
                            .iter()
                            .map(|v| ctx.reference(name, v.as_str().ok_or(bad)?))
                            .collect::<Result<_, _>>()?,
                    ),
                    CollectionKind::IdMaps => Node::Array(
                        items
                            .iter()
                            .map(|v| Node::Map(vec![("id".into(), Node::Scalar(v.clone()))]))
                            .collect(),
                    ),
                    CollectionKind::Users => {
                        let mut out = Vec::new();
                        for v in &items {
                            let a = v.as_array().ok_or(bad)?;
                            let f = |i: usize| a.get(i).and_then(|x| x.as_str());
                            let name = match f(2) {
                                Some(n) => n.to_string(),
                                None => {
                                    format!("{} {}", f(3).unwrap_or("null"), f(4).unwrap_or("null"))
                                }
                            };
                            out.push(Node::Map(vec![
                                ("id".into(), s(f(0))),
                                ("code".into(), s(f(1))),
                                ("name".into(), s(Some(&name))),
                                ("displayName".into(), s(Some(&name))),
                                ("username".into(), s(f(5))),
                            ]));
                        }
                        Node::Array(out)
                    }
                    CollectionKind::Values { string_set } => {
                        if *string_set && items.iter().any(Value::is_number) {
                            let ints: Option<Vec<i64>> = items.iter().map(Value::as_i64).collect();
                            let sorted = ints.and_then(int_set_order).ok_or(bad)?;
                            Node::Array(
                                sorted
                                    .into_iter()
                                    .map(|v| Node::Scalar(Value::from(v)))
                                    .collect(),
                            )
                        } else if *string_set {
                            let strs: Vec<&str> = items.iter().filter_map(|v| v.as_str()).collect();
                            if strs.len() != items.len() {
                                return Err(bad);
                            }
                            let order = dhis_core_model::java::hash::hash_set_order(
                                strs,
                                dhis_core_model::java::hash::Construction::Default,
                            )
                            .ok_or(bad)?;
                            Node::Array(
                                order
                                    .into_iter()
                                    .map(|s| Node::Scalar(Value::String(s.into())))
                                    .collect(),
                            )
                        } else {
                            Node::Array(items.into_iter().map(Node::Scalar).collect())
                        }
                    }
                }
            }
        };
        props.push((name.to_string(), node));
    }
    Ok(Node::Bean {
        klass: ctx.schema.klass.as_str(),
        props,
    })
}

/// A `jbList` column. `None` for empty strings, which Java's mapper may read as null, and for
/// other values.
pub(super) fn string_list(column: &str) -> Option<Vec<String>> {
    let list: Vec<String> = serde_json::from_str(column).ok()?;
    (!list.iter().any(String::is_empty)).then_some(list)
}

/// Criteria as the metadata endpoints write them: nulls left out.
fn criteria_node(item: Item) -> Node {
    match item {
        Item::Null => Node::Scalar(Value::Null),
        Item::Bool(b) => Node::Scalar(Value::Bool(b)),
        Item::Int(i) => Node::Scalar(Value::from(i)),
        Item::Text(t) | Item::Date(t) => Node::Scalar(Value::String(t)),
        Item::Array(items) => Node::Array(items.into_iter().map(criteria_node).collect()),
        Item::Object(klass, members) => Node::Bean {
            klass,
            props: members
                .into_iter()
                .filter(|(_, v)| *v != Item::Null)
                .map(|(n, v)| (n.into(), criteria_node(v)))
                .collect(),
        },
    }
}

/// The order of a persistent `Set<Integer>`. Hibernate makes the `HashSet` with 16 buckets when it
/// loads the rows, but sized `n + (int) (n * .75)` when the set comes from its second-level cache.
/// An integer's bucket is its value modulo the size, so values below the smaller of both sizes come
/// out ascending either way; `None` for any other set.
fn int_set_order(mut values: Vec<i64>) -> Option<Vec<i64>> {
    let n = values.len();
    let cached = (n + n * 3 / 4).next_power_of_two();
    let buckets = i64::try_from(cached.min(16)).ok()?;
    if n > 1 && values.iter().any(|v| !(0..buckets).contains(v)) {
        return None;
    }
    values.sort_unstable();
    Some(values)
}

/// `getObject`.
async fn get_object(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    Path(uid): Path<String>,
    req: Request,
    schema: &'static RegisteredSchema,
) -> Response {
    if !is_uid_segment(&uid) {
        return fallback("not an object id");
    }
    if !json_requested(&req) {
        return fallback("content negotiation");
    }
    let parts = RequestParts::of(&req);
    drop(req);
    match object(&state, &user, &uid, &parts, schema, None).await {
        Ok(r) => r,
        Err(NotPorted(reason)) => fallback(reason),
    }
}

/// Paths below an object that have a handler of their own, where Java has a property too or might
/// get one.
const NOT_PROPERTIES: [&str; 14] = [
    "gist",
    "metadata",
    "version",
    "form",
    "categoryCombos",
    "dataValueSet",
    "operands",
    "design",
    "data",
    "ancestors",
    "children",
    "descendants",
    "parents",
    "errors",
];

/// `getObjectProperty`: the object with this property alone.
async fn get_object_property(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    req: Request,
    schema: &'static RegisteredSchema,
) -> Response {
    let (uid, property) = {
        let mut segments = req.uri().path().trim_end_matches('/').rsplit('/');
        let property = segments.next().unwrap_or_default().to_string();
        (segments.next().unwrap_or_default().to_string(), property)
    };
    if !is_uid_segment(&uid) {
        return fallback("not an object id");
    }
    if !json_requested(&req) {
        return fallback("content negotiation");
    }
    if NOT_PROPERTIES.contains(&property.as_str()) || schema.property(&property).is_none() {
        return fallback("not a property");
    }
    let parts = RequestParts::of(&req);
    drop(req);
    match object(&state, &user, &uid, &parts, schema, Some(&property)).await {
        Ok(r) => r,
        Err(NotPorted(reason)) => fallback(reason),
    }
}

/// What the handlers need of the request (owned, so the future stays `Send`).
pub(crate) struct RequestParts {
    query: Option<String>,
    headers: http::HeaderMap,
    original_path: String,
}

impl RequestParts {
    pub(crate) fn of(req: &Request) -> Self {
        RequestParts {
            query: req.uri().query().map(str::to_string),
            headers: req.headers().clone(),
            original_path: req
                .extensions()
                .get::<RequestContext>()
                .map_or_else(|| req.uri().path().to_string(), |c| c.original_path.clone()),
        }
    }
}

/// What reading objects of a type with a field selection needs, for one user: the ACL user, the
/// translation locale and the row's SQL (columns and joins of table `e`) with the sources of the
/// written properties.
struct Prepared<'u> {
    schema: &'static RegisteredSchema,
    acl_user: dhis_acl::User<'u>,
    locale: Locale,
    includes: std::collections::BTreeSet<String>,
    transforms: Transforms,
    table: &'static str,
    uid_col: String,
    /// The object has no uid ([`embedded_entity`]): `uid_col` is its database id.
    by_id: bool,
    sel: Select<'u>,
    sources: Vec<(&'static str, Source)>,
    sharing_col: Option<usize>,
    translations_col: Option<usize>,
    uid_index: usize,
    /// A column that must not be null (see [`name_getter`]).
    required: Option<usize>,
    attributes: nested::AttributeFields<'u>,
}

/// `HibernateTrackedEntityAttributeStore#getAllTrigramIndexedTrackedEntityAttributes`, for one row.
const TRIGRAM_INDEXED: &str = r"exists (select 1 from pg_indexes idx
 where cast(substring(idx.indexdef from 'trackedentityattributeid\s*=\s*(\d+)') as bigint) = e.{id}
 and idx.tablename = 'trackedentityattributevalue' and idx.indexdef ilike '%gin_trgm_ops%'
 and idx.indexdef ilike '%WHERE%'
 and idx.indexdef ~ '[(]?\s*trackedentityattributeid\s*=\s*\d+\s*[)]?')";

fn prepare<'u>(
    user: &'u CurrentUser,
    schema: &'static RegisteredSchema,
    fields: &str,
    list_fields: &str,
) -> Result<Prepared<'u>, NotPorted> {
    static EMPTY: Vec<String> = Vec::new();
    let authorities = user
        .authorities
        .as_ref()
        .ok_or(NotPorted("no authorities"))?;
    let superuser = user.is_super() == Some(true);
    let identity = user.identity.as_ref();
    if !superuser && identity.is_none() {
        return Err(NotPorted("session identity unknown"));
    }
    let acl_user = dhis_acl::User {
        superuser,
        uid: identity.map_or("", |i| i.uid.as_str()),
        group_ids: identity.map_or(&EMPTY, |i| &i.group_ids),
        authorities,
    };
    if !dhis_acl::can_read_type(&acl_user, schema) {
        return Err(NotPorted("type not readable"));
    }
    let locale_text = translation_locale(user, "").ok_or(NotPorted("locale"))?;
    let locale = Locale::parse(&locale_text).map_err(|_| NotPorted("locale"))?;

    let paths = dhis_query::fields::parse(fields).map_err(|_| NotPorted("fields"))?;
    // the items of a dimension have no schema here, so a preset would select nothing of them
    if paths.iter().any(|p| {
        let segments = p.path.segments();
        segments.len() > 1 && segments[0] == "items" && segments[1].starts_with([':', '*'])
    }) {
        return Err(NotPorted("item fields"));
    }
    let selection = select(&paths, &schema.klass).map_err(|_| NotPorted("transformers"))?;

    let attributes = nested::AttributeFields::plan(schema, &selection.includes, &paths, || {
        (acl_user.clone(), locale.clone())
    })?;
    let mut prepared = prepare_with(acl_user, locale, schema, selection.includes)?;
    prepared.attributes = attributes;
    // TrackedEntityAttributeController#postProcessResponseEntity: only when the text of `fields`
    // holds one of these (so not for `:all`, nor for an object without `fields`)
    if schema.simple_name() == "TrackedEntityAttribute"
        && (list_fields.contains('*') || list_fields.contains("trigramIndexed"))
    {
        let id = &hibernate::entity(&schema.klass)
            .and_then(|e| e.id.as_ref())
            .ok_or(NotPorted("id"))?
            .column;
        let index = prepared
            .sel
            .add(TRIGRAM_INDEXED.replace("{id}", id), ColumnType::Bool);
        for (_, source) in prepared
            .sources
            .iter_mut()
            .filter(|(name, _)| *name == "trigramIndexed")
        {
            *source = Source::Bool(index);
        }
    }
    prepared.transforms = selection.transforms;
    Ok(prepared)
}

/// [`prepare`] for known include paths (relative to `schema`).
fn prepare_with<'u>(
    acl_user: dhis_acl::User<'u>,
    locale: Locale,
    schema: &'static RegisteredSchema,
    includes: std::collections::BTreeSet<String>,
) -> Result<Prepared<'u>, NotPorted> {
    let entity = hibernate::entity(&schema.klass).ok_or(NotPorted("not mapped"))?;
    if !entity.is_plain_class() {
        return Err(NotPorted("mapping shape"));
    }
    let table = entity.table.as_deref().ok_or(NotPorted("table"))?;
    let by_id = embedded_entity(&schema.klass).map(|(_, id)| id.to_string());
    let (by_id, uid_col) = match by_id {
        Some(id) => (true, id),
        None => (false, mapped_column(entity, "uid").ok_or(NotPorted("uid"))?),
    };
    let mut sel = Select {
        columns: Vec::new(),
        joins: Vec::new(),
        children: Vec::new(),
        acl_user: acl_user.clone(),
        locale: locale.clone(),
    };
    let sources = plan_sources(schema, entity, &includes, &mut sel)?;
    let sharing_col =
        mapped_column(entity, "sharing").map(|c| sel.add(format!("e.{c}::text"), ColumnType::Text));
    let translations_col = mapped_column(entity, "translations")
        .map(|c| sel.add(format!("e.{c}::text"), ColumnType::Text));
    let cast = if by_id { "::text" } else { "" };
    let uid_index = sel.add(format!("e.{uid_col}{cast}"), ColumnType::Text);
    let required = mapped_column(entity, "name")
        .filter(|_| name_getter(entity, "name"))
        .map(|c| sel.add(format!("e.{c}"), ColumnType::Text));
    Ok(Prepared {
        schema,
        acl_user,
        locale,
        includes,
        transforms: Transforms::default(),
        table,
        uid_col,
        by_id,
        sel,
        sources,
        sharing_col,
        translations_col,
        uid_index,
        required,
        attributes: nested::AttributeFields::default(),
    })
}

impl Prepared<'_> {
    fn select_list(&self) -> String {
        let list: Vec<&str> = self.sel.columns.iter().map(|(e, _)| e.as_str()).collect();
        list.join(", ")
    }

    fn cells(&self, row: &sqlx::postgres::PgRow) -> Result<Vec<Cell>, NotPorted> {
        let mut cells = Vec::with_capacity(self.sel.columns.len());
        for (i, (_, ty)) in self.sel.columns.iter().enumerate() {
            cells.push(decode(row, i, *ty).ok_or(NotPorted("column type"))?);
        }
        if self.required.is_some_and(|i| text(&cells, i).is_none()) {
            return Err(NotPorted("no stored name"));
        }
        Ok(cells)
    }

    /// `applySharingDisplayNames` (only when `sharing` is written): the display names of the
    /// users and groups in the row's sharing, added to `names`.
    async fn sharing_display_names(
        &self,
        db: &sqlx::PgPool,
        cells: &[Cell],
        names: &mut std::collections::HashMap<String, Option<String>>,
    ) -> Result<(), NotPorted> {
        if !self.includes.contains("sharing") {
            return Ok(());
        }
        let Some(text) = self.sharing_col.and_then(|i| self::text(cells, i)) else {
            return Ok(());
        };
        let sharing = acl_sharing(Some(text)).ok_or(NotPorted("sharing"))?;
        for (id, _) in &sharing.users {
            if !names.contains_key(id) {
                let n = user_display_name(db, id).await?;
                names.insert(id.clone(), n);
            }
        }
        for (id, _) in &sharing.user_groups {
            if !names.contains_key(id) {
                let n = group_display_name(db, id, &self.locale).await?;
                names.insert(id.clone(), n);
            }
        }
        Ok(())
    }

    /// Whether the row is a default object to leave out.
    fn is_default(&self, cells: &[Cell], defaults: Option<&HashSet<String>>) -> bool {
        defaults.is_some_and(|d| text(cells, self.uid_index).is_some_and(|uid| d.contains(uid)))
    }
}

/// `FieldFilterSimpleBeanPropertyFilter` with `excludeDefaults`: no property of a default object
/// is written.
fn clear_default(node: &mut Node, defaults: &HashSet<String>) {
    // references are rendered as beans without a class, holding the id
    if let Node::Bean { klass: "", props } = node
        && props.iter().any(|(k, v)| {
            k == "id" && matches!(v, Node::Scalar(Value::String(s)) if defaults.contains(s))
        })
    {
        props.clear();
    }
}

/// The uids of the default category objects (`SystemDefaultMetadataObject#isDefault`: named
/// `default`).
async fn default_objects(db: &sqlx::PgPool) -> Result<HashSet<String>, NotPorted> {
    let mut parts = Vec::new();
    for klass in DEFAULT_NAMED {
        let entity = hibernate::entity(klass).ok_or(NotPorted("not mapped"))?;
        let column = |f: &str| {
            entity
                .properties
                .get(f)
                .and_then(|m| m.column.as_deref())
                .ok_or(NotPorted("default column"))
        };
        parts.push(format!(
            "select {} from {} where {} = 'default'",
            column("uid")?,
            entity.table.as_deref().ok_or(NotPorted("table"))?,
            column("name")?
        ));
    }
    sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(parts.join(" union all ")))
        .fetch_all(db)
        .await
        .map(|v| v.into_iter().collect())
        .map_err(|_| NotPorted("default objects"))
}

async fn object(
    state: &AppState,
    user: &CurrentUser,
    uid: &str,
    req: &RequestParts,
    schema: &'static RegisteredSchema,
    property: Option<&str>,
) -> Result<Response, NotPorted> {
    let db = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let params = Params::parse(req.query.as_deref());
    let defaults = match params.all("defaults").as_slice() {
        // getObjectProperty does not read it
        _ if property.is_some() => None,
        [] | ["INCLUDE"] => None,
        ["EXCLUDE"] => Some(default_objects(db).await?),
        _ => return Err(NotPorted("defaults parameter")),
    };
    // getFieldsObject(): `*` unless given
    let fields = {
        let all = params.all("fields");
        let none = all.is_empty() || all.iter().all(|f| f.is_empty());
        if let Some(property) = property {
            let of_it = if none { ":all".into() } else { all.join(",") };
            format!("{property}[{of_it}]")
        } else if none {
            "*".to_string()
        } else {
            all.join(",")
        }
    };
    // getFieldsJsonList(): the default of lists, also where Java uses it for an object
    let list_fields = if property.is_none() && params.all("fields").iter().all(|f| f.is_empty()) {
        "id,displayName"
    } else {
        &fields
    };
    let prep = prepare(user, schema, &fields, list_fields)?;
    let entity = hibernate::entity(&schema.klass).ok_or(NotPorted("not mapped"))?;

    // manager.get: the object, if the user can read it (sharing)
    let access_sql =
        if prep.acl_user.superuser || schema.property("sharing").is_none_or(|p| !p.persisted) {
            "1=1".to_string()
        } else {
            // getSharingPredicates, as for lists: the user's groups now (from the database), not
            // the session's; `access` is computed from the session's
            let groups = dhis_db::users::group_uids_by_uid(db, prep.acl_user.uid)
                .await
                .map_err(|_| NotPorted("user groups"))?;
            dhis_query::gist::plan::sharing_condition("e", entity, prep.acl_user.uid, &groups)
                .ok_or(NotPorted("sharing filter"))?
        };
    let sql = format!(
        "select {} from {} e{} where e.{} = $1 and ({access_sql})",
        prep.select_list(),
        prep.table,
        prep.sel.joins.concat(),
        prep.uid_col
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(uid)
        .fetch_optional(db)
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "metadata object query failed");
            NotPorted("query failed")
        })?;
    let Some(row) = row else {
        // getEntity: NotFoundException(type, uid)
        return Ok(WebMessage::not_found(format!(
            "{} with id {uid} could not be found.",
            schema.simple_name()
        ))
        .into_response());
    };
    let cells = prep.cells(&row)?;
    if prep.is_default(&cells, defaults.as_ref()) {
        return Err(NotPorted("excluded default object"));
    }
    let json = prep
        .rows_json(
            db,
            &[cells],
            &api_path(&req.headers, &req.original_path),
            defaults.as_ref(),
            true,
        )
        .await?
        .pop()
        .ok_or(NotPorted("no row"))?;
    let mut r = json_response(json);
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, private"),
    );
    Ok(r)
}

/// `UserStore#getDisplayName`: `concat(firstname, ' ', surname)`.
async fn user_display_name(db: &sqlx::PgPool, uid: &str) -> Result<Option<String>, NotPorted> {
    sqlx::query_scalar::<_, Option<String>>(
        "select concat(firstname, ' ', surname) from userinfo where uid = $1",
    )
    .bind(uid)
    .fetch_optional(db)
    .await
    .map(Option::flatten)
    .map_err(|_| NotPorted("user display name"))
}

/// `UserGroupService#getDisplayName`: the group's display name (translated); a missing group
/// fails in Java.
async fn group_display_name(
    db: &sqlx::PgPool,
    uid: &str,
    locale: &Locale,
) -> Result<Option<String>, NotPorted> {
    let row: Option<(Option<String>, Option<String>)> =
        sqlx::query_as("select name, translations::text from usergroup where uid = $1")
            .bind(uid)
            .fetch_optional(db)
            .await
            .map_err(|_| NotPorted("group display name"))?;
    let (name, tr) = row.ok_or(NotPorted("missing group"))?;
    jsonb::translate(tr.as_deref(), locale, "NAME", name.as_deref())
        .ok_or(NotPorted("group translations"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_sets_have_one_order_or_none() {
        assert_eq!(int_set_order(vec![2, 1]), Some(vec![1, 2]));
        assert_eq!(int_set_order(vec![9]), Some(vec![9]));
        // 1 and 5 share a bucket of the 4 a cached set has, but not of the 16 a loaded one has
        assert_eq!(int_set_order(vec![5, 1]), None);
        assert_eq!(int_set_order(vec![4, 3, 2, 1]), Some(vec![1, 2, 3, 4]));
    }
}
