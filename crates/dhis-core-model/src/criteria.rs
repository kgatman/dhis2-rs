//! Value classes stored as JSON columns, described by their fields: the search criteria of saved
//! filters and the settings of dashboards. Java reads them with the mapper of `JsonBinaryType` and writes the objects again, with
//! the nulls left out (the metadata endpoints) or not (Gist).

use serde_json::Value;

use crate::java::hash::{Construction, hash_set_order};
use crate::java::json::write_string;
use crate::java::time::{SYSTEM_TZ, format_iso_millis, parse_local_date_time};

/// A Java class: its name and properties, in the order Jackson writes them.
#[derive(Debug)]
pub struct Class {
    pub name: &'static str,
    fields: &'static [Field],
}

#[derive(Debug)]
struct Field {
    name: &'static str,
    kind: Kind,
    /// The field is initialised with an empty collection, which stays when the JSON has no member.
    empty: bool,
}

#[derive(Debug)]
enum Kind {
    Text,
    Bool,
    /// A primitive `boolean`: false without a member.
    Flag,
    /// A primitive `int`: 0 without a member.
    Int,
    /// An `Integer`.
    Integer,
    Date,
    Enum(&'static [&'static str]),
    List,
    /// A `HashSet<String>`.
    Set,
    Object(&'static Class),
    Objects(&'static Class),
}

/// A value read into its Java type.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Null,
    Bool(bool),
    Int(i32),
    Text(String),
    /// `yyyy-MM-dd'T'HH:mm:ss.SSS`, as stored and as the metadata endpoints write it.
    Date(String),
    Array(Vec<Item>),
    Object(&'static str, Vec<(&'static str, Item)>),
}

const fn field(name: &'static str, kind: Kind) -> Field {
    Field {
        name,
        kind,
        empty: false,
    }
}

const fn or_empty(name: &'static str, kind: Kind) -> Field {
    Field {
        name,
        kind,
        empty: true,
    }
}

const ORG_UNIT_MODE: Kind = Kind::Enum(&[
    "SELECTED",
    "CHILDREN",
    "DESCENDANTS",
    "ACCESSIBLE",
    "CAPTURE",
    "ALL",
]);
const USER_MODE: Kind = Kind::Enum(&["CURRENT", "PROVIDED", "NONE", "ANY", "ALL"]);
const EVENT_STATUS: Kind = Kind::Enum(&[
    "ACTIVE",
    "COMPLETED",
    "VISITED",
    "SCHEDULE",
    "OVERDUE",
    "SKIPPED",
]);
const ENROLLMENT_STATUS: Kind = Kind::Enum(&["ACTIVE", "COMPLETED", "CANCELLED"]);
/// `RelativePeriodEnum`.
const RELATIVE_PERIOD: Kind = Kind::Enum(&[
    "TODAY",
    "YESTERDAY",
    "LAST_3_DAYS",
    "LAST_7_DAYS",
    "LAST_14_DAYS",
    "LAST_30_DAYS",
    "LAST_60_DAYS",
    "LAST_90_DAYS",
    "LAST_180_DAYS",
    "THIS_WEEK",
    "LAST_WEEK",
    "LAST_4_WEEKS",
    "LAST_12_WEEKS",
    "LAST_52_WEEKS",
    "WEEKS_THIS_YEAR",
    "THIS_BIWEEK",
    "LAST_BIWEEK",
    "LAST_4_BIWEEKS",
    "THIS_MONTH",
    "LAST_MONTH",
    "LAST_3_MONTHS",
    "LAST_6_MONTHS",
    "LAST_12_MONTHS",
    "MONTHS_THIS_YEAR",
    "MONTHS_LAST_YEAR",
    "THIS_BIMONTH",
    "LAST_BIMONTH",
    "LAST_6_BIMONTHS",
    "BIMONTHS_THIS_YEAR",
    "THIS_QUARTER",
    "LAST_QUARTER",
    "LAST_4_QUARTERS",
    "QUARTERS_THIS_YEAR",
    "QUARTERS_LAST_YEAR",
    "THIS_SIX_MONTH",
    "LAST_SIX_MONTH",
    "LAST_2_SIXMONTHS",
    "THIS_FINANCIAL_YEAR",
    "LAST_FINANCIAL_YEAR",
    "LAST_5_FINANCIAL_YEARS",
    "LAST_10_FINANCIAL_YEARS",
    "THIS_YEAR",
    "LAST_YEAR",
    "LAST_5_YEARS",
    "LAST_10_YEARS",
]);

const DATE_FILTER: Kind = Kind::Object(&Class {
    name: "org.hisp.dhis.programstagefilter.DateFilterPeriod",
    fields: &[
        field("startBuffer", Kind::Int),
        field("endBuffer", Kind::Int),
        field("startDate", Kind::Date),
        field("endDate", Kind::Date),
        field("period", RELATIVE_PERIOD),
        field("type", Kind::Enum(&["RELATIVE", "ABSOLUTE"])),
    ],
});

static DATA_FILTER: Class = Class {
    name: "org.hisp.dhis.programstagefilter.EventDataFilter",
    fields: &[
        field("dataItem", Kind::Text),
        field("le", Kind::Text),
        field("ge", Kind::Text),
        field("gt", Kind::Text),
        field("lt", Kind::Text),
        field("eq", Kind::Text),
        field("in", Kind::Set),
        field("like", Kind::Text),
        field("dateFilter", DATE_FILTER),
        field("null", Kind::Bool),
    ],
};

static ATTRIBUTE_FILTER: Class = Class {
    name: "org.hisp.dhis.trackedentityfilter.AttributeValueFilter",
    fields: &[
        field("attribute", Kind::Text),
        field("le", Kind::Text),
        field("ge", Kind::Text),
        field("gt", Kind::Text),
        field("lt", Kind::Text),
        field("eq", Kind::Text),
        field("in", Kind::Set),
        field("like", Kind::Text),
        field("sw", Kind::Text),
        field("ew", Kind::Text),
        field("dateFilter", DATE_FILTER),
        field("null", Kind::Bool),
    ],
};

/// `jbEventQueryCriteria`.
pub static EVENT_QUERY: Class = Class {
    name: "org.hisp.dhis.programstagefilter.EventQueryCriteria",
    fields: &[
        field("followUp", Kind::Bool),
        field("organisationUnit", Kind::Text),
        field("ouMode", ORG_UNIT_MODE),
        field("assignedUserMode", USER_MODE),
        field("assignedUsers", Kind::Set),
        field("order", Kind::Text),
        or_empty("displayColumnOrder", Kind::List),
        field("dataFilters", Kind::Objects(&DATA_FILTER)),
        field("events", Kind::Set),
        field("status", EVENT_STATUS),
        field("eventDate", DATE_FILTER),
        field("dueDate", DATE_FILTER),
        field("lastUpdatedDate", DATE_FILTER),
        field("completedDate", DATE_FILTER),
    ],
};

/// `jbEntityQueryCriteria`.
pub static ENTITY_QUERY: Class = Class {
    name: "org.hisp.dhis.trackedentityfilter.EntityQueryCriteria",
    fields: &[
        field("programStage", Kind::Text),
        field("followUp", Kind::Bool),
        field("organisationUnit", Kind::Text),
        field("ouMode", ORG_UNIT_MODE),
        field("assignedUserMode", USER_MODE),
        field("assignedUsers", Kind::Set),
        field("order", Kind::Text),
        or_empty("displayColumnOrder", Kind::List),
        field("trackedEntityType", Kind::Text),
        field("eventStatus", EVENT_STATUS),
        field("enrollmentStatus", ENROLLMENT_STATUS),
        field("eventDate", DATE_FILTER),
        field("lastUpdatedDate", DATE_FILTER),
        field("enrollmentIncidentDate", DATE_FILTER),
        field("enrollmentCreatedDate", DATE_FILTER),
        field("trackedEntityInstances", Kind::Set),
        or_empty("attributeValueFilters", Kind::Objects(&ATTRIBUTE_FILTER)),
    ],
};

/// `jbProgramStageQueryCriteria`.
pub static STAGE_QUERY: Class = Class {
    name: "org.hisp.dhis.programstageworkinglist.ProgramStageQueryCriteria",
    fields: &[
        field("eventStatus", EVENT_STATUS),
        field("eventCreatedAt", DATE_FILTER),
        field("eventOccurredAt", DATE_FILTER),
        field("eventScheduledAt", DATE_FILTER),
        field("enrollmentStatus", ENROLLMENT_STATUS),
        field("enrolledAt", DATE_FILTER),
        field("enrollmentOccurredAt", DATE_FILTER),
        field("order", Kind::Text),
        or_empty("displayColumnOrder", Kind::List),
        field("orgUnit", Kind::Text),
        field("ouMode", ORG_UNIT_MODE),
        field("assignedUserMode", USER_MODE),
        or_empty("assignedUsers", Kind::Set),
        or_empty("dataFilters", Kind::Objects(&DATA_FILTER)),
        or_empty("attributeValueFilters", Kind::Objects(&ATTRIBUTE_FILTER)),
        field("followUp", Kind::Bool),
    ],
};

/// An item of `jlbEventFilter`.
static ENTITY_EVENT_FILTER: Class = Class {
    name: "org.hisp.dhis.trackedentityfilter.EventFilter",
    fields: &[
        field("programStage", Kind::Text),
        field("eventStatus", EVENT_STATUS),
        field(
            "eventCreatedPeriod",
            Kind::Object(&Class {
                name: FILTER_PERIOD,
                fields: &[field("periodFrom", Kind::Int), field("periodTo", Kind::Int)],
            }),
        ),
        field("assignedUserMode", USER_MODE),
        or_empty("assignedUsers", Kind::Set),
    ],
};

pub const FILTER_PERIOD: &str = "org.hisp.dhis.trackedentityfilter.FilterPeriod";

/// `jblDashboardLayout`.
static LAYOUT: Class = Class {
    name: "org.hisp.dhis.dashboard.design.Layout",
    fields: &[
        field(
            "spacing",
            Kind::Object(&Class {
                name: "org.hisp.dhis.dashboard.design.Spacing",
                fields: &[field("column", Kind::Integer), field("row", Kind::Integer)],
            }),
        ),
        field(
            "columns",
            Kind::Objects(&Class {
                name: "org.hisp.dhis.dashboard.design.Column",
                fields: &[field("index", Kind::Integer), field("span", Kind::Integer)],
            }),
        ),
    ],
};

/// `jbDashboardItemConfig`.
static ITEM_CONFIG: Class = Class {
    name: "org.hisp.dhis.dashboard.design.ItemConfig",
    fields: &[
        field("insertHeight", Kind::Integer),
        field("insertPosition", Kind::Enum(&["START", "END"])),
    ],
};

/// `jbEmbeddedDashboard`.
static EMBEDDED_DASHBOARD: Class = Class {
    name: "org.hisp.dhis.dashboard.embedded.EmbeddedDashboard",
    fields: &[
        field("provider", Kind::Enum(&["SUPERSET"])),
        field("id", Kind::Text),
        field(
            "options",
            Kind::Object(&Class {
                name: "org.hisp.dhis.dashboard.embedded.EmbeddedOptions",
                fields: &[
                    field("hideTab", Kind::Flag),
                    field("hideChartControls", Kind::Flag),
                    field(
                        "filters",
                        Kind::Object(&Class {
                            name: "org.hisp.dhis.dashboard.embedded.FilterOptions",
                            fields: &[field("visible", Kind::Flag), field("expanded", Kind::Flag)],
                        }),
                    ),
                ],
            }),
        ),
        field(
            "security",
            Kind::Object(&Class {
                name: "org.hisp.dhis.dashboard.embedded.EmbeddedSecurity",
                fields: &[field("restrictOrgUnitHierarchy", Kind::Flag)],
            }),
        ),
    ],
};

/// The stored value classes a column can hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Criteria {
    Event,
    Entity,
    Stage,
    /// A list of event filters.
    EntityEvents,
    DashboardLayout,
    DashboardItemConfig,
    EmbeddedDashboard,
}

impl Criteria {
    /// By the name of the Hibernate type.
    pub fn of_type(hibernate_type: &str) -> Option<Criteria> {
        Some(match hibernate_type {
            "jbEventQueryCriteria" => Criteria::Event,
            "jbEntityQueryCriteria" => Criteria::Entity,
            "jbProgramStageQueryCriteria" => Criteria::Stage,
            "jlbEventFilter" => Criteria::EntityEvents,
            "jblDashboardLayout" => Criteria::DashboardLayout,
            "jbDashboardItemConfig" => Criteria::DashboardItemConfig,
            "jbEmbeddedDashboard" => Criteria::EmbeddedDashboard,
            _ => return None,
        })
    }

    /// The column's value as Java reads it. `None` when Java's reading would fail or is not
    /// reproduced (values of another JSON type, which Jackson may convert, and empty strings, which
    /// one of the two mappers reads as null).
    pub fn read(self, column: &str) -> Option<Item> {
        let v: Value = serde_json::from_str(column).ok()?;
        match self {
            Criteria::Event => object(&EVENT_QUERY, &v),
            Criteria::Entity => object(&ENTITY_QUERY, &v),
            Criteria::Stage => object(&STAGE_QUERY, &v),
            Criteria::EntityEvents => objects(&ENTITY_EVENT_FILTER, &v),
            Criteria::DashboardLayout => object(&LAYOUT, &v),
            Criteria::DashboardItemConfig => object(&ITEM_CONFIG, &v),
            Criteria::EmbeddedDashboard => object(&EMBEDDED_DASHBOARD, &v),
        }
    }
}

impl Item {
    /// A property of an object; `None` for null and for what is no object.
    pub fn get(&self, name: &str) -> Option<&Item> {
        let Item::Object(_, members) = self else {
            return None;
        };
        members
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v)
            .filter(|v| **v != Item::Null)
    }

    /// The elements of an array; none for null and for what is no array.
    pub fn items(&self) -> &[Item] {
        match self {
            Item::Array(items) => items,
            _ => &[],
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Item::Text(t) => Some(t),
            _ => None,
        }
    }

    /// As the mapper of `JsonBinaryType` stores it: without nulls.
    pub fn stored(&self) -> Value {
        match self {
            Item::Null => Value::Null,
            Item::Bool(b) => (*b).into(),
            Item::Int(i) => (*i).into(),
            Item::Text(t) | Item::Date(t) => t.as_str().into(),
            Item::Array(items) => items.iter().map(Item::stored).collect(),
            Item::Object(_, members) => (members.iter())
                .filter(|(_, v)| *v != Item::Null)
                .map(|(name, v)| (name.to_string(), v.stored()))
                .collect(),
        }
    }

    /// As a plain `ObjectMapper` writes it (Gist): with nulls, and dates as milliseconds.
    pub fn plain_json(&self) -> Option<String> {
        let mut out = String::new();
        self.write(&mut out)?;
        Some(out)
    }

    fn write(&self, out: &mut String) -> Option<()> {
        match self {
            Item::Null => out.push_str("null"),
            Item::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Item::Int(i) => out.push_str(&i.to_string()),
            Item::Text(t) => write_string(out, t),
            Item::Date(d) => out.push_str(&parse_local_date_time(d, &SYSTEM_TZ)?.to_string()),
            Item::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write(out)?;
                }
                out.push(']');
            }
            Item::Object(_, members) => {
                out.push('{');
                for (i, (name, value)) in members.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_string(out, name);
                    out.push(':');
                    value.write(out)?;
                }
                out.push('}');
            }
        }
        Some(())
    }
}

fn object(class: &'static Class, v: &Value) -> Option<Item> {
    let stored = v.as_object()?;
    // one mapper ignores unknown members, the other fails on them
    if stored
        .keys()
        .any(|k| class.fields.iter().all(|f| f.name != k))
    {
        return None;
    }
    let members = class
        .fields
        .iter()
        .map(|f| Some((f.name, member(f, stored.get(f.name))?)))
        .collect::<Option<_>>()?;
    Some(Item::Object(class.name, members))
}

fn objects(class: &'static Class, v: &Value) -> Option<Item> {
    let items = v.as_array()?.iter().map(|v| object(class, v));
    Some(Item::Array(items.collect::<Option<_>>()?))
}

fn member(f: &Field, v: Option<&Value>) -> Option<Item> {
    let v = match v {
        None if f.empty => return Some(Item::Array(vec![])),
        None | Some(Value::Null) => {
            return Some(match f.kind {
                Kind::Int => Item::Int(0),
                Kind::Flag => Item::Bool(false),
                _ => Item::Null,
            });
        }
        Some(v) => v,
    };
    let text = |v: &Value| v.as_str().filter(|t| !t.is_empty()).map(str::to_string);
    Some(match &f.kind {
        Kind::Text => Item::Text(text(v)?),
        Kind::Bool | Kind::Flag => Item::Bool(v.as_bool()?),
        Kind::Int | Kind::Integer => Item::Int(v.as_i64()?.try_into().ok()?),
        Kind::Date => Item::Date(text(v).filter(|d| is_date(d))?),
        Kind::Enum(constants) => Item::Text(text(v).filter(|t| constants.contains(&t.as_str()))?),
        Kind::List | Kind::Set => {
            let items: Vec<String> = v.as_array()?.iter().map(text).collect::<Option<_>>()?;
            let order = match f.kind {
                Kind::Set => {
                    hash_set_order(items.iter().map(String::as_str), Construction::Default)?
                }
                _ => items.iter().map(String::as_str).collect(),
            };
            Item::Array(order.into_iter().map(|s| Item::Text(s.into())).collect())
        }
        Kind::Object(class) => object(class, v)?,
        Kind::Objects(class) => objects(class, v)?,
    })
}

/// The one format `WriteDateStdSerializer` stores, of a time that exists in the server time zone
/// (Java would write another one back).
fn is_date(s: &str) -> bool {
    let pattern = "0000-00-00T00:00:00.000";
    s.len() == pattern.len()
        && s.bytes().zip(pattern.bytes()).all(|(c, p)| match p {
            b'0' => c.is_ascii_digit(),
            p => c == p,
        })
        && parse_local_date_time(s, &SYSTEM_TZ).is_some_and(|t| format_iso_millis(t) == s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_members_keep_the_initial_values() {
        let read = |c: Criteria| c.read("{}").unwrap().plain_json().unwrap();
        assert!(read(Criteria::Event).contains("\"displayColumnOrder\":[],\"dataFilters\":null"));
        assert!(read(Criteria::Stage).contains("\"assignedUsers\":[],\"dataFilters\":[]"));
        assert_eq!(
            Criteria::EntityEvents
                .read("[{\"eventCreatedPeriod\":{}}]")
                .unwrap()
                .plain_json()
                .unwrap(),
            "[{\"programStage\":null,\"eventStatus\":null,\"eventCreatedPeriod\":{\"periodFrom\":0,\
             \"periodTo\":0},\"assignedUserMode\":null,\"assignedUsers\":[]}]"
        );
    }

    #[test]
    fn primitives_have_their_defaults_and_boxed_values_are_null() {
        let read = |c: Criteria, json| c.read(json).unwrap().plain_json().unwrap();
        assert_eq!(
            read(Criteria::DashboardItemConfig, "{}"),
            r#"{"insertHeight":null,"insertPosition":null}"#
        );
        assert!(
            read(
                Criteria::EmbeddedDashboard,
                r#"{"options":{"hideTab":true}}"#
            )
            .contains(r#""options":{"hideTab":true,"hideChartControls":false,"filters":null}"#)
        );
    }

    #[test]
    fn sets_have_the_order_of_java() {
        let c = Criteria::Event
            .read(r#"{"dataFilters":[{"in":["b","a","zz"]}]}"#)
            .unwrap();
        // measured
        assert!(c.plain_json().unwrap().contains(r#""in":["zz","a","b"]"#));
    }

    #[test]
    fn nulls_are_not_stored() {
        let read = |json| Criteria::Event.read(json).unwrap().stored();
        assert_eq!(read("{}"), serde_json::json!({"displayColumnOrder": []}));
        let due =
            r#"{"displayColumnOrder":null,"dueDate":{"startDate":"2024-02-03T00:00:00.000"}}"#;
        assert_eq!(
            read(due),
            serde_json::json!({"dueDate": {
                "startDate": "2024-02-03T00:00:00.000", "startBuffer": 0, "endBuffer": 0
            }})
        );
    }

    #[test]
    fn what_java_may_read_otherwise_is_refused() {
        for c in [
            r#"{"status":"NOPE"}"#,
            r#"{"followUp":"true"}"#,
            r#"{"order":""}"#,
            r#"{"unknown":1}"#,
            r#"{"eventDate":{"startDate":"2024-01-01"}}"#,
            r#"{"eventDate":{"startDate":"2024-02-30T00:00:00.000"}}"#,
            "[]",
        ] {
            assert_eq!(Criteria::Event.read(c), None, "{c}");
        }
    }

    #[test]
    fn dates_are_milliseconds_for_gist() {
        let c = Criteria::Event
            .read(r#"{"dueDate":{"startDate":"2024-02-03T00:00:00.000"}}"#)
            .unwrap();
        let millis = parse_local_date_time("2024-02-03T00:00:00.000", &SYSTEM_TZ).unwrap();
        let want = format!("\"startDate\":{millis},\"endDate\":null");
        assert!(c.plain_json().unwrap().contains(&want));
        let due = c.get("dueDate").unwrap();
        assert_eq!(
            due.get("startDate"),
            Some(&Item::Date("2024-02-03T00:00:00.000".into()))
        );
    }
}
