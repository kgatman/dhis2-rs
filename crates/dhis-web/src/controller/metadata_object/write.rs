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
use dhis_auth::sessions::Identity;
use dhis_config::ConfigurationKey as K;
use dhis_core_model::criteria::Criteria;
use dhis_core_model::java::hash::{Construction, hash_set_order};
use dhis_core_model::java::{json, time};
use dhis_core_model::uid::{generate_uid, is_valid_uid};
use dhis_query::attribute_flags::{ATTRIBUTE, OBJECT_TYPES, flag_sql};
use dhis_schema::PropertyType;
use http::{HeaderMap, StatusCode};
use http_body_util::BodyExt;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use sqlx::postgres::PgArguments;
use sqlx::{Arguments, AssertSqlSafe, PgConnection};

use super::*;
use crate::cache_invalidation::{CacheInvalidation, Change};
use crate::controller::metadata_controller::GIST_TYPES;
use crate::metadata_audit::{Audit, AuditType, Sinks};

/// The types Rust writes: no import hook, no deletion handler and no property beyond the kinds in
/// [`Column`]. With each, the properties that are primitives in Java: absent or `null` in the
/// payload they are 0, not missing.
pub const WRITE_TYPES: &[WriteType] = &[
    WriteType::new("constant", &["value"], &["code", "attributeValues"]),
    WriteType::new("indicatorType", &["factor", "number"], &["code"]),
    WriteType::new("indicatorGroup", &[], &["attributeValues"]).members_updated(),
    WriteType::new("dataElementGroup", &[], &[]).members_updated(),
    WriteType::new("validationRuleGroup", &[], &["code", "attributeValues"]).members_updated(),
    WriteType::new("predictorGroup", &[], &["code", "attributeValues"]).members_updated(),
    WriteType::new("programIndicatorGroup", &[], &["code", "attributeValues"])
        .deleted_with_members(),
    WriteType::new("indicatorGroupSet", &[], &[])
        .false_if_absent(&["compulsory"])
        .positions_from(1)
        .deleted_with_members(),
    WriteType::new("dataElementGroupSet", &["dataDimension"], &[])
        .true_if_absent(&["dataDimension"])
        .false_if_absent(&["compulsory"])
        .positions_from(1)
        .members_replaced()
        .deleted_with_members(),
    WriteType::new("optionGroup", &[], &[]).deleted_with_members(),
    WriteType::new("optionGroupSet", &["dataDimension"], &[])
        .true_if_absent(&["dataDimension"])
        .positions_from(1)
        .unique_members()
        .deleted_with_members(),
    WriteType::new("categoryOptionGroup", &[], &[]).deleted_with_members(),
    WriteType::new("categoryOptionGroupSet", &["dataDimension"], &[])
        .true_if_absent(&["dataDimension"])
        .positions_from(1)
        .members_replaced()
        .deleted_with_members(),
    WriteType::new("organisationUnitGroup", &[], &["code", "attributeValues"]),
    WriteType::new(
        "organisationUnitGroupSet",
        &[
            "compulsory",
            "dataDimension",
            "includeSubhierarchyInAnalytics",
        ],
        &["code", "attributeValues"],
    )
    .true_if_absent(&["dataDimension"])
    .never_deleted(),
    WriteType::new("indicator", &["annualized"], &["code", "attributeValues"])
        .positions_from(0)
        .references_loaded()
        .never_deleted(),
    WriteType::new(PROGRAM_INDICATOR, &[], &["code", "attributeValues"])
        .text_if_absent(&[("analyticsType", "EVENT")])
        .positions_from(0)
        .references_loaded()
        .never_deleted(),
    WriteType::new(PREDICTOR, &[], &["code", "attributeValues"])
        .references_loaded()
        .never_deleted(),
    WriteType::new(
        VALIDATION_RULE,
        &["skipFormValidation"],
        &["code", "attributeValues"],
    )
    .text_if_absent(&[("importance", "MEDIUM")])
    .never_deleted(),
    WriteType::new("categoryOption", &[], &["attributeValues"])
        .style_not_audited()
        .never_deleted(),
    WriteType::new(
        "dataElement",
        &["zeroIsSignificant"],
        &["code", "optionSet", "attributeValues"],
    )
    .positions_from(0)
    .only_empty(&["fieldMask", "valueTypeOptions", "aggregationLevels"])
    .style_not_audited()
    .never_deleted(),
    WriteType::new("dataEntryForm", &["format"], &["code", "attributeValues"])
        .deleted_with_members(),
    WriteType::new(REPORT, &[], &["code"])
        .text_if_absent(&[("cacheStrategy", "RESPECT_SYSTEM_SETTING")])
        .deleted_with_members(),
    WriteType::new(PROGRAM_RULE, &[], &["code", "attributeValues"])
        .references_loaded()
        .never_deleted(),
    WriteType::new(
        SECTION,
        &[
            "sortOrder",
            "showRowTotals",
            "showColumnTotals",
            "disableDataElementAutoGroup",
        ],
        &["attributeValues"],
    )
    .positions_from(1)
    .only_empty(&["greyedField"])
    .deleted_with_members(),
    // a deletion takes it out of every object's sharing
    WriteType::new(USER_GROUP, &[], &["code", "attributeValues"]).never_deleted(),
    // Java says it has deleted one, but its stage saves it again
    WriteType::new("programStageSection", &[], &["code", "attributeValues"])
        .positions_from(1)
        .references_loaded()
        .never_deleted(),
    WriteType::new("programSection", &[], &["code", "attributeValues"])
        .positions_from(1)
        .references_loaded()
        .deleted_with_members(),
    WriteType::new(
        "validationNotificationTemplate",
        &[],
        &["code", "attributeValues"],
    )
    .text_if_absent(&[("sendStrategy", "COLLECTIVE_SUMMARY")])
    .deleted_with_members(),
    WriteType::new(
        TRACKED_ENTITY_ATTRIBUTE,
        &["minCharactersToSearch"],
        &["code", "attributeValues"],
    )
    .false_if_absent(&[
        "inherit",
        "displayOnVisitSchedule",
        "displayInListNoProgram",
        "unique",
        "generated",
        "orgunitScope",
        "skipSynchronization",
        "trigramIndexable",
        "skipAnalytics",
    ])
    .positions_from(0)
    .only_empty(&["fieldMask"])
    .never_deleted(),
    WriteType::new(
        TRACKED_ENTITY_TYPE,
        &[
            "minAttributesRequiredToSearch",
            "maxTeiCountToReturn",
            "allowAuditLog",
            "enableChangeLog",
        ],
        &["code", "attributeValues"],
    )
    .text_if_absent(&[("featureType", "NONE")])
    .number_if_absent(&[("minAttributesRequiredToSearch", 1)])
    .deleted_with_members(),
    WriteType::new(
        RELATIONSHIP_TYPE,
        &["bidirectional", "referral"],
        &["code", "attributeValues"],
    )
    .never_deleted(),
    WriteType::new(DATA_SET_NOTIFICATION, &[], &["code"])
        .text_if_absent(&[("sendStrategy", "SINGLE_NOTIFICATION")])
        .number_if_absent(&[("relativeScheduledDays", 0)])
        .deleted_with_members(),
    WriteType::new(ORGANISATION_UNIT, &[], &["code", "attributeValues"])
        .only_empty(&["image"])
        .references_loaded()
        .never_deleted(),
    WriteType::new(PROGRAM_RULE_ACTION, &[], &["code", "attributeValues"])
        .text_if_absent(&[(EVALUATION_TIME, "ALWAYS")])
        .references_loaded()
        .deleted_with_members(),
    WriteType::new(
        PROGRAM_RULE_VARIABLE,
        &["useCodeForOptionSet"],
        &["code", "attributeValues"],
    )
    .text_if_absent(&[("valueType", "TEXT")])
    .references_loaded()
    .deleted_with_members(),
    WriteType::new(DATA_APPROVAL_WORKFLOW, &[], &[])
        .owner_replaced()
        .never_deleted(),
    WriteType::new(DOCUMENT, &["external"], &["code", "attributeValues"])
        .false_if_absent(&["attachment"])
        .deleted_with_members(),
    WriteType::new(SQL_VIEW, &[], &["code", "attributeValues"])
        .text_if_absent(&[
            ("type", "VIEW"),
            ("cacheStrategy", "RESPECT_SYSTEM_SETTING"),
        ])
        .never_deleted(),
    WriteType::new(EXTERNAL_MAP_LAYER, &[], &["code"]),
    WriteType::new("organisationUnitLevel", &["level"], &["code"]).never_deleted(),
    WriteType::new(LEGEND_SET, &[], &[])
        .owner_replaced()
        .never_deleted(),
    WriteType::new(CATEGORY, &["dataDimension"], &[])
        .true_if_absent(&["dataDimension"])
        .positions_from(1)
        .never_deleted(),
    WriteType::new(CATEGORY_COMBO_TYPE, &["skipTotal"], &[])
        .positions_from(1)
        .never_deleted(),
    WriteType::new(OPTION, &[], &["code", "attributeValues"])
        .created_updatable()
        .style_not_audited()
        .never_deleted(),
    WriteType::new(
        DATA_SET,
        &[
            "mobile",
            "version",
            "expiryDays",
            "timelyDays",
            "notifyCompletingUser",
            "openFuturePeriods",
            "openPeriodsAfterCoEndDate",
            "fieldCombinationRequired",
            "validCompleteOnly",
            "noValueRequiresComment",
            "skipOffline",
            "dataElementDecoration",
            "renderAsTabs",
            "renderHorizontally",
            "compulsoryFieldsCompleteOnly",
        ],
        &["attributeValues"],
    )
    .positions_from(0)
    .only_empty(&["dataInputPeriods", "compulsoryDataElementOperand"])
    .style_not_audited()
    .never_deleted(),
    // a deletion also changes what shows its events
    WriteType::new(
        PROGRAM_STAGE,
        &["minDaysFromStart", "repeatable", "referral"],
        &["code", "attributeValues"],
    )
    .flag_if_absent(&[
        ("autoGenerateEvent", true),
        ("displayGenerateEventBox", true),
        ("blockEntryForm", false),
        ("preGenerateUID", false),
        ("remindCompleted", false),
        ("generatedByEnrollmentDate", false),
        ("allowGenerateNextVisit", false),
        ("openAfterEnrollment", false),
        ("hideDueDate", false),
        ("enableUserAssignment", false),
    ])
    .text_if_absent(&[("validationStrategy", "ON_COMPLETE")])
    .references_loaded()
    .never_deleted(),
    WriteType::new(
        PROGRAM,
        &[
            "version",
            "skipOffline",
            "expiryDays",
            "completeEventsExpiryDays",
            "openDaysAfterCoEndDate",
            "minAttributesRequiredToSearch",
            "maxTeiCountToReturn",
            "enableChangeLog",
        ],
        &[],
    )
    .number_if_absent(&[("minAttributesRequiredToSearch", 1)])
    .flag_if_absent(&[
        ("displayIncidentDate", true),
        ("ignoreOverdueEvents", false),
        ("onlyEnrollOnce", false),
        ("selectEnrollmentDatesInFuture", false),
        ("selectIncidentDatesInFuture", false),
        ("displayFrontPageList", false),
        ("useFirstStageDuringRegistration", false),
    ])
    .text_if_absent(&[("accessLevel", "OPEN")])
    .only_empty(&["categoryMappings"])
    .style_not_audited()
    .never_deleted(),
    WriteType::new(EXPRESSION_ITEM, &[], &["code", "attributeValues"])
        .flag_if_absent(&[("slidingWindow", false)])
        .text_if_absent(&[("missingValueStrategy", "SKIP_IF_ALL_VALUES_MISSING")]),
    WriteType::new(EVENT_FILTER, &[], &[]),
    WriteType::new(ENTITY_FILTER, &["sortOrder"], &["code", "attributeValues"]).references_loaded(),
    WriteType::new(WORKING_LIST, &[], &["code", "attributeValues"]).references_loaded(),
    WriteType::new(USER_ROLE, &[], &["code", "attributeValues"]),
    WriteType::new(DASHBOARD, &["restrictFilters"], &[])
        .positions_from(0)
        .deleted_with_members(),
    WriteType::new(APPROVAL_LEVEL, &["level", "orgUnitLevel"], &[]).owner_replaced(),
    WriteType::new(OPTION_SET, &["version"], &["attributeValues"])
        .positions_from(0)
        .never_deleted(),
];

/// Of what lists its parts in an order or with more of its own: the part's type, the part's
/// reference to it, its class and that list, which Java may have in its cache.
const PARENT_LISTS: &[(&str, &str, &str, &str)] = &[
    (
        SECTION,
        "dataSet",
        "org.hisp.dhis.dataset.DataSet",
        "sections",
    ),
    (
        "programStageSection",
        PROGRAM_STAGE,
        PROGRAM_STAGE_CLASS,
        "programStageSections",
    ),
    (PROGRAM_STAGE, PROGRAM, PROGRAM_CLASS, PROGRAM_STAGES),
    (
        "programSection",
        "program",
        PROGRAM_CLASS,
        "programSections",
    ),
    (
        DATA_SET,
        "workflow",
        "org.hisp.dhis.dataapproval.DataApprovalWorkflow",
        "dataSets",
    ),
];

const DATA_SET: &str = "dataSet";
/// Of a data set, written with it: see [`SetElement`].
const SET_ELEMENTS: &str = "dataSetElements";
const SET_ELEMENT_CLASS: &str = "org.hisp.dhis.dataset.DataSetElement";
const DATA_ELEMENT_CLASS: &str = "org.hisp.dhis.dataelement.DataElement";

const EVENT_FILTER: &str = "eventFilter";
const ENTITY_FILTER: &str = "trackedEntityInstanceFilter";
const WORKING_LIST: &str = "programStageWorkingList";
const EXPRESSION_ITEM: &str = "expressionDimensionItem";
const PROGRAM: &str = "program";
/// Of a program, written with it: see [`ProgramAttribute`]. In Java and in the API.
const PROGRAM_ATTRIBUTES: &str = "programAttributes";
const PROGRAM_ATTRIBUTES_NAME: &str = "programTrackedEntityAttributes";
const PROGRAM_ATTRIBUTE_CLASS: &str = "org.hisp.dhis.program.ProgramTrackedEntityAttribute";
const PROGRAM_STAGES: &str = "programStages";
const PROGRAM_STAGE: &str = "programStage";
const PROGRAM_STAGE_CLASS: &str = "org.hisp.dhis.program.ProgramStage";
/// Of a program stage, written with it: see [`StageElement`].
const STAGE_ELEMENTS: &str = "programStageDataElements";
const STAGE_ELEMENT_CLASS: &str = "org.hisp.dhis.program.ProgramStageDataElement";

/// Of a data set. It does not extend `BaseIdentifiableObject`.
const SECTION: &str = "section";
const SECTION_CLASS: &str = "org.hisp.dhis.dataset.Section";
const USER: &str = "user";
const USER_GROUP: &str = "userGroup";
const USER_ROLE: &str = "userRole";
const DASHBOARD: &str = "dashboard";
const APPROVAL_LEVEL: &str = "dataApprovalLevel";
const DASHBOARD_ITEM_CLASS: &str = "org.hisp.dhis.dashboard.DashboardItem";
/// Of a dashboard item: what it can show, by class, each with its column.
const ITEM_OBJECTS: [(&str, &str, &str); 5] = [
    (
        "visualization",
        "org.hisp.dhis.visualization.Visualization",
        "visualizationid",
    ),
    (
        "eventVisualization",
        "org.hisp.dhis.eventvisualization.EventVisualization",
        "eventvisualizationid",
    ),
    (
        "eventChart",
        "org.hisp.dhis.eventchart.EventChart",
        "eventchartid",
    ),
    ("map", "org.hisp.dhis.mapping.Map", "mapid"),
    (
        "eventReport",
        "org.hisp.dhis.eventreport.EventReport",
        "eventreport",
    ),
];
/// The lists of links it can have instead, with the table and the column.
const ITEM_LISTS: [(&str, &str, &str, &str); 3] = [
    (
        "users",
        "org.hisp.dhis.user.User",
        "dashboarditem_users",
        "userid",
    ),
    (
        "reports",
        "org.hisp.dhis.report.Report",
        "dashboarditem_reports",
        "reportid",
    ),
    (
        "resources",
        "org.hisp.dhis.document.Document",
        "dashboarditem_resources",
        "resourceid",
    ),
];
/// `DashboardCheck#LAYOUT_COLUMN_LIMIT`
const LAYOUT_COLUMNS: usize = 60;
/// Of a user role: the sets of texts, each with its table and column.
const ROLE_TEXTS: [(&str, &str, &str); 2] = [
    ("authorities", "userroleauthorities", "authority"),
    ("restrictions", "userrolerestrictions", "restriction"),
];
const ACCESS_CONTROL_PATH: &str = "/api/sharing";
const PROGRAM_INDICATOR: &str = "programIndicator";
/// Of a program indicator, written with it: see [`Boundary`].
const BOUNDARIES: &str = "analyticsPeriodBoundaries";
const BOUNDARY_CLASS: &str = "org.hisp.dhis.program.AnalyticsPeriodBoundary";
const TRACKED_ENTITY_TYPE: &str = "trackedEntityType";
/// Of a tracked entity type, written with it: see [`TypeAttribute`].
const TYPE_ATTRIBUTES: &str = "trackedEntityTypeAttributes";
const TYPE_ATTRIBUTE_CLASS: &str = "org.hisp.dhis.trackedentity.TrackedEntityTypeAttribute";
const RELATIONSHIP_TYPE: &str = "relationshipType";
const CONSTRAINT_CLASS: &str = "org.hisp.dhis.relationship.RelationshipConstraint";
const DATA_SET_NOTIFICATION: &str = "dataSetNotificationTemplate";
/// Of a notification template, in a table of their own.
const CHANNELS: &str = "deliveryChannels";
const PROGRAM_CLASS: &str = "org.hisp.dhis.program.Program";
/// Of an organisation unit: the database computes it, and the level from it, but Java audits both.
const UNIT_PATH: &str = "path";
const VERSION_CLASS: &str = "org.hisp.dhis.version.Version";
const ORGANISATION_UNIT: &str = "organisationUnit";
const ORGANISATION_UNIT_CLASS: &str = "org.hisp.dhis.organisationunit.OrganisationUnit";
const PROGRAM_RULE_ACTION: &str = "programRuleAction";
const PROGRAM_RULE_CLASS: &str = "org.hisp.dhis.programrule.ProgramRule";
/// Of a program rule action.
const ENVIRONMENTS: &str = "programRuleActionEvaluationEnvironments";
const EVALUATION_TIME: &str = "programRuleActionEvaluationTime";
const ALL_ENVIRONMENTS: [&str; 2] = ["ANDROID", "WEB"];
const PROGRAM_RULE: &str = "programRule";
const PROGRAM_RULE_VARIABLE: &str = "programRuleVariable";
const DATA_APPROVAL_WORKFLOW: &str = "dataApprovalWorkflow";
const DOCUMENT: &str = "document";
const DATA_ELEMENT: &str = "dataElement";
const TRACKED_ENTITY_ATTRIBUTE: &str = "trackedEntityAttribute";
/// Those of `QueryOperator` that an attribute can block, in Java's order.
const BLOCKABLE_OPERATORS: [&str; 10] = [
    "LIKE", "SW", "EW", "IEQ", "NE", "NEQ", "NIEQ", "NLIKE", "ILIKE", "NILIKE",
];
/// `QueryOperator#getTrackerOperators`
const TRACKER_OPERATORS: [&str; 11] = [
    "EQ", "GT", "GE", "LT", "LE", "LIKE", "IN", "SW", "EW", "NULL", "NNULL",
];
const BLOCKED_OPERATORS: &str = "blockedSearchOperators";
const PREDICTOR: &str = "predictor";
const VALIDATION_RULE: &str = "validationRule";
/// Of a validation rule: numbers, in a table of their own.
const LEVELS: &str = "organisationUnitLevels";
const ATTRIBUTE_OF_ENTITY_CLASS: &str = "org.hisp.dhis.trackedentity.TrackedEntityAttribute";
const EXPRESSION_CLASS: &str = "org.hisp.dhis.expression.Expression";
const PERIOD_TYPE_CLASS: &str = "org.hisp.dhis.period.PeriodType";
const REPORT: &str = "report";
/// Of a report, stored but neither audited nor a property Java lists: `Report#rawPeriods`.
const RELATIVE_PERIODS_NAME: &str = "relativePeriods";
/// `ReportParamsUserType`: the columns of `reportingPeriod` and `organisationUnit`.
const REPORT_PARAMS: [(&str, &str); 2] = [
    ("reportingPeriod", "paramreportingmonth"),
    ("organisationUnit", "paramorganisationunit"),
];
const SQL_VIEW: &str = "sqlView";
const EXTERNAL_MAP_LAYER: &str = "externalMapLayer";
const LEGEND_SET: &str = "legendSet";
const CATEGORY: &str = "category";
const CATEGORY_COMBO_TYPE: &str = "categoryCombo";
const OPTION: &str = "option";
const OPTION_SET: &str = "optionSet";

#[derive(Debug)]
pub struct WriteType {
    singular: &'static str,
    primitives: &'static [&'static str],
    /// Those of them that start as `true`.
    true_if_absent: &'static [&'static str],
    /// `Boolean`s that start as `false`. `null` is stored, but read as `false`: Java's to handle.
    false_if_absent: &'static [&'static str],
    /// `Boolean`s that start with a value, and can be `null`.
    flag_if_absent: &'static [(&'static str, bool)],
    /// Constants the class starts with, unless the payload names the property.
    text_if_absent: &'static [(&'static str, &'static str)],
    number_if_absent: &'static [(&'static str, i32)],
    /// `@ListIndexBase`: the position of a list's first element. From any other Java cannot load
    /// the list.
    first_position: Option<i32>,
    /// An element can be in one list only. Hibernate writes the positions one by one, so that the
    /// constraint can refuse a new order.
    unique_members: bool,
    /// A setter of the class puts a new collection in the place of the loaded one (`setItems`), so
    /// that every update is one of the collection.
    members_replaced: bool,
    /// The fields with `@AuditAttribute`, besides `uid`.
    audit_attributes: &'static [&'static str],
    /// Java has the single references loaded whenever it has the object.
    references_loaded: bool,
    /// Java leaves the style out of the audits of creations and updates.
    style_not_audited: bool,
    /// The constructor sets `created`, and the column is updatable: replacing an object sets it anew.
    created_updatable: bool,
    /// `setOwner` does nothing, so that an update does not keep the owner.
    owner_replaced: bool,
    /// Properties that Rust does not write: an object that has one is Java's.
    only_empty: &'static [&'static str],
    /// No `DeletionHandler` updates the members when an object is deleted.
    deleted_with_members: bool,
    /// A deletion handler of Java's updates each member when the object goes.
    members_updated: bool,
    /// A `DeletionHandler` changes what no foreign key shows (`OrgUnitProfileDeletionHandler`).
    never_deleted: bool,
}

impl WriteType {
    const fn new(
        singular: &'static str,
        primitives: &'static [&'static str],
        audit_attributes: &'static [&'static str],
    ) -> Self {
        Self {
            singular,
            primitives,
            true_if_absent: &[],
            false_if_absent: &[],
            flag_if_absent: &[],
            text_if_absent: &[],
            number_if_absent: &[],
            first_position: None,
            unique_members: false,
            members_replaced: false,
            audit_attributes,
            references_loaded: false,
            style_not_audited: false,
            created_updatable: false,
            owner_replaced: false,
            only_empty: &[],
            deleted_with_members: false,
            members_updated: false,
            never_deleted: false,
        }
    }

    const fn true_if_absent(mut self, properties: &'static [&'static str]) -> Self {
        self.true_if_absent = properties;
        self
    }

    const fn text_if_absent(mut self, properties: &'static [(&'static str, &'static str)]) -> Self {
        self.text_if_absent = properties;
        self
    }

    const fn false_if_absent(mut self, properties: &'static [&'static str]) -> Self {
        self.false_if_absent = properties;
        self
    }

    const fn flag_if_absent(mut self, properties: &'static [(&'static str, bool)]) -> Self {
        self.flag_if_absent = properties;
        self
    }

    const fn positions_from(mut self, first: i32) -> Self {
        self.first_position = Some(first);
        self
    }

    const fn unique_members(mut self) -> Self {
        self.unique_members = true;
        self
    }

    const fn members_replaced(mut self) -> Self {
        self.members_replaced = true;
        self
    }

    const fn references_loaded(mut self) -> Self {
        self.references_loaded = true;
        self
    }

    const fn number_if_absent(mut self, properties: &'static [(&'static str, i32)]) -> Self {
        self.number_if_absent = properties;
        self
    }

    const fn style_not_audited(mut self) -> Self {
        self.style_not_audited = true;
        self
    }

    const fn owner_replaced(mut self) -> Self {
        self.owner_replaced = true;
        self
    }

    const fn created_updatable(mut self) -> Self {
        self.created_updatable = true;
        self
    }

    const fn only_empty(mut self, properties: &'static [&'static str]) -> Self {
        self.only_empty = properties;
        self
    }

    const fn deleted_with_members(mut self) -> Self {
        self.deleted_with_members = true;
        self
    }

    const fn members_updated(mut self) -> Self {
        self.members_updated = true;
        self
    }

    const fn never_deleted(mut self) -> Self {
        self.never_deleted = true;
        self
    }

    fn of(schema: &RegisteredSchema) -> Option<&'static Self> {
        WRITE_TYPES.iter().find(|t| t.singular == schema.singular)
    }
}

/// What a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    Create,
    Replace,
    Patch,
    Delete,
    Sharing,
    /// `/api/sharing`
    AccessControl,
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
    let mut r = Router::new().route(
        ACCESS_CONTROL_PATH,
        post(handle_access_control).put(handle_access_control),
    );
    for WriteType { singular, .. } in WRITE_TYPES {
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
        let on_items = |change: ReadItems| {
            move |state: State<Arc<AppState>>,
                  user: Authenticated,
                  Path((uid, property)): Path<(String, String)>,
                  req: Request| async move {
                handle_items(state, user, schema, (uid, property), req, Ok(change)).await
            }
        };
        let on_item = |change: fn(String) -> ItemChange| {
            move |state: State<Arc<AppState>>,
                  user: Authenticated,
                  Path((uid, property, item)): Path<(String, String, String)>,
                  req: Request| async move {
                handle_items(state, user, schema, (uid, property), req, Err(change(item))).await
            }
        };
        r = r
            .route(
                &format!("/api{endpoint}/{{uid}}/{{property}}"),
                post(on_items(merged_items))
                    .put(on_items(replaced_items))
                    .delete(on_items(deleted_items)),
            )
            .route(
                &format!("/api{endpoint}/{{uid}}/{{property}}/{{item}}"),
                post(on_item(|item| ItemChange::Merge {
                    additions: vec![item],
                    deletions: vec![],
                }))
                .delete(on_item(|item| ItemChange::Merge {
                    additions: vec![],
                    deletions: vec![item],
                })),
            );
    }
    r
}

/// Paths only this module serves, for which the gateway must know the session's user as it does
/// for the object itself: `{uid}/sharing`, `{uid}/translations`, `{uid}/{property}` and `{uid}/{property}/{item}`.
pub fn is_write_path(normalized_path: &str) -> bool {
    if normalized_path == ACCESS_CONTROL_PATH || is_path_of_type_java_reads(normalized_path) {
        return true;
    }
    let Some((parent, last)) = normalized_path.rsplit_once('/') else {
        return false;
    };
    last != "gist"
        && (is_object_path(parent)
            || is_valid_uid(last)
                && parent
                    .rsplit_once('/')
                    .is_some_and(|(o, _)| is_object_path(o)))
}

/// Of a type that Rust writes but does not read: no other module asks for the user there.
fn is_path_of_type_java_reads(normalized_path: &str) -> bool {
    (WRITE_TYPES.iter())
        .filter(|t| !GIST_TYPES.contains(&t.singular))
        .filter_map(|t| registered::by_singular(t.singular))
        .any(|schema| {
            (normalized_path.strip_prefix("/api"))
                .and_then(|p| p.strip_prefix(schema.controller_path().as_str()))
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
}

/// What a request to one of the collection endpoints asks for.
#[derive(Debug, PartialEq)]
enum ItemChange {
    /// The deletions come first.
    Merge {
        additions: Vec<String>,
        deletions: Vec<String>,
    },
    Replace(Vec<String>),
}

/// Reads a change from a body.
type ReadItems = fn(&[u8]) -> Result<ItemChange, NotPorted>;

/// `IdentifiableObjects`: the additions have two names.
fn items(body: &[u8]) -> Result<(Vec<String>, Vec<String>), NotPorted> {
    let (mut additions, mut deletions) = (None, None);
    for (name, value) in members(body)?.0 {
        let list = match name.as_str() {
            "additions" | "identifiableObjects" => &mut additions,
            "deletions" => &mut deletions,
            _ => return Err(NotPorted("payload: items")),
        };
        if list.replace(references(&value)?).is_some() {
            return Err(NotPorted("payload: items"));
        }
    }
    Ok((additions.unwrap_or_default(), deletions.unwrap_or_default()))
}

/// `addCollectionItemsJson`
fn merged_items(body: &[u8]) -> Result<ItemChange, NotPorted> {
    let (additions, deletions) = items(body)?;
    Ok(ItemChange::Merge {
        additions,
        deletions,
    })
}

/// `replaceCollectionItemsJson`, which does not look at the deletions.
fn replaced_items(body: &[u8]) -> Result<ItemChange, NotPorted> {
    Ok(ItemChange::Replace(items(body)?.0))
}

/// `deleteCollectionItemsJson`, which takes out the additions.
fn deleted_items(body: &[u8]) -> Result<ItemChange, NotPorted> {
    Ok(ItemChange::Merge {
        additions: vec![],
        deletions: items(body)?.0,
    })
}

/// `Stats`
#[derive(Debug, Default, PartialEq)]
struct ItemStats {
    updated: usize,
    deleted: usize,
    ignored: usize,
}

impl ItemChange {
    /// `DefaultCollectionService`: the elements afterwards, and what was done.
    fn apply(
        self,
        mut items: Vec<String>,
        list: bool,
    ) -> Result<(Vec<String>, ItemStats), NotPorted> {
        let (additions, deletions) = match self {
            ItemChange::Merge {
                additions,
                deletions,
            } => (additions, deletions),
            ItemChange::Replace(new) => {
                let gone = items.iter().filter(|i| !new.contains(i)).cloned().collect();
                let added = new.into_iter().filter(|i| !items.contains(i)).collect();
                (added, gone)
            }
        };
        // in the order the database returns them
        if list && additions.len() > 1 {
            return Err(NotPorted("list order of several additions"));
        }
        let mut stats = ItemStats::default();
        for uid in deletions {
            match items.iter().position(|i| *i == uid) {
                Some(i) => {
                    items.remove(i);
                    stats.deleted += 1;
                }
                None => stats.ignored += 1,
            }
        }
        for uid in additions {
            if items.contains(&uid) {
                stats.ignored += 1;
            } else {
                items.push(uid);
                stats.updated += 1;
            }
        }
        Ok((items, stats))
    }

    fn uids(&self) -> Vec<String> {
        match self {
            ItemChange::Merge {
                additions,
                deletions,
            } => [&additions[..], &deletions[..]].concat(),
            ItemChange::Replace(new) => new.clone(),
        }
    }
}

/// The column of a property that is written as it stands in the payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    Text,
    Double,
    Int,
    Bool,
    /// The name of a constant.
    Enum,
    /// A constant as a serialized Java object.
    SerializedEnum,
    /// Another object, by uid in the payload and by id in the column.
    Reference,
    /// Only written when it is empty.
    Geometry,
    /// `ObjectStyle`
    Style,
    /// A day.
    Date,
    /// [`REPORT_PARAMS`]
    ReportParams,
    /// A set of texts, only written when it is empty.
    EmptySet,
    /// A list or set of texts, as a JSON array.
    Texts,
    /// A set of constants, as a JSON array (`evaluationEnvironments`).
    Constants,
    /// A row of `expression` that belongs to the object. Each update writes a new one.
    Expression,
    /// A `RelationshipConstraint` in a row of its own, as an expression.
    Constraint,
    /// By name in the payload and by id in the column.
    PeriodType,
    /// `DeviceRenderTypeMap`: how each device shows a section.
    RenderTypes,
    /// A set of [`BLOCKABLE_OPERATORS`], as a JSON array.
    Operators,
    /// A text that is JSON (`jbPlainString`).
    JsonText,
    /// Saved search criteria.
    Criteria(Criteria),
}

impl Column {
    /// What a primitive is when nothing is said about it.
    fn zero(self) -> Stored {
        match self {
            Column::Text
            | Column::Enum
            | Column::SerializedEnum
            | Column::Geometry
            | Column::Style
            | Column::ReportParams
            | Column::EmptySet
            | Column::Texts
            | Column::Constants
            | Column::Expression
            | Column::Constraint
            | Column::PeriodType
            | Column::RenderTypes
            | Column::Operators
            | Column::JsonText
            | Column::Criteria(_)
            | Column::Date => Stored::Text(None),
            Column::Reference => Stored::Reference(None),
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
    /// For a [`Column::Reference`].
    reference: Option<Referenced>,
}

impl Field {
    /// A part of the object that is written anew with every update.
    fn has_own_row(&self) -> bool {
        matches!(self.kind, Column::Expression | Column::Constraint)
    }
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
    // of a legend set
    "translations",
    "attributeValues",
];

const OPTION_SET_CLASS: &str = "org.hisp.dhis.option.OptionSet";

const CATEGORY_COMBO: &str = "org.hisp.dhis.category.CategoryCombo";

const CATEGORY_OPTION: &str = "org.hisp.dhis.category.CategoryOption";
const CATEGORY_OPTION_COMBO: &str = "org.hisp.dhis.category.CategoryOptionCombo";

/// A type that is referred to.
#[derive(Debug, Clone, Copy)]
struct Referenced {
    schema: &'static RegisteredSchema,
    entity: &'static Entity,
    table: &'static str,
    id: &'static str,
    uid: &'static str,
}

impl Referenced {
    fn of(klass: &str) -> Option<Self> {
        let entity = hibernate::entity(klass).filter(|e| e.is_plain_class())?;
        Some(Self {
            schema: registered::by_klass(klass)?,
            entity,
            table: entity.table.as_deref()?,
            id: &entity.id.as_ref()?.column,
            uid: entity.properties.get("uid")?.column.as_deref()?,
        })
    }
}

/// The one collection of references an object of the type owns (the members of a group), in a join
/// table.
#[derive(Debug)]
struct Collection {
    /// The member of the payload.
    name: &'static str,
    /// The Java field: the collection's role and its name in audits.
    field: &'static str,
    table: &'static str,
    key_column: &'static str,
    element_column: &'static str,
    /// The position, for a list.
    index_column: Option<&'static str>,
    element: Referenced,
    /// There is no join table: the elements refer to the object themselves (the options of a set).
    by_reference: bool,
    /// The elements are written with the object (the legends of a set), see [`Legend`].
    embedded: bool,
    /// The field of the element that is the other side of this collection.
    inverse: Option<&'static str>,
}

impl Collection {
    fn of(
        schema: &RegisteredSchema,
        p: &'static Property,
        mapped: &'static hibernate::MappedProperty,
    ) -> Option<Self> {
        let klass = mapped.element_class.as_deref()?;
        let field = p.field_name.as_deref()?;
        let element = Referenced::of(klass)?;
        if klass == DASHBOARD_ITEM_CLASS {
            return Some(Self {
                name: p.collection_name.as_deref()?,
                field,
                table: mapped.table.as_deref()?,
                key_column: mapped.key_column.as_deref()?,
                element_column: mapped.element_column.as_deref()?,
                index_column: mapped.index_column.as_deref(),
                element,
                by_reference: false,
                embedded: true,
                inverse: None,
            });
        }
        if mapped.table.is_none() && p.embedded_object {
            return (klass == "org.hisp.dhis.legend.Legend").then_some(Self {
                name: p.collection_name.as_deref()?,
                field,
                table: element.table,
                key_column: mapped.key_column.as_deref()?,
                element_column: element.id,
                index_column: None,
                element,
                by_reference: true,
                embedded: true,
                inverse: None,
            });
        }
        if mapped.table.is_none() {
            // the actions of a program rule are in no order
            let position = match mapped.order_by.as_deref() {
                // a program does not number its stages and sections
                Some(_) if schema.singular == PROGRAM => None,
                Some(order) => {
                    let order = order.split([' ', ',']).next()?;
                    Some(element.entity.properties.get(order)?.column.as_deref()?)
                }
                None if [PROGRAM_RULE, PROGRAM_STAGE, PROGRAM].contains(&&*schema.singular) => None,
                None => return None,
            };
            return Some(Self {
                name: p.collection_name.as_deref()?,
                field,
                table: element.table,
                key_column: mapped.key_column.as_deref()?,
                element_column: element.id,
                index_column: position,
                element,
                by_reference: true,
                embedded: false,
                inverse: None,
            });
        }
        let table = mapped.table.as_deref()?;
        let is_inverse = |m: &hibernate::MappedProperty| {
            m.inverse
                && m.element_class.as_deref() == Some(&schema.klass)
                && (m.mapped_by.as_deref() == Some(field) || m.table.as_deref() == Some(table))
        };
        Some(Self {
            name: p.collection_name.as_deref()?,
            field,
            table,
            key_column: mapped.key_column.as_deref()?,
            element_column: mapped.element_column.as_deref()?,
            index_column: mapped.index_column.as_deref(),
            element,
            by_reference: false,
            embedded: false,
            inverse: (element.entity.properties.iter())
                .find(|(_, m)| is_inverse(m))
                .map(|(name, _)| name.as_str()),
        })
    }
}

struct Target {
    write_type: &'static WriteType,
    schema: &'static RegisteredSchema,
    entity: &'static Entity,
    table: &'static str,
    id_column: &'static str,
    fields: Vec<Field>,
    collection: Option<Collection>,
    /// Those after the first, in join tables too.
    more_collections: Vec<Collection>,
    /// Whether it has collections the other side stores. A patch resets them, which Java audits.
    has_inverse: bool,
    /// See [`WriteType::only_empty`].
    only_empty: Vec<(&'static Property, &'static hibernate::MappedProperty)>,
    /// The fields of collections of embedded objects.
    embedded: Vec<&'static str>,
}

impl Target {
    fn of(schema: &'static RegisteredSchema) -> Result<Self, NotPorted> {
        let entity = hibernate::entity(&schema.klass)
            .filter(|e| e.is_plain_class())
            .ok_or(NotPorted("mapping shape"))?;
        let write_type = WriteType::of(schema).ok_or(NotPorted("type"))?;
        let mut fields = Vec::new();
        let mut collection: Option<Collection> = None;
        let mut more_collections = Vec::new();
        let mut has_inverse = false;
        let (mut only_empty, mut embedded) = (Vec::new(), Vec::new());
        for p in schema.properties.iter().filter(|p| p.persisted) {
            if COMMON.contains(&p.name.as_str()) {
                continue;
            }
            let field_name = p.field_name.as_deref().unwrap_or(&p.name);
            // columns the database computes
            if schema.singular == ORGANISATION_UNIT
                && ["path", "hierarchyLevel"].contains(&field_name)
            {
                continue;
            }
            if field_name == BOUNDARIES
                || field_name == TYPE_ATTRIBUTES
                || field_name == SET_ELEMENTS && schema.singular == DATA_SET
                || [STAGE_ELEMENTS, PROGRAM_ATTRIBUTES].contains(&field_name)
                || field_name == LEVELS && schema.singular == VALIDATION_RULE
                || field_name == CHANNELS && schema.singular == DATA_SET_NOTIFICATION
                || schema.singular == USER_ROLE && ROLE_TEXTS.iter().any(|t| t.0 == field_name)
            {
                continue;
            }
            let mapped = entity.properties.get(field_name);
            if write_type.only_empty.contains(&p.name.as_str()) {
                only_empty.push((p, mapped.ok_or(NotPorted("property mapping"))?));
                continue;
            }
            if p.collection && mapped.is_none_or(|m| m.kind != "property") {
                match mapped.ok_or(NotPorted("property mapping"))? {
                    // the other side's to store
                    m if m.inverse => {
                        has_inverse = true;
                        if p.embedded_object {
                            embedded.push(field_name);
                        }
                    }
                    m if collection.is_none() && p.owner && p.min.is_none_or(|min| min <= 0.0) => {
                        let c = Collection::of(schema, p, m);
                        collection = Some(c.ok_or(NotPorted("collection mapping"))?);
                    }
                    m if p.owner && p.min.is_none_or(|min| min <= 0.0) => {
                        // the parts of a program or a stage have to stay as they are
                        let has_parts = [PROGRAM, PROGRAM_STAGE].contains(&&*schema.singular);
                        let joined = |c: &Collection| !c.embedded && (!c.by_reference || has_parts);
                        let c = Collection::of(schema, p, m)
                            .filter(|c| joined(c) && collection.as_ref().is_some_and(joined));
                        more_collections.push(c.ok_or(NotPorted("collection mapping"))?);
                    }
                    _ => return Err(NotPorted("collection mapping")),
                }
                continue;
            }
            let mapped = mapped
                .filter(|m| !m.formula && m.column_table.is_none())
                .ok_or(NotPorted("property mapping"))?;
            let mut reference = None;
            let kind = match p.klass.as_deref() {
                Some(EXPRESSION_CLASS) => Column::Expression,
                Some(CONSTRAINT_CLASS) => Column::Constraint,
                Some(PERIOD_TYPE_CLASS) => Column::PeriodType,
                Some(klass) if mapped.kind == "many-to-one" => {
                    let other = Referenced::of(klass).ok_or(NotPorted("reference mapping"))?;
                    // its other side would be in Java's cache as well
                    let has_other_side = |m: &hibernate::MappedProperty| {
                        m.inverse && m.element_class.as_deref() == Some(&schema.klass)
                    };
                    // that of a program is announced, see `Writer::programs`
                    if ![PROGRAM_CLASS, ORGANISATION_UNIT_CLASS].contains(&klass)
                        && !PARENT_LISTS
                            .iter()
                            .any(|(t, _, parent, _)| *t == schema.singular && *parent == klass)
                        && other.entity.properties.values().any(has_other_side)
                    {
                        return Err(NotPorted("reference with another side"));
                    }
                    reference = Some(other);
                    Column::Reference
                }
                _ if mapped.kind != "property" => return Err(NotPorted("property mapping")),
                Some("java.lang.String")
                    if mapped.hibernate_type.as_deref() == Some("jbPlainString") =>
                {
                    Column::JsonText
                }
                _ if let Some(criteria) =
                    (mapped.hibernate_type.as_deref()).and_then(Criteria::of_type) =>
                {
                    Column::Criteria(criteria)
                }
                Some("java.lang.String") => Column::Text,
                Some("java.lang.Double") => Column::Double,
                Some("java.lang.Integer") => Column::Int,
                Some("java.lang.Boolean") => Column::Bool,
                Some("org.locationtech.jts.geom.Geometry") => Column::Geometry,
                Some("org.hisp.dhis.common.ObjectStyle") => Column::Style,
                _ if mapped.hibernate_type.as_deref() == Some("jbSectionRenderType") => {
                    Column::RenderTypes
                }
                Some("java.util.Date") => Column::Date,
                _ if matches!(mapped.hibernate_type.as_deref(), Some("jbSet" | "jbList")) => {
                    Column::Texts
                }
                Some("java.util.Set") if mapped.hibernate_type.as_deref() == Some("jsbString") => {
                    Column::EmptySet
                }
                Some("java.util.Set") if field_name == BLOCKED_OPERATORS => Column::Operators,
                Some("java.util.Set") if field_name == ENVIRONMENTS => Column::Constants,
                Some("org.hisp.dhis.visualization.ReportingParams") => Column::ReportParams,
                _ if mapped.hibernate_type.as_deref() == Some("enum-string")
                    && p.constants.is_some() =>
                {
                    Column::Enum
                }
                // `@Type` names the enum itself
                _ if mapped.hibernate_type.is_some()
                    && mapped.hibernate_type == p.klass
                    && p.constants.is_some() =>
                {
                    Column::SerializedEnum
                }
                _ => return Err(NotPorted("property type")),
            };
            let simple = p.simple
                || matches!(
                    kind,
                    Column::Reference
                        | Column::Geometry
                        | Column::Style
                        | Column::ReportParams
                        | Column::EmptySet
                        | Column::Texts
                        | Column::Constants
                        | Column::RenderTypes
                        | Column::Operators
                        | Column::Criteria(_)
                        | Column::Expression
                        | Column::Constraint
                        | Column::PeriodType
                );
            let (Some(column), true, true) =
                (mapped.column.as_deref(), p.owner, simple && p.writable)
            else {
                return Err(NotPorted("property mapping"));
            };
            fields.push(Field {
                property: p,
                // in JSON these have the names of the fields, not those of the schema
                name: match field_name {
                    ENVIRONMENTS | EVALUATION_TIME => field_name,
                    _ if matches!(kind, Column::Criteria(_) | Column::Texts) => {
                        p.collection_name.as_deref().unwrap_or(&p.name)
                    }
                    _ => &p.name,
                },
                column,
                kind,
                primitive: write_type.primitives.contains(&p.name.as_str()),
                reference,
            });
        }
        Ok(Self {
            write_type,
            schema,
            entity,
            table: entity.table.as_deref().ok_or(NotPorted("table"))?,
            id_column: &entity.id.as_ref().ok_or(NotPorted("id"))?.column,
            fields,
            collection,
            more_collections,
            has_inverse,
            only_empty,
            embedded,
        })
    }

    /// The uids in the collection of that field.
    fn members_of<'a>(&self, field: &str, payload: &'a Payload) -> &'a [String] {
        match &self.collection {
            Some(c) if c.field == field => &payload.members,
            _ => payload.more_members.get(field).map_or(&[], |m| m),
        }
    }

    fn collections(&self) -> impl Iterator<Item = &Collection> {
        self.collection.iter().chain(&self.more_collections)
    }

    fn column(&self, field: &str) -> Result<&'static str, NotPorted> {
        self.optional_column(field)
            .ok_or(NotPorted("unmapped column"))
    }

    /// Of `sharing`, `createdBy` and `attributeValues`, which not every type has.
    fn optional_column(&self, field: &str) -> Option<&'static str> {
        (self.entity.properties.get(field)).and_then(|m| m.column.as_deref())
    }

    /// Without the package, as `deletedobject` has it.
    fn short_klass(&self) -> &'static str {
        let klass = self.schema.klass.as_str();
        klass.rsplit('.').next().unwrap_or(klass)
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
    /// By uid.
    Reference(Option<String>),
    Json(Value),
    /// The id of a stored [`Column::Expression`].
    Row(i64),
    /// `yyyy-MM-dd`
    Date(String),
}

type MoreMembers = BTreeMap<&'static str, Vec<String>>;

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
    /// The uids in the collection.
    members: Vec<String>,
    /// Those of [`Target::more_collections`], by field.
    more_members: MoreMembers,
    /// Those members, if they are written with the object.
    legends: Vec<Legend>,
    items: Vec<DashboardItem>,
    boundaries: Vec<Boundary>,
    type_attributes: Vec<TypeAttribute>,
    set_elements: Vec<SetElement>,
    stage_elements: Vec<StageElement>,
    program_attributes: Vec<ProgramAttribute>,
    levels: std::collections::BTreeSet<i32>,
    channels: std::collections::BTreeSet<String>,
    /// As [`ROLE_TEXTS`] has them.
    role_texts: [std::collections::BTreeSet<String>; 2],
    attribute_values: AttributeValues,
    /// Whether it has a `user`.
    names_user: bool,
}

impl Payload {
    /// Of the period boundaries, the attributes of a type or program, or the elements of a stage:
    /// no type has two of them. The elements of a
    /// data set have no uids: how Java audits them.
    fn part_uids(&self) -> Vec<String> {
        let attributes = self.type_attributes.iter().map(|a| &a.uid);
        (self.boundaries.iter().map(|b| &b.uid))
            .chain(attributes)
            .chain(self.stage_elements.iter().map(|e| &e.uid))
            .chain(self.program_attributes.iter().map(|a| &a.uid))
            .cloned()
            .chain(self.set_elements.iter().map(SetElement::audit_data))
            .collect()
    }
}

/// A data element of a data set, in a row of its own. Java deletes all of them and writes new ones
/// with every update.
#[derive(Debug, Default, PartialEq)]
struct SetElement {
    data_element: String,
    category_combo: Option<String>,
    /// The data set it names, if it does.
    of: Option<String>,
}

impl SetElement {
    fn read(raw: &RawValue) -> Result<Self, NotPorted> {
        let bad = NotPorted("payload: element of a data set");
        let Members(members) = serde_json::from_str(raw.get()).map_err(|_| bad)?;
        let mut out = Self::default();
        for (name, raw) in &members {
            match name.as_str() {
                "dataElement" => out.data_element = reference(raw)?,
                "categoryCombo" if raw.get() == "null" => out.category_combo = None,
                "categoryCombo" => out.category_combo = Some(reference(raw)?),
                "dataSet" => out.of = Some(reference(raw)?),
                _ => return Err(bad),
            }
        }
        (!out.data_element.is_empty()).then_some(out).ok_or(bad)
    }

    fn read_all(raw: &RawValue) -> Result<Vec<Self>, NotPorted> {
        let bad = NotPorted("payload: element of a data set");
        let items: Vec<Box<RawValue>> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
        items.iter().map(|item| Self::read(item)).collect()
    }

    fn audit_data(&self) -> String {
        let mut data = BTreeMap::from([("dataElement", &self.data_element)]);
        data.extend(self.category_combo.as_ref().map(|c| ("categoryCombo", c)));
        data.extend(self.of.as_ref().map(|set| ("dataSet", set)));
        serde_json::json!(data).to_string()
    }
}

/// A data element of a program stage, in a row of its own. Java deletes all of them and writes new
/// ones with every update.
#[derive(Debug, Default, PartialEq)]
struct StageElement {
    uid: String,
    created: Option<i64>,
    code: Option<String>,
    data_element: String,
    /// The stage it names, if it does.
    of: Option<String>,
    compulsory: bool,
    sort_order: Option<i32>,
    render_type: Option<Value>,
    /// By the names of [`STAGE_ELEMENT_FLAGS`].
    flags: BTreeMap<&'static str, Option<bool>>,
}

/// `Boolean`s that start as `false`, and their columns.
const STAGE_ELEMENT_FLAGS: [(&str, &str); 6] = [
    ("allowProvidedElsewhere", "allowprovidedelsewhere"),
    ("displayInReports", "displayinreports"),
    ("allowFutureDate", "allowfuturedate"),
    ("renderOptionsAsRadio", "renderoptionsasradio"),
    ("skipSynchronization", "skipsynchronization"),
    ("skipAnalytics", "skipanalytics"),
];

impl StageElement {
    fn read(raw: &RawValue) -> Result<Self, NotPorted> {
        let bad = NotPorted("payload: element of a stage");
        let Members(members) = serde_json::from_str(raw.get()).map_err(|_| bad)?;
        let mut out = Self {
            flags: (STAGE_ELEMENT_FLAGS.iter())
                .map(|(name, _)| (*name, Some(false)))
                .collect(),
            ..Self::default()
        };
        for (name, raw) in &members {
            if let Some((name, _)) = STAGE_ELEMENT_FLAGS.iter().find(|(n, _)| n == name) {
                let flag = serde_json::from_str(raw.get()).map_err(|_| bad)?;
                out.flags.insert(name, flag);
                continue;
            }
            match name.as_str() {
                "id" => out.uid = string(raw)?.unwrap_or_default(),
                "created" => out.created = date(raw)?,
                "code" => {
                    out.code = string(raw)?;
                    if (out.code.as_ref()).is_some_and(|c| c.encode_utf16().count() > 50) {
                        return Err(bad);
                    }
                }
                "dataElement" => out.data_element = reference(raw)?,
                PROGRAM_STAGE => out.of = Some(reference(raw)?),
                "compulsory" => {
                    out.compulsory = serde_json::from_str(raw.get()).map_err(|_| bad)?;
                }
                "sortOrder" => {
                    out.sort_order = serde_json::from_str(raw.get()).map_err(|_| bad)?;
                }
                "renderType" if raw.get() == "null" => out.render_type = None,
                "renderType" => out.render_type = Some(value_render_types(raw)?),
                "lastUpdated" => {
                    date(raw)?;
                }
                // what the API shows with it
                "name" | "displayName" | "href" => {
                    string(raw)?;
                }
                "attributeValues" | "translations" | "favorites" if raw.get() == "[]" => {}
                "access" | "sharing" if raw.get().starts_with('{') => {}
                _ => return Err(bad),
            }
        }
        if out.uid.is_empty() {
            out.uid = generate_uid();
        }
        (is_valid_uid(&out.uid) && !out.data_element.is_empty())
            .then_some(out)
            .ok_or(bad)
    }

    fn read_all(raw: &RawValue) -> Result<Vec<Self>, NotPorted> {
        let bad = NotPorted("payload: element of a stage");
        let items: Vec<Box<RawValue>> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
        items.iter().map(|item| Self::read(item)).collect()
    }
}

/// An attribute of a program, written as those of a tracked entity type. What it says of its order
/// does not count.
#[derive(Debug, Default, PartialEq)]
struct ProgramAttribute {
    uid: String,
    created: Option<i64>,
    code: Option<String>,
    attribute: String,
    /// The program it names, if it does.
    of: Option<String>,
    display_in_list: bool,
    mandatory: bool,
    allow_future_date: Option<bool>,
    options_as_radio: Option<bool>,
    searchable: Option<bool>,
    render_type: Option<Value>,
}

impl ProgramAttribute {
    fn read(raw: &RawValue) -> Result<Self, NotPorted> {
        let bad = NotPorted("payload: attribute of a program");
        let Members(members) = serde_json::from_str(raw.get()).map_err(|_| bad)?;
        let flag =
            |raw: &RawValue| serde_json::from_str::<Option<bool>>(raw.get()).map_err(|_| bad);
        let mut out = Self {
            options_as_radio: Some(false),
            searchable: Some(false),
            ..Self::default()
        };
        for (name, raw) in &members {
            match name.as_str() {
                "id" => out.uid = string(raw)?.unwrap_or_default(),
                "created" => out.created = date(raw)?,
                "code" => {
                    out.code = string(raw)?;
                    if (out.code.as_ref()).is_some_and(|c| c.encode_utf16().count() > 50) {
                        return Err(bad);
                    }
                }
                "trackedEntityAttribute" => out.attribute = reference(raw)?,
                PROGRAM => out.of = Some(reference(raw)?),
                "displayInList" => out.display_in_list = flag(raw)?.ok_or(bad)?,
                // `isMandatory` is what Hibernate stores
                "mandatory" => out.mandatory = flag(raw)?.unwrap_or_default(),
                "allowFutureDate" => out.allow_future_date = flag(raw)?,
                "renderOptionsAsRadio" => out.options_as_radio = flag(raw)?,
                "searchable" => out.searchable = flag(raw)?,
                "renderType" if raw.get() == "null" => out.render_type = None,
                "renderType" => out.render_type = Some(value_render_types(raw)?),
                "sortOrder" => {
                    serde_json::from_str::<Option<i32>>(raw.get()).map_err(|_| bad)?;
                }
                "lastUpdated" => {
                    date(raw)?;
                }
                // what the API shows with it, made from the attribute and the program
                "name" | "displayName" | "displayShortName" | "valueType" | "href" => {
                    string(raw)?;
                }
                "attributeValues" | "translations" | "favorites" if raw.get() == "[]" => {}
                "access" | "sharing" if raw.get().starts_with('{') => {}
                _ => return Err(bad),
            }
        }
        if out.uid.is_empty() {
            out.uid = generate_uid();
        }
        (is_valid_uid(&out.uid) && !out.attribute.is_empty())
            .then_some(out)
            .ok_or(bad)
    }

    fn read_all(raw: &RawValue) -> Result<Vec<Self>, NotPorted> {
        let bad = NotPorted("payload: attribute of a program");
        let items: Vec<Box<RawValue>> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
        items.iter().map(|item| Self::read(item)).collect()
    }
}

/// An attribute of a tracked entity type. As with boundaries, Java deletes all of them and writes
/// new ones with every update.
#[derive(Debug, Default, PartialEq)]
struct TypeAttribute {
    uid: String,
    created: Option<i64>,
    code: Option<String>,
    attribute: String,
    /// The type it names, if it does.
    of: Option<String>,
    display_in_list: bool,
    mandatory: Option<bool>,
    searchable: Option<bool>,
}

impl TypeAttribute {
    fn read(raw: &RawValue) -> Result<Self, NotPorted> {
        let bad = NotPorted("payload: attribute of a type");
        let Members(members) = serde_json::from_str(raw.get()).map_err(|_| bad)?;
        let flag =
            |raw: &RawValue| serde_json::from_str::<Option<bool>>(raw.get()).map_err(|_| bad);
        let mut out = Self {
            searchable: Some(false),
            ..Self::default()
        };
        for (name, raw) in &members {
            match name.as_str() {
                "id" => out.uid = string(raw)?.unwrap_or_default(),
                "created" => out.created = date(raw)?,
                "code" => {
                    out.code = string(raw)?;
                    if (out.code.as_ref()).is_some_and(|c| c.encode_utf16().count() > 50) {
                        return Err(bad);
                    }
                }
                "trackedEntityAttribute" => out.attribute = reference(raw)?,
                "trackedEntityType" => out.of = Some(reference(raw)?),
                "displayInList" => out.display_in_list = flag(raw)?.ok_or(bad)?,
                "mandatory" => out.mandatory = flag(raw)?,
                "searchable" => out.searchable = flag(raw)?,
                "lastUpdated" => {
                    date(raw)?;
                }
                // what the API shows with it, made from the attribute and the type
                "name" | "displayName" | "displayShortName" | "valueType" | "href" => {
                    string(raw)?;
                }
                "attributeValues" | "translations" if raw.get() == "[]" => {}
                "access" | "sharing" if raw.get().starts_with('{') => {}
                _ => return Err(bad),
            }
        }
        if out.uid.is_empty() {
            out.uid = generate_uid();
        }
        (is_valid_uid(&out.uid) && !out.attribute.is_empty())
            .then_some(out)
            .ok_or(bad)
    }

    fn read_all(raw: &RawValue) -> Result<Vec<Self>, NotPorted> {
        let bad = NotPorted("payload: attribute of a type");
        let items: Vec<Box<RawValue>> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
        items.iter().map(|item| Self::read(item)).collect()
    }
}

/// A legend as part of its set. Java deletes all of them and writes new ones with every update.
#[derive(Debug, Default, PartialEq)]
struct Legend {
    uid: String,
    created: Option<i64>,
    code: Option<String>,
    name: Option<String>,
    color: Option<String>,
    image: Option<String>,
    start: f64,
    end: f64,
    translations: Vec<Value>,
}

impl Legend {
    fn read(raw: &RawValue) -> Result<Self, NotPorted> {
        let bad = NotPorted("payload: legend");
        let Members(members) = serde_json::from_str(raw.get()).map_err(|_| bad)?;
        let mut out = Self::default();
        let (mut start, mut end) = (None, None);
        for (name, raw) in &members {
            // `SchemaValidator`, with the lengths of the columns
            let text = |max: usize| {
                let s = string(raw)?;
                match &s {
                    Some(s) if s.encode_utf16().count() > max => Err(bad),
                    _ => Ok(s),
                }
            };
            let number = || {
                number(raw).and_then(|n| (n >= f64::from(i32::MIN)).then_some(Some(n)).ok_or(bad))
            };
            match name.as_str() {
                "id" => out.uid = string(raw)?.unwrap_or_default(),
                "created" => out.created = date(raw)?,
                "code" => out.code = text(50)?,
                "name" => out.name = text(255)?,
                "color" => out.color = text(255)?,
                "image" => out.image = text(255)?,
                "startValue" => start = number()?,
                "endValue" => end = number()?,
                "translations" => out.translations = translations(raw, true)?,
                "lastUpdated" => {
                    date(raw)?;
                }
                // what the API shows with a legend
                "displayName" | "href" => {
                    string(raw)?;
                }
                "attributeValues" if raw.get() == "[]" => {}
                "access" | "sharing" if raw.get().starts_with('{') => {}
                _ => return Err(bad),
            }
        }
        if out.name.is_none() {
            return Err(bad);
        }
        if out.uid.is_empty() {
            out.uid = generate_uid();
        }
        if !is_valid_uid(&out.uid) {
            return Err(bad);
        }
        (out.start, out.end) = (start.ok_or(bad)?, end.ok_or(bad)?);
        Ok(out)
    }
}

/// A part of a dashboard. As with legends, Java deletes all of them and writes new ones with every
/// update.
#[derive(Debug, Default, PartialEq)]
struct DashboardItem {
    uid: String,
    created: Option<i64>,
    code: Option<String>,
    /// As in [`ITEM_OBJECTS`].
    objects: [Option<String>; 5],
    /// As in [`ITEM_LISTS`].
    lists: [Vec<String>; 3],
    text: Option<String>,
    messages: Option<bool>,
    app_key: Option<String>,
    shape: Option<String>,
    /// x, y, height and width.
    place: [Option<i32>; 4],
    translations: Vec<Value>,
}

impl DashboardItem {
    const PLACE: [&'static str; 4] = ["x", "y", "height", "width"];

    fn read(raw: &RawValue) -> Result<Self, NotPorted> {
        let bad = NotPorted("payload: dashboard item");
        let Members(members) = serde_json::from_str(raw.get()).map_err(|_| bad)?;
        let mut out = Self::default();
        for (name, raw) in &members {
            let is_null = raw.get() == "null";
            let text = |max: usize| {
                let s = string(raw)?;
                match &s {
                    Some(s) if s.encode_utf16().count() > max => Err(bad),
                    _ => Ok(s),
                }
            };
            if let Some(i) = ITEM_OBJECTS.iter().position(|o| o.0 == name) {
                out.objects[i] = (!is_null).then(|| reference(raw)).transpose()?;
                continue;
            }
            if let Some(i) = ITEM_LISTS.iter().position(|l| l.0 == name) {
                out.lists[i] = references(raw)?;
                continue;
            }
            if let Some(i) = Self::PLACE.iter().position(|p| p == name) {
                out.place[i] = serde_json::from_str(raw.get()).map_err(|_| bad)?;
                continue;
            }
            match name.as_str() {
                "id" => out.uid = string(raw)?.unwrap_or_default(),
                "created" => out.created = date(raw)?,
                "code" => out.code = text(50)?,
                "text" => out.text = string(raw)?,
                "messages" => {
                    out.messages = serde_json::from_str(raw.get()).map_err(|_| bad)?;
                }
                "appKey" => out.app_key = text(255)?,
                "shape" => {
                    out.shape = string(raw)?;
                    let known = ["NORMAL", "DOUBLE_WIDTH", "FULL_WIDTH"];
                    if out.shape.as_ref().is_some_and(|s| !known.contains(&&**s)) {
                        return Err(bad);
                    }
                }
                "translations" => out.translations = translations(raw, true)?,
                "lastUpdated" => {
                    date(raw)?;
                }
                // what the API shows with an item, and setters that do nothing
                "displayText" | "displayName" | "name" | "href" | "type" => {
                    string(raw)?;
                }
                "contentCount" | "interpretationCount" | "interpretationLikeCount" => {}
                "attributeValues" if raw.get() == "[]" => {}
                "access" | "sharing" if raw.get().starts_with('{') => {}
                _ => return Err(bad),
            }
        }
        // `DashboardController#checkPreConditions`
        let has_type = out.objects.iter().any(Option::is_some)
            || out.lists.iter().any(|l| !l.is_empty())
            || out.text.is_some()
            || out.messages.is_some()
            || out.app_key.is_some();
        if !has_type {
            return Err(NotPorted("payload: dashboard item without a type"));
        }
        if out.uid.is_empty() {
            out.uid = generate_uid();
        }
        if !is_valid_uid(&out.uid) {
            return Err(bad);
        }
        Ok(out)
    }
}

/// A period boundary as part of its program indicator. As with legends, Java deletes all of them and
/// writes new ones with every update.
#[derive(Debug, Default, PartialEq)]
struct Boundary {
    uid: String,
    created: Option<i64>,
    code: Option<String>,
    target: Option<String>,
    kind: Option<String>,
    offset: Option<i32>,
    offset_type: Option<String>,
}

impl Boundary {
    fn read(raw: &RawValue) -> Result<Self, NotPorted> {
        let bad = NotPorted("payload: period boundary");
        let Members(members) = serde_json::from_str(raw.get()).map_err(|_| bad)?;
        let mut out = Self::default();
        for (name, raw) in &members {
            let text = || {
                let s = string(raw)?;
                let long = |s: &String| s.encode_utf16().count() > 50;
                (!s.as_ref().is_some_and(long)).then_some(s).ok_or(bad)
            };
            match name.as_str() {
                "id" => out.uid = string(raw)?.unwrap_or_default(),
                "created" => out.created = date(raw)?,
                "code" => out.code = text()?,
                "boundaryTarget" => out.target = text()?,
                "analyticsPeriodBoundaryType" => {
                    out.kind = string(raw)?;
                    let known = |k: &String| {
                        (k.strip_suffix("_OF_REPORTING_PERIOD")).is_some_and(|k| {
                            ["BEFORE_START", "BEFORE_END", "AFTER_START", "AFTER_END"].contains(&k)
                        })
                    };
                    if !out.kind.as_ref().is_none_or(known) {
                        return Err(bad);
                    }
                }
                "offsetPeriods" => {
                    out.offset = serde_json::from_str(raw.get()).map_err(|_| bad)?;
                }
                "offsetPeriodType" => out.offset_type = string(raw)?,
                "lastUpdated" => {
                    date(raw)?;
                }
                // what the API shows with a boundary
                "displayName" | "href" => {
                    string(raw)?;
                }
                "attributeValues" | "translations" if raw.get() == "[]" => {}
                "access" | "sharing" if raw.get().starts_with('{') => {}
                _ => return Err(bad),
            }
        }
        if out.uid.is_empty() {
            out.uid = generate_uid();
        }
        is_valid_uid(&out.uid).then_some(out).ok_or(bad)
    }

    /// A set, in which those of the same time are equal, whatever their ids.
    fn read_all(raw: &RawValue) -> Result<Vec<Self>, NotPorted> {
        let bad = NotPorted("payload: period boundary");
        let items: Vec<Box<RawValue>> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
        let mut out: Vec<Self> = Vec::new();
        for item in &items {
            let new = Self::read(item)?;
            let time = |b: &Self| {
                let offset = b.offset.unwrap_or(0);
                (
                    b.target.clone(),
                    b.kind.clone(),
                    b.offset_type.clone(),
                    offset,
                )
            };
            if !out.iter().any(|b| time(b) == time(&new)) {
                out.push(new);
            }
        }
        Ok(out)
    }
}

/// A `RelationshipConstraint`: the references by uid.
fn constraint(raw: &RawValue) -> Result<Value, NotPorted> {
    let bad = NotPorted("payload: constraint");
    let Members(members) = serde_json::from_str(raw.get()).map_err(|_| bad)?;
    let mut out = serde_json::Map::new();
    for (name, raw) in &members {
        let value = match name.as_str() {
            _ if raw.get() == "null" => Value::Null,
            "relationshipEntity" => string(raw)?.into(),
            "trackedEntityType" | "program" | "programStage" => reference(raw)?.into(),
            "trackerDataView" => {
                let Members(lists) = serde_json::from_str(raw.get()).map_err(|_| bad)?;
                let mut view = serde_json::Map::new();
                for (name, raw) in &lists {
                    let uids: Vec<String> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
                    let distinct: std::collections::HashSet<&String> = uids.iter().collect();
                    if !["attributes", "dataElements"].contains(&name.as_str())
                        || distinct.len() < uids.len()
                    {
                        return Err(bad);
                    }
                    view.insert(name.clone(), uids.into());
                }
                view.into()
            }
            _ => return Err(bad),
        };
        out.insert(name.clone(), value);
    }
    Ok(out.into())
}

/// An `Expression`, with everything that is stored of it. Java does not check what it says.
fn expression(raw: &RawValue) -> Result<Value, NotPorted> {
    let bad = NotPorted("payload: expression");
    let Members(members) = serde_json::from_str(raw.get()).map_err(|_| bad)?;
    let mut out = serde_json::json!({
        "expression": null, "description": null, "slidingWindow": false,
        "missingValueStrategy": "SKIP_IF_ALL_VALUES_MISSING", "translations": [],
    });
    for (name, raw) in &members {
        out[name] = match name.as_str() {
            "expression" => string(raw)?.into(),
            "description" => {
                let s = string(raw)?;
                if s.as_ref().is_some_and(|s| s.encode_utf16().count() > 255) {
                    return Err(bad);
                }
                s.into()
            }
            "slidingWindow" => {
                let flag: Option<bool> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
                flag.into()
            }
            "missingValueStrategy" => match string(raw)?.as_deref() {
                Some(
                    s @ ("SKIP_IF_ALL_VALUES_MISSING" | "SKIP_IF_ANY_VALUE_MISSING" | "NEVER_SKIP"),
                ) => s.into(),
                _ => return Err(bad),
            },
            "translations" => translations(raw, true)?.into(),
            // what the API shows with an expression
            "displayDescription" => {
                string(raw)?;
                continue;
            }
            _ => return Err(bad),
        };
    }
    Ok(out)
}

/// A JSON number: Java reads the same nearest double.
fn number(raw: &RawValue) -> Result<f64, NotPorted> {
    Some(raw.get())
        .filter(|t| t.starts_with(|c: char| c == '-' || c.is_ascii_digit()))
        .and_then(|t| t.parse().ok())
        .filter(|n: &f64| n.is_finite())
        .ok_or(NotPorted("payload: not a number"))
}

/// Values by the uid of the attribute (`LazyAttributeValues` sorts them so).
type AttributeValues = BTreeMap<String, String>;

/// `AttributeValuesDeserializer`, for texts that are not empty. (Java audits empty ones, but does
/// not store them.)
fn attribute_values(raw: &RawValue) -> Result<AttributeValues, NotPorted> {
    let bad = NotPorted("payload: attribute values");
    let v: Vec<BTreeMap<String, Value>> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
    let mut out = AttributeValues::new();
    for item in v {
        let uid = (item.get("attribute"))
            .and_then(|a| a.get("id")?.as_str())
            .filter(|uid| is_valid_uid(uid));
        let value = (item.get("value").and_then(Value::as_str))
            .filter(|v| !v.is_empty() && !v.chars().any(char::is_control));
        let (Some(uid), Some(value)) = (uid, value) else {
            return Err(bad);
        };
        if out.insert(uid.into(), value.into()).is_some() {
            return Err(bad);
        }
    }
    Ok(out)
}

/// `LazyAttributeValues#toObjectJson`.
fn attribute_values_json(values: &AttributeValues) -> String {
    let members: Vec<String> = (values.iter())
        .map(|(uid, v)| format!(r#""{uid}":{{"value":{}}}"#, json::string_literal(v)))
        .collect();
    format!("{{{}}}", members.join(","))
}

/// `DefaultAttributeValidator`, as far as it says yes.
fn is_valid_attribute_value(value_type: &str, value: &str) -> bool {
    let whole = || value.parse().ok().filter(|n: &i32| n.to_string() == value);
    match value_type {
        "TEXT" | "LONG_TEXT" | "MULTI_TEXT" | "LETTER" | "URL" => true,
        "BOOLEAN" => value == "true" || value == "false",
        "TRUE_ONLY" => value == "true",
        "INTEGER" => whole().is_some(),
        "INTEGER_POSITIVE" => whole().is_some_and(|n| n > 0),
        "INTEGER_NEGATIVE" => whole().is_some_and(|n| n < 0),
        "INTEGER_ZERO_OR_POSITIVE" => whole().is_some_and(|n| n >= 0),
        // in the ISO calendar, which the caller checks
        "DATE" => is_day(value),
        _ => false,
    }
}

/// `yyyy-MM-dd`, one that exists.
fn is_day(value: &str) -> bool {
    let plain = value.len() == 10 && value.bytes().all(|b| b.is_ascii_digit() || b == b'-');
    plain && RawValue::from_string(format!("\"{value}\"")).is_ok_and(|raw| day(&raw).is_ok())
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

/// A list or set of texts, in the order Java stores them.
fn texts(raw: &RawValue, p: &Property) -> Result<Value, NotPorted> {
    let bad = NotPorted("payload: texts");
    let given: Vec<String> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
    if given.iter().any(|t| t.is_empty() || t.contains('\0')) {
        return Err(bad);
    }
    if p.klass.as_deref() != Some("java.util.Set") {
        return Ok(given.into());
    }
    let mut seen = std::collections::HashSet::new();
    let unique = given.iter().map(String::as_str).filter(|t| seen.insert(*t));
    let order = hash_set_order(unique, Construction::Default).ok_or(bad)?;
    Ok(order.into())
}

/// A day, as the API writes it or without the time. Java would audit another time but not store it.
fn day(raw: &RawValue) -> Result<String, NotPorted> {
    let bad = NotPorted("payload: not a day");
    let text = string(raw)?.ok_or(bad)?;
    let day = text.strip_suffix("T00:00:00.000").unwrap_or(&text);
    let midnight = format!("\"{day}T00:00:00.000\"");
    let midnight: &RawValue = serde_json::from_str(&midnight).map_err(|_| bad)?;
    match day.len() {
        10 => date(midnight)?.map(|_| day.to_string()).ok_or(bad),
        _ => Err(bad),
    }
}

/// A set of `ProgramRuleActionEvaluationEnvironment`, in a fixed order; Java's own is not.
fn environments(raw: &RawValue) -> Result<Value, NotPorted> {
    let bad = NotPorted("payload: environments");
    let mut given: Vec<String> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
    if !given.iter().all(|e| ALL_ENVIRONMENTS.contains(&e.as_str())) {
        return Err(bad);
    }
    given.sort();
    given.dedup();
    Ok(serde_json::json!(given))
}

fn operators(raw: &RawValue) -> Result<Value, NotPorted> {
    let bad = NotPorted("payload: operators");
    let given: Vec<String> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
    if !(given.iter()).all(|o| BLOCKABLE_OPERATORS.contains(&o.as_str())) {
        return Err(bad);
    }
    let ordered = BLOCKABLE_OPERATORS
        .iter()
        .filter(|o| given.iter().any(|g| g == *o));
    Ok(ordered.map(|o| Value::from(*o)).collect())
}

/// `DeviceRenderTypeMap<SectionRenderingObject>`
fn render_types(raw: &RawValue) -> Result<Value, NotPorted> {
    device_types(raw, &["LISTING", "SEQUENTIAL", "MATRIX"])
}

/// `DeviceRenderTypeMap<ValueTypeRenderingObject>`, without the numbers it can have: the API does
/// not show them.
fn value_render_types(raw: &RawValue) -> Result<Value, NotPorted> {
    device_types(
        raw,
        &[
            "DEFAULT",
            "DROPDOWN",
            "VERTICAL_RADIOBUTTONS",
            "HORIZONTAL_RADIOBUTTONS",
            "VERTICAL_CHECKBOXES",
            "HORIZONTAL_CHECKBOXES",
            "SHARED_HEADER_RADIOBUTTONS",
            "ICONS_AS_BUTTONS",
            "SPINNER",
            "ICON",
            "TOGGLE",
            "VALUE",
            "SLIDER",
            "LINEAR_SCALE",
            "AUTOCOMPLETE",
            "QR_CODE",
            "BAR_CODE",
            "GS1_DATAMATRIX",
            "CANVAS",
        ],
    )
}

fn device_types(raw: &RawValue, types: &[&str]) -> Result<Value, NotPorted> {
    let bad = NotPorted("payload: render type");
    let v: Value = serde_json::from_str(raw.get()).map_err(|_| bad)?;
    let known = |(device, o): (&String, &Value)| {
        ["DESKTOP", "MOBILE"].contains(&device.as_str())
            && o.as_object().is_some_and(|o| o.len() == 1)
            && o["type"].as_str().is_some_and(|t| types.contains(&t))
    };
    let devices = v.as_object().ok_or(bad)?;
    (!devices.is_empty() && devices.iter().all(known))
        .then(|| v.clone())
        .ok_or(bad)
}

/// What is not JSON the database refuses.
fn json_text(raw: &RawValue) -> Result<Option<String>, NotPorted> {
    let text = string(raw)?;
    let is_object = |s: &String| {
        serde_json::from_str::<Value>(s).is_ok_and(|v| v.is_object()) && !s.contains("\\u0000")
    };
    match text.as_ref().is_none_or(is_object) {
        true => Ok(text),
        false => Err(NotPorted("payload: JSON in a text")),
    }
}

/// `ObjectStyle`: what is `null` is left out when it is stored and audited. Java audits an empty one
/// differently before and after it is stored.
fn style(raw: &RawValue) -> Result<Value, NotPorted> {
    let bad = NotPorted("payload: style");
    let v: BTreeMap<String, Value> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
    let mut out = serde_json::Map::new();
    for (name, value) in v {
        match value {
            _ if !matches!(name.as_str(), "color" | "icon") => return Err(bad),
            Value::Null => {}
            Value::String(s) if !s.is_empty() && !s.contains('\0') => {
                out.insert(name, s.into());
            }
            _ => return Err(bad),
        }
    }
    if out.is_empty() {
        return Err(bad);
    }
    Ok(Value::Object(out))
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

/// A reference, by uid.
fn reference(raw: &RawValue) -> Result<String, NotPorted> {
    let bad = NotPorted("payload: reference");
    ignored_reference(raw)?;
    let v: BTreeMap<String, Value> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
    (v.get("id").and_then(Value::as_str))
        .filter(|uid| is_valid_uid(uid))
        .map(str::to_string)
        .ok_or(bad)
}

/// A collection of references, by uid. `ReferencesCheck` refuses duplicates.
fn references(raw: &RawValue) -> Result<Vec<String>, NotPorted> {
    let bad = NotPorted("payload: collection");
    let v: Vec<Box<RawValue>> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(v.len());
    for item in v {
        let uid = reference(&item)?;
        if !seen.insert(uid.clone()) {
            return Err(bad);
        }
        out.push(uid);
    }
    Ok(out)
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

/// A bean of flags, all of which are among `names`.
fn flags(raw: &RawValue, names: &[&str]) -> Result<BTreeMap<String, bool>, NotPorted> {
    let bad = NotPorted("payload: flags");
    let flags: BTreeMap<String, bool> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
    let known = flags.keys().all(|k| names.contains(&k.as_str()));
    known.then_some(flags).ok_or(bad)
}

/// `RelativePeriods#getRelativePeriodEnums`: the names of those that are set.
fn relative_periods(raw: &RawValue) -> Result<Value, NotPorted> {
    let names: Vec<&str> = RELATIVE_PERIODS.iter().map(|(name, _)| *name).collect();
    let flags = flags(raw, &names)?;
    Ok((RELATIVE_PERIODS.iter())
        .filter(|(name, _)| flags.get(*name) == Some(&true))
        .map(|(_, constant)| *constant)
        .collect())
}

/// `ReportingParams`, of which two flags are stored.
fn report_params(raw: &RawValue) -> Result<Value, NotPorted> {
    let lost = ["grandParentOrganisationUnit", "parentOrganisationUnit"];
    let [(period, _), (unit, _)] = REPORT_PARAMS;
    let flags = flags(raw, &[lost[0], lost[1], period, unit])?;
    let is = |name: &str| flags.get(name) == Some(&true);
    if lost.iter().any(|name| is(name)) {
        return Err(NotPorted("payload: report parameters"));
    }
    Ok(serde_json::json!({
        lost[0]: false, lost[1]: false, period: is(period), unit: is(unit),
    }))
}

/// What `/api/sharing` is to store, by uid.
#[derive(Debug, Default, PartialEq)]
struct AccessControl {
    public: Option<String>,
    users: BTreeMap<String, Option<String>>,
    user_groups: BTreeMap<String, Option<String>>,
}

/// `org.hisp.dhis.webapi.webdomain.sharing.Sharing`. Jackson ignores what it does not know, and the
/// last of several accesses of the same user counts.
fn access_control(body: &[u8]) -> Result<AccessControl, NotPorted> {
    let bad = NotPorted("payload: sharing");
    /// That the members of a bean which are not used are what Jackson can read.
    fn check(bean: &Value, names: &[&str]) -> Option<()> {
        let bean = bean.as_object()?;
        (names.iter().filter_map(|n| bean.get(*n)))
            .all(|v| v.is_null() || v.is_string())
            .then_some(())
    }
    let access = |bean: &Value| match bean.get("access") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(a)) if dhis_acl::is_valid(a) => Ok(Some(a.clone())),
        _ => Err(bad),
    };
    let sharing: Value = serde_json::from_slice(body).map_err(|_| bad)?;
    let sharing = sharing.as_object().ok_or(bad)?;
    if let Some(meta) = sharing.get("meta") {
        let meta = meta.as_object().ok_or(bad)?;
        if !meta.values().all(Value::is_boolean) {
            return Err(bad);
        }
    }
    let Some(object) = sharing.get("object") else {
        return Ok(AccessControl::default());
    };
    check(object, &["id", "name", "displayName"]).ok_or(bad)?;
    if let Some(user) = object.get("user") {
        check(user, &["id", "name"]).ok_or(bad)?;
    }
    let public = match object.get("publicAccess") {
        None | Some(Value::Null) => None,
        Some(Value::String(a)) if dhis_acl::is_valid(a) => Some(a.clone()),
        _ => return Err(bad),
    };
    let accesses = |name: &str| -> Result<BTreeMap<String, Option<String>>, NotPorted> {
        let list = match object.get(name) {
            None => return Ok(BTreeMap::new()),
            Some(list) => list.as_array().ok_or(bad)?,
        };
        (list.iter())
            .map(|a| {
                check(a, &["name", "displayName", "username"]).ok_or(bad)?;
                let id = a.get("id").and_then(Value::as_str).ok_or(bad)?;
                if !is_valid_uid(id) {
                    return Err(bad);
                }
                Ok((id.to_string(), access(a)?))
            })
            .collect()
    };
    Ok(AccessControl {
        public,
        users: accesses("userAccesses")?,
        user_groups: accesses("userGroupAccesses")?,
    })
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
    /// Of `remove-by-id`.
    id: Option<String>,
}

/// A member that is there, `null` included.
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Box<RawValue>>, D::Error> {
    serde::Deserialize::deserialize(d).map(Some)
}

/// Appends to the collection (`/members/-`), or takes one reference out of it.
fn patch_collection(
    object: &mut Members,
    name: &str,
    path: &str,
    o: PatchOperation,
) -> Result<(), NotPorted> {
    let bad = NotPorted("patch: collection");
    let (_, raw) = (object.0.iter_mut())
        .find(|(member, _)| member == name)
        .ok_or(bad)?;
    let mut items: Vec<Box<RawValue>> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
    match (o.op.as_str(), o.value, o.id) {
        ("add", Some(value), None) => items.push(value),
        ("remove-by-id", None, Some(id)) if path == name && is_valid_uid(&id) => {
            let is = |item: &RawValue| {
                serde_json::from_str::<Value>(item.get()).is_ok_and(|v| v["id"] == *id)
            };
            if let Some(i) = items.iter().position(|item| is(item)) {
                items.remove(i);
            }
        }
        _ => return Err(bad),
    }
    *raw = serde_json::value::to_raw_value(&items).map_err(|_| bad)?;
    Ok(())
}

/// `JsonPatchManager#apply`, for operations on members of the object itself: `add` and `replace`
/// set one, `remove` leaves it out.
fn patched(target: &Target, mut object: Members, body: &[u8]) -> Result<Members, NotPorted> {
    let operations: Vec<PatchOperation> =
        serde_json::from_slice(body).map_err(|_| NotPorted("patch: not understood"))?;
    // Java patches an object that is written without what is null
    let flags = target.write_type.flag_if_absent;
    (object.0).retain(|(name, value)| {
        value.get() != "null" || !flags.iter().any(|(flag, _)| flag == name)
    });
    for o in operations {
        let path = o.path.clone();
        let path = path.strip_prefix('/').ok_or(NotPorted("patch: path"))?;
        let texts = match target.schema.singular.as_str() {
            USER_ROLE => &ROLE_TEXTS[..],
            _ => &[],
        };
        let lists = (target.collections().map(|c| c.name)).chain(texts.iter().map(|t| t.0));
        if let Some(name) = lists.into_iter().find(|name| {
            path.strip_suffix("/-") == Some(name) || o.op == "remove-by-id" && *name == path
        }) {
            patch_collection(&mut object, name, path, o)?;
            continue;
        }
        let name = Some(path)
            .filter(|n| {
                // Java looks a path up in the schema, where these have other names
                let in_schema = ![ENVIRONMENTS, EVALUATION_TIME].contains(n);
                in_schema && target.fields.iter().any(|f| f.name == *n)
                    || ["sharing", "translations"].contains(n)
                    || *n == RELATIVE_PERIODS_NAME && target.schema.singular == REPORT
                    || *n == BOUNDARIES && target.schema.singular == PROGRAM_INDICATOR
                    || *n == TYPE_ATTRIBUTES && target.schema.singular == TRACKED_ENTITY_TYPE
                    || *n == SET_ELEMENTS && target.schema.singular == DATA_SET
                    || *n == STAGE_ELEMENTS && target.schema.singular == PROGRAM_STAGE
                    || *n == PROGRAM_ATTRIBUTES_NAME && target.schema.singular == PROGRAM
                    || *n == LEVELS && target.schema.singular == VALIDATION_RULE
                    || *n == CHANNELS && target.schema.singular == DATA_SET_NOTIFICATION
                    || target.schema.singular == USER_ROLE && ROLE_TEXTS.iter().any(|t| t.0 == *n)
                    || *n == "attributeValues" && target.has(n)
                    || *n == "code" && target.schema.singular == EVENT_FILTER
                    || target.collections().any(|c| c.name == *n)
            })
            .ok_or(NotPorted("patch: path"))?;
        object.0.retain(|(member, _)| member != name);
        match (o.op.as_str(), o.value, o.id) {
            ("add" | "replace", Some(value), None) => object.0.push((name.to_string(), value)),
            ("remove", None, None) => {}
            _ => return Err(NotPorted("patch: operation")),
        }
    }
    Ok(object)
}

const CRITERIA_OF_ENTITIES: &str = "entityQueryCriteria";
const OLD_CRITERIA: [&str; 3] = ["followup", "enrollmentStatus", "enrollmentCreatedPeriod"];

/// The criteria of a `TrackedEntityFilter` after the setter of one of [`OLD_CRITERIA`]: these
/// write into the criteria that were set before them.
fn old_criteria(
    name: &str,
    raw: &RawValue,
    criteria: Option<Stored>,
) -> Result<Option<Stored>, NotPorted> {
    let bad = NotPorted("payload: criteria");
    let (member, value) = match name {
        "followup" => {
            let flag: Option<bool> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
            ("followUp", Value::from(flag))
        }
        "enrollmentStatus" => ("enrollmentStatus", string(raw)?.into()),
        _ if raw.get() == "null" => return Ok(criteria),
        _ => {
            let period: BTreeMap<String, i32> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
            if !period
                .keys()
                .all(|k| ["periodFrom", "periodTo"].contains(&k.as_str()))
            {
                return Err(bad);
            }
            let buffer = |name: &str| period.get(name).copied().unwrap_or_default();
            let created = serde_json::json!({
                "type": "RELATIVE",
                "period": "TODAY",
                "startBuffer": buffer("periodFrom"),
                "endBuffer": buffer("periodTo"),
            });
            ("enrollmentCreatedDate", created)
        }
    };
    let mut all = match criteria {
        Some(Stored::Json(Value::Object(all))) => all,
        _ => serde_json::Map::new(),
    };
    match value {
        Value::Null => all.remove(member),
        value => all.insert(member.into(), value),
    };
    let all = Criteria::Entity.read(&Value::Object(all).to_string());
    Ok(Some(Stored::Json(all.ok_or(bad)?.stored())))
}

/// Reads the payload of `target`'s type. Members Java ignores are ignored; members it reads but
/// Rust does not store must not say anything.
fn payload(target: &Target, Members(members): &Members) -> Result<Payload, NotPorted> {
    let mut out = Payload::default();
    let (mut items, mut dimension) = (None, None);
    for (name, raw) in members {
        let is_null = raw.get() == "null";
        if let Some(f) = target.fields.iter().find(|f| f.name == name) {
            let value = match f.kind {
                Column::Text => Stored::Text(string(raw)?),
                Column::Enum | Column::SerializedEnum => {
                    let value = string(raw)?;
                    if value
                        .as_ref()
                        .is_some_and(|v| !f.property.constants.iter().flatten().any(|c| c == v))
                    {
                        return Err(NotPorted("payload: unknown constant"));
                    }
                    Stored::Text(value)
                }
                Column::Expression if is_null => Stored::Text(None),
                Column::Constraint => Stored::Json(constraint(raw)?),
                Column::Expression => Stored::Json(expression(raw)?),
                Column::PeriodType => Stored::Text(string(raw)?),
                Column::Reference if is_null => Stored::Reference(None),
                Column::Reference => Stored::Reference(Some(reference(raw)?)),
                Column::Geometry if is_null => Stored::Text(None),
                Column::Geometry => return Err(NotPorted("payload: geometry")),
                Column::Date if is_null => Stored::Text(None),
                Column::Date => Stored::Date(day(raw)?),
                Column::Style if is_null => Stored::Text(None),
                Column::Style => Stored::Json(style(raw)?),
                Column::Operators => Stored::Json(operators(raw)?),
                Column::RenderTypes if is_null => Stored::Text(None),
                Column::RenderTypes => Stored::Json(render_types(raw)?),
                Column::JsonText => Stored::Text(json_text(raw)?),
                Column::Criteria(Criteria::EntityEvents) if raw.get() != "[]" => {
                    // never equal to what is stored: Java writes and audits such an object again
                    // with each flush
                    return Err(NotPorted("payload: event filters"));
                }
                Column::Criteria(Criteria::Stage) if is_null => {
                    return Err(NotPorted("payload: criteria"));
                }
                Column::Criteria(_) if is_null => Stored::Text(None),
                Column::Criteria(c) => {
                    let bad = NotPorted("payload: criteria");
                    let criteria = c.read(raw.get()).ok_or(bad)?.stored();
                    // null for a list, which is empty when Java reads it again: as above
                    let again = c.read(&criteria.to_string()).ok_or(bad)?.stored();
                    if again != criteria {
                        return Err(bad);
                    }
                    if raw.get().contains("\\u0000") {
                        return Err(NotPorted("payload: NUL character"));
                    }
                    Stored::Json(criteria)
                }
                Column::ReportParams if is_null => Stored::Text(None),
                Column::ReportParams => Stored::Json(report_params(raw)?),
                kind if is_null && f.primitive => kind.zero(),
                Column::Int if is_null => Stored::Text(None),
                // Jackson takes text and fractions too
                Column::Int => Stored::Int(
                    serde_json::from_str(raw.get())
                        .map_err(|_| NotPorted("payload: not an integer"))?,
                ),
                Column::EmptySet if raw.get() == "[]" => Stored::Json(Value::Array(Vec::new())),
                Column::EmptySet => return Err(NotPorted("payload: property")),
                Column::Texts => Stored::Json(texts(raw, f.property)?),
                Column::Constants => Stored::Json(environments(raw)?),
                Column::Bool if is_null && !target.write_type.false_if_absent.contains(&f.name) => {
                    Stored::Text(None)
                }
                Column::Bool => Stored::Bool(
                    serde_json::from_str(raw.get())
                        .map_err(|_| NotPorted("payload: not a boolean"))?,
                ),
                Column::Double => Stored::Double(number(raw)?),
            };
            out.values.insert(f.name, value);
            continue;
        }
        if target
            .only_empty
            .iter()
            .any(|(p, _)| p.name == *name || p.collection_name.as_deref() == Some(name.as_str()))
        {
            if is_null || raw.get() == "[]" {
                continue;
            }
            return Err(NotPorted("payload: property"));
        }
        if (target.collection.as_ref()).is_some_and(|c| c.name == name && c.embedded) {
            let bad = NotPorted("payload: collection");
            let items: Vec<Box<RawValue>> = serde_json::from_str(raw.get()).map_err(|_| bad)?;
            if target.schema.singular == DASHBOARD {
                out.items = (items.iter())
                    .map(|raw| DashboardItem::read(raw))
                    .collect::<Result<_, _>>()?;
                out.members = out.items.iter().map(|i| i.uid.clone()).collect();
            } else {
                out.legends = (items.iter())
                    .map(|raw| Legend::read(raw))
                    .collect::<Result<_, _>>()?;
                out.members = out.legends.iter().map(|l| l.uid.clone()).collect();
            }
            let unique: std::collections::HashSet<_> = out.members.iter().collect();
            if unique.len() < out.members.len() {
                return Err(bad);
            }
            continue;
        }
        if target.collection.as_ref().is_some_and(|c| c.name == name) {
            out.members = references(raw)?;
            continue;
        }
        if let Some(c) = target.more_collections.iter().find(|c| c.name == name) {
            out.more_members.insert(c.field, references(raw)?);
            continue;
        }
        if name == BOUNDARIES && target.schema.singular == PROGRAM_INDICATOR {
            out.boundaries = Boundary::read_all(raw)?;
            continue;
        }
        if name == TYPE_ATTRIBUTES && target.schema.singular == TRACKED_ENTITY_TYPE {
            out.type_attributes = TypeAttribute::read_all(raw)?;
            continue;
        }
        if name == SET_ELEMENTS && target.schema.singular == DATA_SET {
            out.set_elements = SetElement::read_all(raw)?;
            continue;
        }
        if name == PROGRAM_ATTRIBUTES_NAME && target.schema.singular == PROGRAM {
            out.program_attributes = ProgramAttribute::read_all(raw)?;
            continue;
        }
        if name == STAGE_ELEMENTS && target.schema.singular == PROGRAM_STAGE {
            out.stage_elements = StageElement::read_all(raw)?;
            continue;
        }
        if name == CHANNELS && target.schema.singular == DATA_SET_NOTIFICATION {
            out.channels = serde_json::from_str(raw.get())
                .map_err(|_| NotPorted("payload: delivery channels"))?;
            if !(out.channels.iter()).all(|c| ["SMS", "EMAIL", "HTTP"].contains(&c.as_str())) {
                return Err(NotPorted("payload: delivery channels"));
            }
            continue;
        }
        if target.schema.singular == USER_ROLE
            && let Some(i) = ROLE_TEXTS.iter().position(|t| t.0 == name)
        {
            out.role_texts[i] = serde_json::from_str(raw.get())
                .map_err(|_| NotPorted("payload: authorities or restrictions"))?;
            continue;
        }
        if name == LEVELS && target.schema.singular == VALIDATION_RULE {
            out.levels = serde_json::from_str(raw.get())
                .map_err(|_| NotPorted("payload: organisation unit levels"))?;
            continue;
        }
        if name == RELATIVE_PERIODS_NAME && target.schema.singular == REPORT {
            if !is_null {
                let periods = Stored::Json(relative_periods(raw)?);
                out.values.insert(RELATIVE_PERIODS_NAME, periods);
            }
            continue;
        }
        if target.schema.singular == ENTITY_FILTER && OLD_CRITERIA.contains(&name.as_str()) {
            let old = out.values.remove(CRITERIA_OF_ENTITIES);
            let criteria = old_criteria(name, raw, old)?;
            out.values
                .extend(criteria.map(|c| (CRITERIA_OF_ENTITIES, c)));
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
            // `EventFilter` has none, and passes over them
            "code" if target.schema.singular == EVENT_FILTER => {
                string(raw)?;
            }
            "attributeValues" if is_null || raw.get().replace(char::is_whitespace, "") == "[]" => {
                out.attribute_values.clear();
            }
            "attributeValues" if target.has("attributeValues") => {
                out.attribute_values = attribute_values(raw)?;
            }
            "attributeValues" => return Err(NotPorted("payload: attribute values")),
            "user" if is_null => {}
            // `BaseIdentifiableObject#setUser`: the creator and the owner, which an update keeps
            "user" => {
                ignored_reference(raw)?;
                out.names_user = true;
            }
            // from the organisation unit level, whenever Java shows it
            "orgUnitLevelName" if target.schema.singular == APPROVAL_LEVEL => {
                string(raw)?;
            }
            // whether the user has it among theirs, not the property `favorites`
            "favorite" => {}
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
                // the other side's to store
                Some(p) if p.collection && p.persisted && !p.owner => {
                    references(raw)?;
                }
                Some(_) if name == UNIT_PATH && target.schema.singular == ORGANISATION_UNIT => {
                    out.values.insert(UNIT_PATH, Stored::Text(string(raw)?));
                }
                // `@JsonProperty(access = READ_ONLY)`
                Some(_) if name == "level" && target.schema.singular == ORGANISATION_UNIT => {}
                // `@Transient`: whether the database has the index
                Some(p) if p.name == "trigramIndexed" && !p.persisted => {
                    serde_json::from_str::<bool>(raw.get())
                        .map_err(|_| NotPorted("payload: not a boolean"))?;
                }
                // stored by no type that has it; the getter returns a constant
                Some(p)
                    if ["dimensionItemType", "dimensionType"].contains(&p.name.as_str())
                        && !p.persisted
                        && string(raw)?.is_some_and(|given| {
                            p.constants.iter().flatten().any(|c| *c == given)
                        }) => {}
                // of a dimension: the members and the id by other names, checked below
                Some(p) if p.name == "item" && !p.persisted => items = Some(references(raw)?),
                Some(p) if p.name == "dimension" && !p.persisted => dimension = string(raw)?,
                Some(p) if p.name == "allItems" && !p.persisted => {
                    serde_json::from_str::<bool>(raw.get())
                        .map_err(|_| NotPorted("payload: not a boolean"))?;
                }
                // nor are these, where a type only inherits them
                Some(p) if p.name == "legendSets" && !p.persisted && raw.get() == "[]" => {}
                // computed ones cannot be set
                Some(p) if p.writable => return Err(NotPorted("payload: property")),
                _ => {}
            },
        }
    }
    // whichever Java sets last
    if items.is_some_and(|items| items != out.members)
        || dimension.is_some_and(|dimension| out.uid != Some(dimension))
    {
        return Err(NotPorted("payload: other items or dimension"));
    }
    if !out.translations.is_empty() && !target.has("translations") {
        return Err(NotPorted("type without translations"));
    }
    // `DataSetNotificationTemplate#setAutoFields`
    if target.schema.singular == DATA_SET_NOTIFICATION
        && !matches!(out.values.get("sendStrategy"), Some(Stored::Text(Some(_))))
    {
        let strategy = Stored::Text(Some("SINGLE_NOTIFICATION".into()));
        out.values.insert("sendStrategy", strategy);
    }
    let filters =
        (target.fields.iter()).filter(|f| f.kind == Column::Criteria(Criteria::EntityEvents));
    for f in filters {
        (out.values.entry(f.name)).or_insert_with(|| Stored::Json(Value::Array(Vec::new())));
    }
    if target.schema.singular == WORKING_LIST {
        let criteria = Criteria::Stage
            .read("{}")
            .ok_or(NotPorted("payload: criteria"))?;
        (out.values.entry("programStageQueryCriteria"))
            .or_insert_with(|| Stored::Json(criteria.stored()));
    }
    for (property, number) in target.write_type.number_if_absent {
        if !members.iter().any(|(name, _)| name == property) {
            out.values.insert(property, Stored::Int(*number));
        }
    }
    // `TrackedEntityAttribute#getPattern`
    if target.schema.singular == TRACKED_ENTITY_ATTRIBUTE
        && !matches!(out.values.get("pattern"), Some(Stored::Text(Some(_))))
    {
        (out.values).insert("pattern", Stored::Text(Some(String::new())));
    }
    if target.schema.singular == REPORT {
        // `ReportObjectBundleHook#isJasperDesignChange`
        let text = |name| match out.values.get(name) {
            Some(Stored::Text(Some(s))) => s.as_str(),
            _ => "",
        };
        if text("type") != "HTML" && !text("designContent").trim().is_empty() {
            return Err(NotPorted("payload: Jasper design"));
        }
        let none = || Stored::Json(Value::Array(Vec::new()));
        (out.values.entry(RELATIVE_PERIODS_NAME)).or_insert_with(none);
    }
    // Java's answer is an error 500
    if target.schema.singular == PREDICTOR && !members.iter().any(|(name, _)| name == LEVELS) {
        return Err(NotPorted("payload: no organisation unit levels"));
    }
    // SchemaCheck
    if let (EXTERNAL_MAP_LAYER, Some(Stored::Text(Some(image)))) =
        (&*target.schema.singular, out.values.get("image"))
        && !is_map_layer_image(image)
    {
        return Err(NotPorted("payload: image"));
    }
    for f in &target.fields {
        let p = f.property;
        match out.values.get(f.name) {
            // zero, which is too little
            None if f.primitive && f.kind != Column::Bool && p.min.is_some_and(|m| m > 0.0) => {
                return Err(NotPorted("payload: invalid value"));
            }
            None if f.primitive => {
                let value = match target.write_type.true_if_absent.contains(&f.name) {
                    true => Stored::Bool(true),
                    false => f.kind.zero(),
                };
                out.values.insert(f.name, value);
            }
            None if let Some((_, text)) =
                (target.write_type.text_if_absent.iter()).find(|(name, _)| *name == f.name) =>
            {
                out.values
                    .insert(f.name, Stored::Text(Some(text.to_string())));
            }
            None if f.kind == Column::Constants => {
                let all = serde_json::json!(ALL_ENVIRONMENTS);
                out.values.insert(f.name, Stored::Json(all));
            }
            None if matches!(f.kind, Column::EmptySet | Column::Texts | Column::Operators) => {
                let none = Stored::Json(Value::Array(Vec::new()));
                out.values.insert(f.name, none);
            }
            None if let Some((_, flag)) =
                (target.write_type.flag_if_absent.iter()).find(|(name, _)| *name == f.name) =>
            {
                out.values.insert(f.name, Stored::Bool(*flag));
            }
            None if target.write_type.false_if_absent.contains(&f.name) => {
                out.values.insert(f.name, Stored::Bool(false));
            }
            // `Preheat#isDefaultClass`: gets the default, see `default_category_combo`
            None | Some(Stored::Reference(None)) if default_table(p).is_some() => {
                out.values.insert(f.name, Stored::Reference(None));
            }
            None | Some(Stored::Text(None) | Stored::Reference(None)) if p.required => {
                return Err(NotPorted("payload: required property missing"));
            }
            None if f.kind == Column::Reference => {
                out.values.insert(f.name, Stored::Reference(None));
            }
            None => {
                out.values.insert(f.name, Stored::Text(None));
            }
            Some(Stored::Text(None)) => {}
            Some(Stored::Text(Some(s))) => {
                let length = s.encode_utf16().count() as f64;
                let blank = p.required && s.chars().all(|c| c.is_whitespace() || c.is_control());
                let is_url = s.starts_with("http://") || s.starts_with("https://");
                // `SchemaValidator#validateString`
                let invalid = match &p.property_type {
                    PropertyType::Text | PropertyType::Identifier => false,
                    PropertyType::Other(kind) if kind == "URL" => !is_url,
                    // of which Java asks nothing
                    PropertyType::Other(kind) if kind == "PHONENUMBER" => false,
                    PropertyType::Other(kind) if kind == "EMAIL" => !is_plain_email(s),
                    PropertyType::Other(kind) if kind == "CONSTANT" => false,
                    _ if f.kind == Column::PeriodType => false,
                    _ => return Err(NotPorted("payload: kind of text")),
                };
                if blank
                    || invalid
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
            Some(
                Stored::Bool(_)
                | Stored::Reference(_)
                | Stored::Json(_)
                | Stored::Row(_)
                | Stored::Date(_),
            ) => {}
        }
    }
    Ok(out)
}

/// The table of a property whose class has a default object, which Java takes if none is given.
fn default_table(p: &Property) -> Option<&'static str> {
    match p.klass.as_deref()? {
        CATEGORY_COMBO => Some("categorycombo"),
        CATEGORY_OPTION_COMBO => Some("categoryoptioncombo"),
        _ => None,
    }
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
pub(crate) fn check_request(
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

/// `SharingController#postSharing`, which `#putSharing` calls.
async fn handle_access_control(
    state: State<Arc<AppState>>,
    user: Authenticated,
    mut req: Request,
) -> Response {
    let (mut of, mut uid) = (None, None);
    for (name, value) in form_urlencoded::parse(req.uri().query().unwrap_or("").as_bytes()) {
        let parameter = match &*name {
            "type" => &mut of,
            "id" => &mut uid,
            _ => return fallback("sharing parameters"),
        };
        if parameter.replace(value.into_owned()).is_some() {
            return fallback("sharing parameters");
        }
    }
    let (Some(of), Some(uid)) = (of, uid) else {
        return fallback("sharing parameters");
    };
    let Some(schema) = registered::by_singular(&of).filter(|s| s.shareable) else {
        return fallback("type without sharing");
    };
    // Java clears a cache of its own for these, `canDataWriteCocCache`
    if WriteType::of(schema).is_none() || schema.klass == CATEGORY_OPTION {
        return fallback("sharing of this type");
    }
    // read above, and not for `check_request`
    *req.uri_mut() = http::Uri::from_static(ACCESS_CONTROL_PATH);
    handle(
        state,
        user,
        Some(uid),
        req,
        schema,
        Operation::AccessControl,
    )
    .await
}

async fn handle_items(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    schema: &'static RegisteredSchema,
    (uid, property): (String, String),
    req: Request,
    change: Result<ReadItems, ItemChange>,
) -> Response {
    if !json_requested(&req) {
        return fallback("content negotiation");
    }
    let parts = RequestParts::of(&req);
    let Ok(body) = req.into_body().collect().await else {
        return fallback("body");
    };
    let change = match change {
        Ok(read) => check_request(Operation::Sharing, &parts.headers, parts.query.as_deref())
            .and_then(|()| read(&body.to_bytes())),
        Err(change) => check_request(Operation::Delete, &parts.headers, parts.query.as_deref())
            .map(|()| change),
    };
    let result = match change {
        Ok(change) => write_items(&state, &user, schema, &uid, &property, change).await,
        Err(e) => Err(e),
    };
    result.unwrap_or_else(|NotPorted(reason)| fallback(reason))
}

/// Adds elements to an object's collection or takes them out. The object itself stays as it is, its
/// `lastUpdated` too, and nothing is audited.
async fn write_items(
    state: &AppState,
    user: &CurrentUser,
    schema: &'static RegisteredSchema,
    uid: &str,
    property: &str,
    change: ItemChange,
) -> Result<Response, NotPorted> {
    let invalidation = check_settings(state)?;
    let target = Target::of(schema)?;
    let collection = (target.collections())
        .find(|c| c.name == property)
        .ok_or(NotPorted("not the type's own collection"))?;
    let named = change.uids();
    if !is_valid_uid(uid) || !named.iter().all(|u| is_valid_uid(u)) {
        return Err(NotPorted("not an object id"));
    }
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let (acl_user, identity) = acl_user(user)?;
    if !invalidation.has_listener().await {
        return Err(NotPorted("no Java server listens for changes"));
    }
    let mut tx = pool.begin().await.map_err(db)?;
    let mut w = Writer {
        tx: &mut tx,
        target: &target,
        user: &acl_user,
        username: &identity.username,
        audited: false,
        audits: Vec::new(),
        changed_members: Vec::new(),
        more_changed: Vec::new(),
        option_sets: Vec::new(),
        boundaries: Vec::new(),
        programs: Vec::new(),
        version: None,
        data_elements: Vec::new(),
        loaded_groups: Vec::new(),
        sections: Vec::new(),
        stage: None,
        max_members: None,
        option_combo_limits: None,
        option_combos: Vec::new(),
        old_legends: Vec::new(),
        new_legends: Vec::new(),
    };
    let persisted = w.lock(uid).await?;
    w.can_update(&persisted)?;
    // Java passes over what is not there or not readable
    w.resolve(collection.element, &named).await?;
    let old = w.member_uids(collection, persisted.id).await?;
    let (new, stats) = change.apply(old, collection.index_column.is_some())?;
    if stats.updated + stats.deleted > 0 {
        let changed_members = w.set_collection(collection, persisted.id, &new).await?;
        tx.commit().await.map_err(db)?;
        publish_members(
            invalidation,
            schema,
            collection,
            persisted.id,
            &changed_members,
        )
        .await;
    }
    Ok(json_response(format!(
        r#"{{"httpStatus":"OK","httpStatusCode":200,"status":"OK","response":{{"stats":{{"created":0,"updated":{},"deleted":{},"ignored":{},"total":{}}},"objectReports":[],"status":"OK","responseType":"TypeReport"}}}}"#,
        stats.updated,
        stats.deleted,
        stats.ignored,
        stats.updated + stats.deleted + stats.ignored
    )))
}

fn db(e: sqlx::Error) -> NotPorted {
    tracing::debug!("metadata write: {e}");
    // two writes at the same time: PostgreSQL ends one, which Java then does
    if e.as_database_error().and_then(|e| e.code()).as_deref() == Some("40P01") {
        return NotPorted("database deadlock");
    }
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
    // of what a deletion changes first
    let update_sinks = match operation {
        Operation::Delete | Operation::Create if changes_others(schema, operation) => {
            Sinks::of(&state.config, AuditType::Update).map_err(NotPorted)?
        }
        _ => None,
    };
    if uid.as_deref().is_some_and(|u| !is_valid_uid(u)) {
        return Err(NotPorted("not an object id"));
    }
    if schema.singular == DASHBOARD && operation == Operation::Patch {
        // Jackson refuses to write one as the JSON to patch, as its items are no longer a
        // `BaseIdentifiableObject`
        return Err(NotPorted("patch: an error of Java's"));
    }
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let target = Target::of(schema)?;
    let (acl_user, identity) = acl_user(user)?;
    // `ReportObjectBundleHook`, which then restricts who may change a type
    let jasper = schema.singular == REPORT && !acl_user.superuser;
    if jasper && !state.config.is_disabled(K::JASPER_REPORTS_ENABLED) {
        return Err(NotPorted("Jasper reports enabled"));
    }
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
        username: &identity.username,
        audited: sinks.is_some() || update_sinks.is_some(),
        audits: Vec::new(),
        changed_members: Vec::new(),
        more_changed: Vec::new(),
        option_sets: Vec::new(),
        boundaries: Vec::new(),
        programs: Vec::new(),
        version: None,
        data_elements: Vec::new(),
        loaded_groups: Vec::new(),
        sections: Vec::new(),
        stage: None,
        max_members: max_members(state, schema)?,
        option_combo_limits: option_combo_limits(state, schema)?,
        option_combos: Vec::new(),
        old_legends: Vec::new(),
        new_legends: Vec::new(),
    };
    let (id, uid) = match (uid, given) {
        (None, Some(p)) => w.insert(p).await?,
        (None, None) => return Err(NotPorted("not an object id")),
        (Some(uid), given) => {
            let persisted = w.lock(&uid).await?;
            match (operation, given) {
                (_, Some(p)) => w.update(&persisted, &uid, p, false).await?,
                (Operation::Patch, _) => {
                    let (object, without_attribute_values) = w.members(&persisted).await?;
                    // Java loads null as empty, and audits that as a change of its own
                    if without_attribute_values && w.audited {
                        return Err(NotPorted("metadata audit: attribute values"));
                    }
                    let p = payload(&target, &patched(&target, object, body)?)?;
                    w.update(&persisted, &uid, p, true).await?;
                }
                (Operation::Delete, _) => w.delete(&persisted).await?,
                (Operation::Sharing, _) => w.set_sharing(&persisted, body).await?,
                (Operation::AccessControl, _) => w.set_access_control(&persisted, body).await?,
                _ => w.set_translations(&persisted, body).await?,
            }
            (persisted.id, uid)
        }
    };
    let changed_members = std::mem::take(&mut w.changed_members);
    let more_changed = std::mem::take(&mut w.more_changed);
    let audited = std::mem::take(&mut w.audits);
    let option_sets = std::mem::take(&mut w.option_sets);
    let boundaries = std::mem::take(&mut w.boundaries);
    let programs = std::mem::take(&mut w.programs);
    let version = w.version;
    let data_elements = std::mem::take(&mut w.data_elements);
    let sections = std::mem::take(&mut w.sections);
    let stage = w.stage;
    let (old_legends, new_legends) = (
        std::mem::take(&mut w.old_legends),
        std::mem::take(&mut w.new_legends),
    );
    let mut option_combos = std::mem::take(&mut w.option_combos);
    // as Hibernate writes them
    option_combos.sort_by_key(|combo| match combo.change {
        Change::Insert => 0,
        Change::Update => 1,
        Change::Delete => 2,
    });
    let mut audits = Vec::new();
    for entry in &audited {
        let sinks = if entry.audit_type == operation.audit_type() {
            &sinks
        } else {
            &update_sinks
        };
        let Some(sinks) = sinks else { continue };
        let (target, uid) = match &entry.of {
            Some((target, uid)) => (&**target, uid),
            None => (&target, &uid),
        };
        let audit = Audit {
            audit_type: entry.audit_type,
            created_by: &identity.username,
            klass: &target.schema.klass,
            uid,
            code: entry.code.as_deref(),
            attributes: target.write_type.audit_attributes,
            uid_is_attribute: target.schema.singular != SECTION,
            attribute_values: &entry.attribute_values,
            references: &entry.references,
            data: entry.state.audit_data(target, uid),
        };
        audit.insert(sinks, &mut tx).await.map_err(db)?;
        audits.push((audit, sinks));
    }
    let mut combo_sinks = Vec::new();
    for combo in &option_combos {
        let audit_type = combo.audit_type();
        combo_sinks.push(Sinks::of(&state.config, audit_type).map_err(NotPorted)?);
    }
    for (combo, sinks) in option_combos.iter().zip(&combo_sinks) {
        let Some(sinks) = sinks else { continue };
        let audit = Audit {
            audit_type: combo.audit_type(),
            created_by: &identity.username,
            klass: CATEGORY_OPTION_COMBO,
            uid: &combo.uid,
            code: None,
            attributes: &[],
            uid_is_attribute: true,
            attribute_values: "{}",
            references: &[],
            data: combo.audit_data(&uid),
        };
        audit.insert(sinks, &mut tx).await.map_err(db)?;
        audits.push((audit, sinks));
    }
    tx.commit().await.map_err(db)?;
    for (audit, sinks) in &audits {
        audit.log(sinks);
    }
    invalidation
        .publish(operation.change(), &schema.klass, id)
        .await;
    if let Some(c) = &target.collection {
        publish_members(invalidation, schema, c, id, &changed_members).await;
        if operation == Operation::Delete && target.write_type.members_updated {
            for member in &changed_members {
                let element = &c.element.schema.klass;
                (invalidation.publish(Change::Update, element, *member)).await;
            }
        }
        let element = &c.element.schema.klass;
        for id in old_legends {
            invalidation.publish(Change::Delete, element, id).await;
        }
        for id in new_legends {
            invalidation.publish(Change::Insert, element, id).await;
        }
    }
    for (i, c) in target.more_collections.iter().enumerate() {
        let changed = more_changed.get(i).map_or(&[][..], |m| m);
        publish_members(invalidation, schema, c, id, changed).await;
    }
    if !option_combos.is_empty() {
        let options: std::collections::BTreeSet<i64> = (option_combos.iter())
            .flat_map(|c| c.options.iter().map(|(id, _)| *id))
            .collect();
        let options: Vec<i64> = options.into_iter().collect();
        (invalidation.publish_collection(&schema.klass, "optionCombos", &[id])).await;
        (invalidation.publish_collection(CATEGORY_OPTION, "categoryOptionCombos", &options)).await;
        for combo in &option_combos {
            (invalidation.publish(combo.change, CATEGORY_OPTION_COMBO, combo.id)).await;
        }
    }
    if schema.singular == VALIDATION_RULE {
        // the expressions are in Java's cache by id, and the old ids are not used again
        (invalidation.publish_collection(&schema.klass, LEVELS, &[id])).await;
    }
    if schema.singular == DATA_SET_NOTIFICATION {
        (invalidation.publish_collection(&schema.klass, CHANNELS, &[id])).await;
    }
    if schema.singular == USER_ROLE {
        for (list, ..) in ROLE_TEXTS {
            (invalidation.publish_collection(&schema.klass, list, &[id])).await;
        }
    }
    if schema.singular == PROGRAM_INDICATOR && !programs.is_empty() {
        (invalidation.publish_collection(&schema.klass, BOUNDARIES, &[id])).await;
        for (change, id) in &boundaries {
            invalidation.publish(*change, BOUNDARY_CLASS, *id).await;
        }
        (invalidation.publish_collection(PROGRAM_CLASS, "programIndicators", &programs)).await;
    }
    if let Some(stage) = stage {
        (invalidation.publish(Change::Update, PROGRAM_STAGE_CLASS, stage)).await;
    }
    if schema.singular == PROGRAM && !boundaries.is_empty() {
        (invalidation.publish_collection(&schema.klass, PROGRAM_ATTRIBUTES, &[id])).await;
        for (change, id) in &boundaries {
            (invalidation.publish(*change, PROGRAM_ATTRIBUTE_CLASS, *id)).await;
        }
    }
    if schema.singular == PROGRAM_STAGE && !boundaries.is_empty() {
        (invalidation.publish_collection(&schema.klass, STAGE_ELEMENTS, &[id])).await;
        for (change, id) in &boundaries {
            (invalidation.publish(*change, STAGE_ELEMENT_CLASS, *id)).await;
        }
    }
    if schema.singular == TRACKED_ENTITY_TYPE && !boundaries.is_empty() {
        (invalidation.publish_collection(&schema.klass, TYPE_ATTRIBUTES, &[id])).await;
        for (change, id) in &boundaries {
            (invalidation.publish(*change, TYPE_ATTRIBUTE_CLASS, *id)).await;
        }
    }
    if !sections.is_empty() {
        for id in &sections {
            invalidation
                .publish(Change::Update, SECTION_CLASS, *id)
                .await;
        }
        for list in ["dataElements", "indicators"] {
            (invalidation.publish_collection(SECTION_CLASS, list, &sections)).await;
        }
    }
    if !data_elements.is_empty() {
        (invalidation.publish_collection(&schema.klass, SET_ELEMENTS, &[id])).await;
        (invalidation.publish_collection(DATA_ELEMENT_CLASS, SET_ELEMENTS, &data_elements)).await;
        for (change, id) in &boundaries {
            (invalidation.publish(*change, SET_ELEMENT_CLASS, *id)).await;
        }
    }
    if let Some((id, new)) = version {
        let change = if new { Change::Insert } else { Change::Update };
        invalidation.publish(change, VERSION_CLASS, id).await;
    }
    if let Some((_, _, klass, list)) = PARENT_LISTS.iter().find(|(t, ..)| *t == schema.singular)
        && !programs.is_empty()
    {
        (invalidation.publish_collection(klass, list, &programs)).await;
    }
    if schema.singular == ORGANISATION_UNIT && !programs.is_empty() {
        (invalidation.publish_collection(ORGANISATION_UNIT_CLASS, "children", &programs)).await;
    }
    if schema.singular == PROGRAM_RULE_ACTION {
        (invalidation.publish_collection(PROGRAM_RULE_CLASS, "programRuleActions", &programs))
            .await;
    }
    for id in option_sets {
        (invalidation.publish(Change::Update, OPTION_SET_CLASS, id)).await;
        (invalidation.publish_collection(OPTION_SET_CLASS, "options", &[id])).await;
    }
    Ok(answer(operation, schema, &uid, parts))
}

/// Addresses `ValidationUtils#emailIsValid` is sure to accept. It knows more, all domains among it.
fn is_plain_email(text: &str) -> bool {
    let word = |s: &str, more: &str| {
        let plain = |c: char| c.is_ascii_alphanumeric();
        s.len() < 64
            && s.starts_with(plain)
            && s.ends_with(plain)
            && s.chars().all(|c| plain(c) || more.contains(c))
    };
    let Some((name, domain)) = text.split_once('@') else {
        return false;
    };
    let Some((domain, top)) = domain.rsplit_once('.') else {
        return false;
    };
    word(name, ".-_")
        && !name.contains("..")
        && domain.split('.').all(|label| word(label, "-"))
        && ["com", "org", "net", "int", "gov", "edu"].contains(&top)
}

/// `DocumentObjectBundleHook#URL_PATTERN`
fn is_document_url(url: &str) -> bool {
    let rest = (url.strip_prefix("http://")).or_else(|| url.strip_prefix("https://"));
    let last = |c: char| c.is_ascii_alphanumeric() || "-+&@#/%=~_|".contains(c);
    rest.is_some_and(|rest| {
        rest.ends_with(last) && rest.chars().all(|c| last(c) || "?!:,.;".contains(c))
    })
}

/// `CategoryService#validate`, which the endpoints for single members do not ask.
fn max_members(state: &AppState, schema: &RegisteredSchema) -> Result<Option<usize>, NotPorted> {
    if schema.singular != CATEGORY {
        return Ok(None);
    }
    (state.config)
        .get_int_property(K::METADATA_CATEGORIES_MAX_OPTIONS)
        .ok()
        .and_then(|max| usize::try_from(max).ok())
        .map(Some)
        .ok_or(NotPorted("maximum of category options"))
}

/// Of a category combo.
#[derive(Clone, Copy)]
struct OptionComboLimits {
    categories: usize,
    /// Of each category.
    options: usize,
    combinations: usize,
}

/// `CategoryService#validate`.
fn option_combo_limits(
    state: &AppState,
    schema: &RegisteredSchema,
) -> Result<Option<OptionComboLimits>, NotPorted> {
    if schema.singular != CATEGORY_COMBO_TYPE {
        return Ok(None);
    }
    let limit = |key| {
        (state.config.get_int_property(key).ok())
            .and_then(|max| usize::try_from(max).ok())
            .ok_or(NotPorted("maximum of category combos"))
    };
    Ok(Some(OptionComboLimits {
        categories: limit(K::METADATA_CATEGORIES_MAX_PER_COMBO)?,
        options: limit(K::METADATA_CATEGORIES_MAX_OPTIONS)?,
        combinations: limit(K::METADATA_CATEGORIES_MAX_COMBINATIONS)?,
    }))
}

/// Whether the write also audits an update of something else.
fn changes_others(schema: &RegisteredSchema, operation: Operation) -> bool {
    operation == Operation::Delete || schema.singular == OPTION
}

/// Tells Java about an object's collection, and the elements added to it or taken from it.
async fn publish_members(
    invalidation: &CacheInvalidation,
    schema: &RegisteredSchema,
    c: &Collection,
    id: i64,
    changed_members: &[i64],
) {
    (invalidation.publish_collection(&schema.klass, c.field, &[id])).await;
    if let [first, ..] = changed_members {
        let element = &c.element.schema.klass;
        if let Some(inverse) = c.inverse {
            (invalidation.publish_collection(element, inverse, changed_members)).await;
        }
        // for the cached queries of the class
        invalidation.publish(Change::Update, element, *first).await;
    }
}

fn acl_user(user: &CurrentUser) -> Result<(dhis_acl::User<'_>, &Identity), NotPorted> {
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
    Ok((acl_user, identity))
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
        Operation::AccessControl => {
            return json_response(
                r#"{"httpStatus":"OK","httpStatusCode":200,"status":"OK","message":"Access control set"}"#
                    .to_string(),
            );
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
            // Java writes a type without an endpoint as `/apinull/…`
            schema.relative_api_endpoint.as_deref().unwrap_or("null")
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
    /// `None` when Java does not load them for the operation.
    members: Option<Vec<String>>,
    /// Loaded when the members are.
    more_members: MoreMembers,
    /// Of the period boundaries or the attributes of a type, which Java loads with the members.
    boundaries: Vec<String>,
    /// Of the collections, Java has loaded the members only.
    only_members: bool,
    /// It is deleted: Java has not loaded its delivery channels, and names its constants.
    deleted: bool,
    /// How many organisation unit levels, loaded with the members too.
    levels: usize,
    /// How many of each of [`ROLE_TEXTS`], the same.
    role_texts: [usize; 2],
    /// The authorities of a role as Java shows them where it has loaded those alone.
    only_authorities: Option<Value>,
    /// When only the sharing changes, Java has the period type's id to show.
    period_type: Option<i32>,
    /// `None`: null in the database, which is a change for every update.
    attribute_values: Option<AttributeValues>,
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
            || self.attributes() != other.attributes()
    }

    /// Which attributes have a value. Hibernate does not see that a value itself has changed.
    fn attributes(&self) -> Option<Vec<&String>> {
        (self.attribute_values.as_ref()).map(|values| values.keys().collect())
    }

    fn code(&self) -> Option<&str> {
        match self.values.get("code") {
            Some(Stored::Text(code)) => code.as_deref(),
            _ => None,
        }
    }

    /// `AbstractHibernateListener#createAuditEntry`: what is set, by field name.
    fn audit_data(&self, target: &Target, uid: &str) -> BTreeMap<String, String> {
        let mut data = BTreeMap::from([("uid".to_string(), json::string_literal(uid))]);
        if target.has("translations") {
            let translations = Value::from(self.translations.clone());
            data.insert("translations".into(), translations.to_string());
        }
        if target.has("attributeValues") {
            // Java writes the values of this one as empty objects
            let values: Vec<String> = (self.attribute_values.iter().flatten())
                .map(|(uid, _)| format!(r#"{{"{uid}":{{}}}}"#))
                .collect();
            data.insert("attributeValues".into(), format!("[{}]", values.join(",")));
        }
        for (p, _) in (target.only_empty.iter()).filter(|(p, m)| p.collection && m.column.is_some())
        {
            data.insert(p.field_name.clone().unwrap_or_default(), "[]".into());
        }
        if target.has("sharing") {
            data.insert("sharing".into(), sharing_json(&self.sharing).to_string());
        }
        if self.members.is_some() && !self.only_members {
            // `clearEmbeddedObjects` has emptied them
            for name in &target.embedded {
                data.insert(name.to_string(), "[]".into());
            }
            for (p, _) in target.only_empty.iter().filter(|(p, _)| p.collection) {
                let name = p.field_name.as_deref().unwrap_or(&p.name);
                data.insert(name.into(), "[]".into());
            }
        }
        if self.members.is_some() && target.schema.singular == PROGRAM_INDICATOR {
            let uids = serde_json::json!(self.boundaries);
            data.insert(BOUNDARIES.into(), uids.to_string());
        }
        if self.members.is_some() && target.schema.singular == TRACKED_ENTITY_TYPE {
            let uids = serde_json::json!(self.boundaries);
            data.insert(TYPE_ATTRIBUTES.into(), uids.to_string());
        }
        if self.members.is_some() && target.schema.singular == PROGRAM {
            let uids = serde_json::json!(self.boundaries);
            data.insert(PROGRAM_ATTRIBUTES.into(), uids.to_string());
        }
        if self.members.is_some() && target.schema.singular == PROGRAM_STAGE {
            let uids = serde_json::json!(self.boundaries);
            data.insert(STAGE_ELEMENTS.into(), uids.to_string());
        }
        if self.members.is_some() && target.schema.singular == DATA_SET {
            data.insert(
                SET_ELEMENTS.into(),
                format!("[{}]", self.boundaries.join(",")),
            );
        }
        if self.members.is_some() && target.schema.singular == VALIDATION_RULE {
            let levels = vec!["{}"; self.levels].join(",");
            data.insert(LEVELS.into(), format!("[{levels}]"));
        }
        if let Some(authorities) = &self.only_authorities {
            data.insert(ROLE_TEXTS[0].0.into(), authorities.to_string());
        }
        if self.members.is_some() && target.schema.singular == USER_ROLE && !self.deleted {
            for ((name, ..), n) in ROLE_TEXTS.iter().zip(self.role_texts) {
                data.insert(name.to_string(), format!("[{}]", vec!["{}"; n].join(",")));
            }
        }
        if self.members.is_some()
            && target.schema.singular == DATA_SET_NOTIFICATION
            && !self.deleted
        {
            let channels = vec!["{}"; self.levels].join(",");
            data.insert(CHANNELS.into(), format!("[{channels}]"));
        }
        if let (Some(c), Some(members)) = (&target.collection, &self.members) {
            data.insert(c.field.into(), serde_json::json!(members).to_string());
            for c in &target.more_collections {
                let members = self.more_members.get(c.field).map_or(&[][..], |m| m);
                data.insert(c.field.into(), serde_json::json!(members).to_string());
            }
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
        if let Some(Stored::Text(Some(path))) = self.values.get(UNIT_PATH) {
            let level = path.matches('/').count();
            data.insert(UNIT_PATH.into(), json::string_literal(path));
            data.insert("hierarchyLevel".into(), level.to_string());
        }
        for f in &target.fields {
            let value = match self.values.get(f.name) {
                Some(Stored::Text(Some(_))) if f.kind == Column::PeriodType => {
                    (self.period_type).map_or("{}".into(), |id| format!(r#"{{"id":{id}}}"#))
                }
                Some(Stored::Row(id)) => format!(r#"{{"id":{id}}}"#),
                Some(Stored::Double(n)) => json::double_to_string(*n),
                Some(Stored::Int(n)) => n.to_string(),
                Some(Stored::Bool(b)) => b.to_string(),
                Some(Stored::Json(_)) if target.write_type.style_not_audited => continue,
                // the serializer of the audits knows no property of a constant
                Some(Stored::Json(Value::Array(v)))
                    if matches!(
                        f.kind,
                        Column::Constants | Column::Operators | Column::Texts
                    ) && !self.deleted =>
                {
                    format!("[{}]", vec!["{}"; v.len()].join(","))
                }
                Some(Stored::Json(v)) => v.to_string(),
                Some(Stored::Date(day)) => format!(r#""{day}T00:00:00.000""#),
                // TrimNameEventListener, and the trigger trg_trim_name for the row
                Some(Stored::Text(Some(s)))
                    if f.name == "name" && target.schema.singular != EVENT_FILTER =>
                {
                    json::string_literal(s.trim_matches([' ', '\t', '\n', '\r', '\x0c', '\x0b']))
                }
                Some(Stored::Text(Some(s)) | Stored::Reference(Some(s))) => json::string_literal(s),
                _ => continue,
            };
            let name = f.property.field_name.as_deref().unwrap_or(f.name);
            data.insert(name.into(), value);
        }
        data
    }
}

/// An audit to write.
struct Entry {
    audit_type: AuditType,
    state: ObjectState,
    /// Taken from the object itself, as it is in the end, not from the state.
    code: Option<String>,
    attribute_values: String,
    /// The single references, by property and uid.
    references: Vec<(&'static str, String)>,
    /// The object, if it is not the one that is written.
    of: Option<(Arc<Target>, String)>,
}

impl Entry {
    fn new(audit_type: AuditType, state: ObjectState, object: &ObjectState) -> Self {
        Self {
            audit_type,
            code: object.code().map(str::to_string),
            attribute_values: attribute_values_json(
                object.attribute_values.as_ref().unwrap_or(&BTreeMap::new()),
            ),
            references: (object.values.iter())
                .filter_map(|(name, value)| match value {
                    Stored::Reference(Some(uid)) => Some((*name, uid.clone())),
                    _ => None,
                })
                .collect(),
            state,
            of: None,
        }
    }
}

/// The higher version counts; if nobody has raised it, Java does.
fn next_version(stored: i32, given: i32) -> Option<i32> {
    match stored == given {
        true => given.checked_add(1),
        false => Some(stored.max(given)),
    }
}

/// An option combo of the category combo that is written.
struct StoredOptionCombo {
    id: i64,
    uid: String,
    name: String,
    created: String,
    last_updated: String,
    last_updated_by: Option<String>,
    /// Without a code, translations or attribute values.
    plain: bool,
    option_ids: Vec<i64>,
    option_uids: Vec<String>,
}

impl sqlx::FromRow<'_, sqlx::postgres::PgRow> for StoredOptionCombo {
    fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row as _;
        Ok(Self {
            id: row.try_get("id")?,
            uid: row.try_get("uid")?,
            name: row.try_get("name")?,
            created: row.try_get("created")?,
            last_updated: row.try_get("last_updated")?,
            last_updated_by: row.try_get("last_updated_by")?,
            plain: row.try_get("plain")?,
            option_ids: row.try_get("option_ids")?,
            option_uids: row.try_get("option_uids")?,
        })
    }
}

/// An option combo that is made, renamed or deleted.
struct OptionCombo {
    change: Change,
    id: i64,
    uid: String,
    name: String,
    /// Its options, by id and uid.
    options: Vec<(i64, String)>,
    created: String,
    last_updated: String,
    /// A user's uid.
    last_updated_by: String,
}

impl OptionCombo {
    fn audit_type(&self) -> AuditType {
        match self.change {
            Change::Insert => AuditType::Create,
            Change::Update => AuditType::Update,
            Change::Delete => AuditType::Delete,
        }
    }

    fn audit_data(&self, category_combo: &str) -> BTreeMap<String, String> {
        let options: Vec<&String> = self.options.iter().map(|(_, uid)| uid).collect();
        let text = json::string_literal;
        [
            ("uid", text(&self.uid)),
            ("name", text(&self.name)),
            ("created", text(&self.created)),
            ("lastUpdated", text(&self.last_updated)),
            ("lastUpdatedBy", text(&self.last_updated_by)),
            ("categoryCombo", text(category_combo)),
            ("categoryOptions", serde_json::json!(options).to_string()),
            ("ignoreApproval", "false".into()),
            ("translations", "[]".into()),
            ("attributeValues", "[]".into()),
        ]
        .map(|(name, value)| (name.to_string(), value))
        .into()
    }
}

/// A category option by id, uid and name.
type CategoryOption = (i64, String, String);
/// The position of a category and one of its options, if it has any.
type PositionedOption = (i32, Option<i64>, Option<String>, Option<String>);

/// `CategoryCombo#generateOptionCombosSet`: one option of each category, with the name of the
/// combination. What is out of the ordinary is Java's to judge.
fn combinations(
    categories: &[Vec<CategoryOption>],
    max: usize,
) -> Result<Vec<(String, Vec<&CategoryOption>)>, NotPorted> {
    let mut seen = std::collections::HashSet::new();
    if !categories.iter().flatten().all(|(id, ..)| seen.insert(id)) {
        return Err(NotPorted("option in several categories"));
    }
    if categories.is_empty() {
        return Ok(Vec::new());
    }
    let mut all: Vec<Vec<&CategoryOption>> = vec![Vec::new()];
    for options in categories {
        if options.is_empty() {
            return Err(NotPorted("category without options"));
        }
        if all.len().saturating_mul(options.len()) > max {
            return Err(NotPorted("too many option combos"));
        }
        all = (all.iter())
            .flat_map(|start| options.iter().map(|o| [&start[..], &[o]].concat()))
            .collect();
    }
    (all.into_iter())
        .map(|options| {
            let names: Vec<&str> = options.iter().map(|(.., name)| name.as_str()).collect();
            let name = names.join(", ");
            // cut there, and the trigger trims what is stored
            if name.encode_utf16().count() > 255 || name.trim() != name {
                return Err(NotPorted("name of an option combo"));
            }
            Ok((name, options))
        })
        .collect()
}

/// The set of an option that is written.
struct OptionSet {
    target: Arc<Target>,
    id: i64,
    uid: String,
    state: ObjectState,
    /// The one given for the option.
    position: Option<i32>,
    /// Those of its options.
    positions: Vec<Option<i32>>,
}

impl OptionSet {
    /// `OptionSet#addOption`: without a position it comes last, although 0 is stored.
    fn add(&mut self, option: String) {
        let last = self.positions.len();
        let index = self.position.map_or(last, |position| {
            let after = |p: &Option<i32>| p.is_none_or(|p| p > position);
            self.positions.iter().position(after).unwrap_or(last)
        });
        if let Some(options) = &mut self.state.members {
            options.insert(index, option);
        }
    }
}

/// One write: its transaction, the type and the current user.
struct Writer<'a> {
    tx: &'a mut PgConnection,
    target: &'a Target,
    user: &'a dhis_acl::User<'a>,
    username: &'a str,
    /// Whether what is written has to be audited.
    audited: bool,
    /// What to audit, in this order.
    audits: Vec<Entry>,
    /// The ids of the elements added to or taken from the collection.
    changed_members: Vec<i64>,
    /// The same for each of [`Target::more_collections`].
    more_changed: Vec<Vec<i64>>,
    /// The ids of the option sets an option was or is in: Java caches their options.
    option_sets: Vec<i64>,
    /// The period boundaries, or attributes of a type, that are gone and those in their place.
    boundaries: Vec<(Change, i64)>,
    /// The programs whose indicators have changed, the program rules whose actions have, or the
    /// organisation units whose children have: Java caches these lists.
    programs: Vec<i64>,
    /// The row of `version` that was written, and whether it is new.
    version: Option<(i64, bool)>,
    /// The data elements that are or were in a data set: Java caches the sets of each.
    data_elements: Vec<i64>,
    /// The sections of a data set that have been saved with it.
    sections: Vec<i64>,
    /// The stage of an event program that has been saved with it.
    stage: Option<i64>,
    /// User groups Java has loaded before it changes the object: it audits references to those.
    loaded_groups: Vec<String>,
    max_members: Option<usize>,
    /// The ids of the legends that are gone and of those in their place.
    old_legends: Vec<i64>,
    new_legends: Vec<i64>,
    option_combo_limits: Option<OptionComboLimits>,
    /// Those of a category combo that changed.
    option_combos: Vec<OptionCombo>,
}

impl Writer<'_> {
    /// A writer of another type in the same transaction.
    fn of<'b>(&'b mut self, target: &'b Target) -> Writer<'b> {
        Writer {
            tx: &mut *self.tx,
            target,
            user: self.user,
            username: self.username,
            audited: self.audited,
            audits: Vec::new(),
            changed_members: Vec::new(),
            more_changed: Vec::new(),
            option_sets: Vec::new(),
            boundaries: Vec::new(),
            programs: Vec::new(),
            version: None,
            data_elements: Vec::new(),
            loaded_groups: Vec::new(),
            sections: Vec::new(),
            stage: None,
            max_members: None,
            option_combo_limits: None,
            option_combos: Vec::new(),
            old_legends: Vec::new(),
            new_legends: Vec::new(),
        }
    }

    fn audit(&mut self, audit_type: AuditType, state: ObjectState) {
        let object = state.clone();
        self.audits.push(Entry::new(audit_type, state, &object));
    }

    /// `getEntity`: the object, if the user can read it; locked until the transaction ends.
    async fn lock(&mut self, uid: &str) -> Result<Persisted, NotPorted> {
        let persisted = self.lock_unchecked(uid).await?;
        if !dhis_acl::can_read(self.user, self.target.schema, &persisted.sharing) {
            return Err(NotPorted("object not found"));
        }
        Ok(persisted)
    }

    /// [`Self::lock`], whoever may read the object.
    async fn lock_unchecked(&mut self, uid: &str) -> Result<Persisted, NotPorted> {
        let persisted = self.lock_with_any(uid).await?;
        self.check_only_empty(persisted.id).await?;
        Ok(persisted)
    }

    /// Even if it has something Rust does not write, which therefore has to stay as it is.
    async fn lock_with_any(&mut self, uid: &str) -> Result<Persisted, NotPorted> {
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
        Ok(Persisted {
            id,
            sharing,
            creator,
        })
    }

    /// That the object has nothing Rust does not write.
    async fn check_only_empty(&mut self, id: i64) -> Result<(), NotPorted> {
        let id_column = self.target.id_column;
        for (_, mapped) in &self.target.only_empty {
            let bad = NotPorted("property mapping");
            let (table, key, more) = match (mapped.column.as_deref(), mapped.table.as_deref()) {
                (Some(column), None) => (
                    self.target.table,
                    id_column,
                    format!(" and {column} is not null and {column}::text <> '[]'"),
                ),
                (None, Some(table)) => {
                    let key = mapped.key_column.as_deref().ok_or(bad)?;
                    (table, key, String::new())
                }
                // rows of their own
                (None, None) => {
                    let klass = mapped.element_class.as_deref().ok_or(bad)?;
                    let table = hibernate::entity(klass).and_then(|e| e.table.as_deref());
                    let key = mapped.key_column.as_deref().ok_or(bad)?;
                    (table.ok_or(bad)?, key, String::new())
                }
                _ => return Err(bad),
            };
            let sql = format!("select exists(select 1 from {table} where {key} = $1{more})");
            let found: bool = sqlx::query_scalar(AssertSqlSafe(sql))
                .bind(id)
                .fetch_one(&mut *self.tx)
                .await
                .map_err(db)?;
            if found {
                return Err(NotPorted("stored: property"));
            }
        }
        Ok(())
    }

    /// `DefaultPreheatService#connectReferences`: the default where no category combo is given.
    async fn is_default(
        &mut self,
        p: &Property,
        value: Option<&Stored>,
    ) -> Result<bool, NotPorted> {
        let (Some(table), Some(Stored::Reference(Some(uid)))) = (default_table(p), value) else {
            return Ok(false);
        };
        let sql = format!("select name = 'default' from {table} where uid = $1");
        let found: Option<bool> = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(uid)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
        Ok(found == Some(true))
    }

    async fn default_category_combo(&mut self, payload: &mut Payload) -> Result<(), NotPorted> {
        for f in &self.target.fields {
            let (Some(table), Some(Stored::Reference(None))) =
                (default_table(f.property), payload.values.get(f.name))
            else {
                continue;
            };
            let sql = format!("select uid from {table} where name = 'default'");
            let uids: Vec<String> = sqlx::query_scalar(AssertSqlSafe(sql))
                .fetch_all(&mut *self.tx)
                .await
                .map_err(db)?;
            let [uid] = &uids[..] else {
                return Err(NotPorted("default category combo"));
            };
            let uid = Stored::Reference(Some(uid.clone()));
            payload.values.insert(f.name, uid);
        }
        Ok(())
    }

    /// `validateDateElement` and `DataElementObjectBundleHook`. Java also lets a value type change
    /// if there are no data.
    async fn check_data_element(
        &mut self,
        payload: &Payload,
        persisted: Option<&Persisted>,
    ) -> Result<(), NotPorted> {
        if self.target.schema.singular != DATA_ELEMENT {
            return Ok(());
        }
        let Some(Stored::Text(Some(value_type))) = payload.values.get("valueType") else {
            return Err(NotPorted("payload: value type"));
        };
        if value_type == "MULTI_TEXT" {
            return Err(NotPorted("payload: multiple options"));
        }
        if let Some(Stored::Reference(Some(option_set))) = payload.values.get("optionSet") {
            let of_options: Option<Option<String>> =
                sqlx::query_scalar("select valuetype from optionset where uid = $1")
                    .bind(option_set)
                    .fetch_optional(&mut *self.tx)
                    .await
                    .map_err(db)?;
            if of_options.flatten().as_ref() != Some(value_type) {
                return Err(NotPorted("payload: value type of the option set"));
            }
        }
        if let Some(persisted) = persisted {
            let stored: Option<String> =
                sqlx::query_scalar("select valuetype from dataelement where dataelementid = $1")
                    .bind(persisted.id)
                    .fetch_one(&mut *self.tx)
                    .await
                    .map_err(db)?;
            if stored.as_ref() != Some(value_type) {
                return Err(NotPorted("value type changed"));
            }
        }
        Ok(())
    }

    /// `ProgramRuleVariableObjectBundleHook`: the source decides which of the references are kept,
    /// and the value type is that of the data element or attribute.
    async fn check_rule_variable(
        &mut self,
        payload: &mut Payload,
        uid: &str,
    ) -> Result<(), NotPorted> {
        if self.target.schema.singular != PROGRAM_RULE_VARIABLE {
            return Ok(());
        }
        let text = |name| match payload.values.get(name) {
            Some(Stored::Text(Some(s))) => Ok(s.clone()),
            _ => Err(NotPorted("payload: required property missing")),
        };
        let reference = |name: &'static str| match payload.values.get(name) {
            Some(Stored::Reference(Some(uid))) => Ok(uid.clone()),
            _ => Err(NotPorted("payload: required property missing")),
        };
        let (name, program) = (text("name")?, reference("program")?);
        if name
            .split_whitespace()
            .any(|w| ["and", "or", "not"].contains(&w))
        {
            return Err(NotPorted("payload: keyword in the name"));
        }
        let taken: bool = sqlx::query_scalar(
            "select exists (select 1 from programrulevariable v join program p using (programid) \
             where v.name = $1 and p.uid = $2 and v.uid <> $3)",
        )
        .bind(&name)
        .bind(&program)
        .bind(uid)
        .fetch_one(&mut *self.tx)
        .await
        .map_err(db)?;
        if taken {
            return Err(NotPorted("payload: name exists in the program"));
        }
        let (dropped, of): (&[&'static str], _) =
            match text("programRuleVariableSourceType")?.as_str() {
                "CALCULATED_VALUE" => {
                    text("valueType")?;
                    (
                        &["trackedEntityAttribute", "dataElement", "programStage"],
                        None,
                    )
                }
                "DATAELEMENT_CURRENT_EVENT"
                | "DATAELEMENT_NEWEST_EVENT_PROGRAM"
                | "DATAELEMENT_PREVIOUS_EVENT" => (
                    &["trackedEntityAttribute", "programStage"],
                    Some(("dataelement", reference("dataElement")?)),
                ),
                "DATAELEMENT_NEWEST_EVENT_PROGRAM_STAGE" => {
                    reference("dataElement")?;
                    reference("programStage")?;
                    text("valueType")?;
                    (&["trackedEntityAttribute"], None)
                }
                "TEI_ATTRIBUTE" => (
                    &["dataElement", "programStage"],
                    Some((
                        "trackedentityattribute",
                        reference("trackedEntityAttribute")?,
                    )),
                ),
                _ => return Err(NotPorted("payload: source of the variable")),
            };
        // they have to exist all the same
        self.reference_ids(&payload.values).await?;
        for name in dropped {
            payload.values.insert(name, Stored::Reference(None));
        }
        if let Some((table, of)) = of {
            let sql = format!("select valuetype from {table} where uid = $1");
            let value_type: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(of)
                .fetch_optional(&mut *self.tx)
                .await
                .map_err(db)?
                .flatten();
            let value_type = value_type.ok_or(NotPorted("payload: reference not found"))?;
            (payload.values).insert("valueType", Stored::Text(Some(value_type)));
        }
        Ok(())
    }

    /// `ProgramRuleObjectBundleHook`
    async fn check_rule(&mut self, payload: &Payload, uid: &str) -> Result<(), NotPorted> {
        if self.target.schema.singular != PROGRAM_RULE {
            return Ok(());
        }
        let (Some(Stored::Text(Some(name))), Some(Stored::Reference(Some(program)))) =
            (payload.values.get("name"), payload.values.get("program"))
        else {
            return Err(NotPorted("payload: required property missing"));
        };
        let names: Vec<String> = sqlx::query_scalar(
            "select r.name from programrule r join program p using (programid) \
             where p.uid = $1 and r.uid <> $2",
        )
        .bind(program)
        .bind(uid)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db)?;
        // String#equalsIgnoreCase, and more: then Java decides
        let lower = name.trim().to_lowercase();
        if names.iter().any(|n| n.trim().to_lowercase() == lower) {
            return Err(NotPorted("payload: name exists in the program"));
        }
        Ok(())
    }

    /// `ProgramRuleActionObjectBundleHook`: the kind of an action decides what it must refer to.
    async fn check_rule_action(
        &mut self,
        payload: &Payload,
        persisted: Option<&Persisted>,
    ) -> Result<(), NotPorted> {
        if self.target.schema.singular != PROGRAM_RULE_ACTION {
            return Ok(());
        }
        let reference = |name: &'static str| match payload.values.get(name) {
            Some(Stored::Reference(uid)) => uid.as_deref(),
            _ => None,
        };
        let has = |name: &'static str| reference(name).is_some();
        let text = |name| match payload.values.get(name) {
            Some(Stored::Text(Some(text))) => Some(text.as_str()),
            _ => None,
        };
        let missing = NotPorted("payload: required property missing");
        let rule = reference("programRule").ok_or(missing)?;
        let rule: Option<(i64, i64, String)> = sqlx::query_as(
            "select r.programruleid, p.programid, p.type from programrule r \
             join program p using (programid) where r.uid = $1",
        )
        .bind(rule)
        .fetch_optional(&mut *self.tx)
        .await
        .map_err(db)?;
        let (rule, program, program_type) = rule.ok_or(NotPorted("payload: unknown reference"))?;
        self.programs.push(rule);
        if let Some(persisted) = persisted {
            let before: Option<i64> = sqlx::query_scalar(
                "select programruleid from programruleaction where programruleactionid = $1",
            )
            .bind(persisted.id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
            self.programs
                .extend(before.filter(|before| *before != rule));
        }
        let none_of = |names: &[&'static str]| !names.iter().any(|name| has(name));
        let (valid, of_program) = match text("programRuleActionType").ok_or(missing)? {
            "DISPLAYTEXT"
            | "DISPLAYKEYVALUEPAIR"
            | "WARNINGONCOMPLETE"
            | "ERRORONCOMPLETE"
            | "SHOWWARNING"
            | "SHOWERROR" => (true, false),
            "ASSIGN" => {
                let content = text("content").is_some_and(|c| !c.trim().is_empty());
                (
                    has("dataElement") || has("trackedEntityAttribute") || content,
                    false,
                )
            }
            "CREATEEVENT" | "HIDEFIELD" | "SETMANDATORYFIELD" => (true, true),
            "HIDEOPTION" => (
                has("option") && none_of(&["programStage", "optionGroup", "programStageSection"]),
                true,
            ),
            "SHOWOPTIONGROUP" | "HIDEOPTIONGROUP" => (
                has("optionGroup") && none_of(&["option", "programStage", "programStageSection"]),
                true,
            ),
            "HIDESECTION" => (
                has("programStageSection")
                    && none_of(&["dataElement", "option", "optionGroup", "programStage"]),
                false,
            ),
            "HIDEPROGRAMSTAGE" => (
                has("programStage")
                    && none_of(&[
                        "dataElement",
                        "option",
                        "optionGroup",
                        "programStageSection",
                    ]),
                false,
            ),
            "SCHEDULEEVENT" => {
                let stage = reference("programStage").ok_or(missing)?;
                let in_program = sqlx::query_scalar(
                    "select exists (select 1 from programstage where uid = $1 and programid = $2)",
                )
                .bind(stage)
                .bind(program)
                .fetch_one(&mut *self.tx)
                .await
                .map_err(db)?;
                (in_program && program_type == "WITH_REGISTRATION", false)
            }
            // those with a notification template
            _ => return Err(NotPorted("payload: kind of action")),
        };
        if !valid {
            return Err(NotPorted("payload: references of the action"));
        }
        if of_program {
            let (sql, uid) = match (
                reference("dataElement"),
                reference("trackedEntityAttribute"),
            ) {
                (Some(uid), _) => (
                    "select exists (select 1 from programstage s \
                     join programstagedataelement using (programstageid) \
                     join dataelement d using (dataelementid) where s.programid = $1 and d.uid = $2)",
                    uid,
                ),
                (None, Some(uid)) => (
                    "select exists (select 1 from program_attributes a \
                     join trackedentityattribute t using (trackedentityattributeid) \
                     where a.programid = $1 and t.uid = $2)",
                    uid,
                ),
                (None, None) => return Err(missing),
            };
            let used: bool = sqlx::query_scalar(sql)
                .bind(program)
                .bind(uid)
                .fetch_one(&mut *self.tx)
                .await
                .map_err(db)?;
            if !used {
                return Err(NotPorted("payload: not in the program"));
            }
        }
        Ok(())
    }

    async fn unit_path(&mut self, id: i64) -> Result<String, NotPorted> {
        sqlx::query_scalar("select path from organisationunit where organisationunitid = $1")
            .bind(id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)
    }

    /// `OrganisationUnitObjectBundleHook`. Java moves units: it asks for other rights then.
    async fn check_organisation_unit(
        &mut self,
        payload: &mut Payload,
        uid: &str,
        persisted: Option<&Persisted>,
    ) -> Result<(), NotPorted> {
        if self.target.schema.singular != ORGANISATION_UNIT {
            return Ok(());
        }
        let day = |name| match payload.values.get(name) {
            Some(Stored::Date(day)) => Some(day.as_str()),
            _ => None,
        };
        let opening = day("openingDate").ok_or(NotPorted("payload: required property missing"))?;
        if day("closedDate").is_some_and(|closed| closed < opening) {
            return Err(NotPorted("payload: closed before it opens"));
        }
        let parent = match payload.values.get("parent") {
            Some(Stored::Reference(Some(uid))) => {
                let id: Option<i64> = sqlx::query_scalar(
                    "select organisationunitid from organisationunit where uid = $1",
                )
                .bind(uid)
                .fetch_optional(&mut *self.tx)
                .await
                .map_err(db)?;
                Some(id.ok_or(NotPorted("payload: unknown reference"))?)
            }
            _ => None,
        };
        if let Some(persisted) = persisted {
            let before: Option<i64> = sqlx::query_scalar(
                "select parentid from organisationunit where organisationunitid = $1",
            )
            .bind(persisted.id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
            if before != parent {
                return Err(NotPorted("organisation unit moved"));
            }
        } else {
            self.programs.extend(parent);
        }
        let path = match (persisted, parent) {
            (Some(persisted), _) => self.unit_path(persisted.id).await?,
            (None, Some(parent)) => format!("{}/{uid}", self.unit_path(parent).await?),
            (None, None) => format!("/{uid}"),
        };
        let given = (payload.values).insert(UNIT_PATH, Stored::Text(Some(path.clone())));
        if let Some(Stored::Text(Some(given))) = given
            && given != path
        {
            return Err(NotPorted("payload: path"));
        }
        // `VersionService#updateVersion`, after every change but those of sharing and translations
        let version: (i64, bool) = sqlx::query_as(
            "insert into version (versionid, versionkey, versionvalue) \
             values (nextval('hibernate_sequence'), $1, $2) on conflict (versionkey) \
             do update set versionvalue = excluded.versionvalue returning versionid, xmax = 0",
        )
        .bind(ORGANISATION_UNIT)
        .bind(uuid::Uuid::new_v4().to_string())
        .fetch_one(&mut *self.tx)
        .await
        .map_err(db)?;
        self.version = Some(version);
        Ok(())
    }

    /// `TrackedEntityAttributeObjectBundleHook`. The pattern of generated values is Java's to read.
    async fn check_tracked_entity_attribute(
        &mut self,
        payload: &Payload,
        persisted: Option<&Persisted>,
    ) -> Result<(), NotPorted> {
        if self.target.schema.singular != TRACKED_ENTITY_ATTRIBUTE {
            return Ok(());
        }
        if payload.values.get("generated") != Some(&Stored::Bool(false)) {
            return Err(NotPorted("payload: generated values"));
        }
        if let Some(Stored::Text(Some(preferred))) = payload.values.get("preferredSearchOperator") {
            let blocked = match payload.values.get(BLOCKED_OPERATORS) {
                Some(Stored::Json(Value::Array(o))) => o.iter().any(|o| o == preferred),
                _ => true,
            };
            if blocked || !TRACKER_OPERATORS.contains(&preferred.as_str()) {
                return Err(NotPorted("payload: search operator"));
            }
        }
        if let Some(persisted) = persisted {
            let generated: bool = sqlx::query_scalar(
                "select coalesce(generated, false) or textpattern is not null \
                 from trackedentityattribute where trackedentityattributeid = $1",
            )
            .bind(persisted.id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
            if generated {
                return Err(NotPorted("stored: generated values"));
            }
        }
        Ok(())
    }

    /// `DocumentObjectBundleHook`. One that is not external is a file, which Java marks as used.
    fn check_document(&self, payload: &Payload) -> Result<(), NotPorted> {
        if self.target.schema.singular != DOCUMENT {
            return Ok(());
        }
        if payload.values.get("external") != Some(&Stored::Bool(true)) {
            return Err(NotPorted("payload: file of a document"));
        }
        match payload.values.get("url") {
            Some(Stored::Text(Some(url))) if is_document_url(url) => Ok(()),
            _ => Err(NotPorted("payload: url")),
        }
    }

    /// `VersionedObjectObjectBundleHook#preUpdate` and `OptionService#validateOptionSet`.
    async fn check_option_set(
        &mut self,
        payload: &mut Payload,
        persisted: Option<&Persisted>,
    ) -> Result<(), NotPorted> {
        if self.target.schema.singular != OPTION_SET {
            return Ok(());
        }
        let value_type = payload.values.get("valueType");
        if value_type == Some(&Stored::Text(Some("MULTI_TEXT".into())))
            && !payload.members.is_empty()
        {
            return Err(NotPorted("payload: multiple options"));
        }
        self.check_version(payload, persisted).await
    }

    /// `VersionedObjectObjectBundleHook`
    async fn check_data_set(
        &mut self,
        payload: &mut Payload,
        persisted: Option<&Persisted>,
    ) -> Result<(), NotPorted> {
        if ![DATA_SET, PROGRAM].contains(&&*self.target.schema.singular) {
            return Ok(());
        }
        self.check_version(payload, persisted).await
    }

    /// `EventFilterService#validate`, `TrackedEntityFilterService#validate` and
    /// `ProgramStageWorkingListObjectBundleHook`: what does not pass is Java's.
    async fn check_criteria(&mut self, payload: &Payload) -> Result<(), NotPorted> {
        let singular = &*self.target.schema.singular;
        let property = match singular {
            EVENT_FILTER => "eventQueryCriteria",
            ENTITY_FILTER => "entityQueryCriteria",
            WORKING_LIST => "programStageQueryCriteria",
            _ => return Ok(()),
        };
        let bad = NotPorted("payload: criteria");
        let none = Value::Null;
        let criteria = match payload.values.get(property) {
            Some(Stored::Json(criteria)) => criteria,
            // an error 500
            _ if singular == WORKING_LIST => return Err(bad),
            _ => &none,
        };
        let items = |name: &str| criteria[name].as_array().map_or(&[][..], |v| v);
        let mut named: Vec<(&str, &str)> = Vec::new();
        let users = !items("assignedUsers").is_empty();
        let mode = criteria["assignedUserMode"].as_str();
        if singular == EVENT_FILTER {
            for (name, class) in [
                ("program", PROGRAM_CLASS),
                (PROGRAM_STAGE, PROGRAM_STAGE_CLASS),
            ] {
                match payload.values.get(name) {
                    Some(Stored::Text(Some(uid))) => named.push((class, uid)),
                    _ if name == "program" => return Err(bad),
                    _ => {}
                }
            }
            let unit = criteria["organisationUnit"].as_str();
            named.extend(unit.map(|uid| (ORGANISATION_UNIT_CLASS, uid)));
            let columns: Vec<_> = (items("displayColumnOrder").iter())
                .filter_map(Value::as_str)
                .collect();
            let distinct: std::collections::BTreeSet<_> = columns.iter().collect();
            if users && mode.is_some_and(|mode| mode != "PROVIDED")
                || !items("events").is_empty() && !items("dataFilters").is_empty()
                || distinct.len() < columns.len()
            {
                return Err(bad);
            }
        } else {
            let unit = match singular {
                WORKING_LIST => criteria["orgUnit"].as_str(),
                _ => criteria["organisationUnit"].as_str(),
            };
            let unit_mode = criteria["ouMode"].as_str();
            let needs_unit = ["SELECTED", "DESCENDANTS", "CHILDREN"];
            if !users && mode == Some("PROVIDED")
                || unit.is_none() && unit_mode.is_some_and(|mode| needs_unit.contains(&mode))
            {
                return Err(bad);
            }
            if singular == WORKING_LIST {
                named.extend(unit.map(|uid| (ORGANISATION_UNIT_CLASS, uid)));
            }
            let filters = [
                (
                    "attributeValueFilters",
                    "attribute",
                    ATTRIBUTE_OF_ENTITY_CLASS,
                ),
                (
                    "dataFilters",
                    "dataItem",
                    "org.hisp.dhis.dataelement.DataElement",
                ),
            ];
            let open = |period: &Value| {
                period["type"] == "ABSOLUTE"
                    && period["startDate"].is_null()
                    && period["endDate"].is_null()
            };
            for (list, item, class) in filters {
                for filter in items(list) {
                    named.push((class, filter[item].as_str().ok_or(bad)?));
                    if open(&filter["dateFilter"]) {
                        return Err(bad);
                    }
                }
            }
            if criteria.as_object().is_some_and(|c| c.values().any(open)) {
                return Err(bad);
            }
        }
        let order = criteria["order"]
            .as_str()
            .filter(|_| singular == ENTITY_FILTER);
        for part in order.into_iter().flat_map(|order| order.split(',')) {
            let (field, direction) = part.split_once(':').unwrap_or((part, "asc"));
            if !["asc", "desc"].contains(&direction) {
                return Err(bad);
            }
            // `OrderParamsHelper.OrderColumn`
            let columns = [
                "trackedEntity",
                "createdAt",
                "createdAtClient",
                "updatedAt",
                "updatedAtClient",
                "enrolledAt",
                "inactive",
            ];
            if !columns.contains(&field) {
                named.push((ATTRIBUTE_OF_ENTITY_CLASS, field));
            }
        }
        named.sort_unstable();
        named.dedup();
        for of_class in named.chunk_by(|a, b| a.0 == b.0) {
            let to = Referenced::of(of_class[0].0).ok_or(NotPorted("property mapping"))?;
            let uids: Vec<String> = of_class.iter().map(|(_, uid)| uid.to_string()).collect();
            self.resolve(to, &uids).await?;
        }
        Ok(())
    }

    /// `ExpressionDimensionItemObjectBundleHook`
    async fn check_expression_item(&mut self, payload: &Payload) -> Result<(), NotPorted> {
        if self.target.schema.singular != EXPRESSION_ITEM {
            return Ok(());
        }
        let bad = NotPorted("payload: expression");
        let Some(Stored::Text(Some(text))) = payload.values.get("expression") else {
            return Err(bad);
        };
        let mut items = arithmetic_items(text).ok_or(bad)?;
        for (at, class) in [
            (0, "org.hisp.dhis.dataelement.DataElement"),
            (1, "org.hisp.dhis.category.CategoryOptionCombo"),
        ] {
            let mut uids: Vec<String> = (items.iter_mut())
                .filter_map(|item| item.get_mut(at).map(std::mem::take))
                .collect();
            uids.sort();
            uids.dedup();
            if !uids.is_empty() {
                let to = Referenced::of(class).ok_or(NotPorted("property mapping"))?;
                self.resolve(to, &uids).await?;
            }
        }
        Ok(())
    }

    /// `ProgramObjectBundleHook`
    fn check_program(&self, payload: &Payload, uid: &str) -> Result<(), NotPorted> {
        match payload.values.get("relatedProgram") {
            Some(Stored::Reference(Some(related)))
                if related == uid || is_event_program(&payload.values) =>
            {
                Err(NotPorted("payload: related program"))
            }
            _ => Ok(()),
        }
    }

    /// Of an event program its stage gets the sharing and the creator. Java audits that if it
    /// changes anything, without the lists of the stage. The user has to be allowed to update the
    /// stage with its new sharing.
    async fn share_with_stage(
        &mut self,
        values: &BTreeMap<&'static str, Stored>,
        stages: &[String],
        sharing: &dhis_acl::Sharing,
        creator: Option<&str>,
    ) -> Result<(), NotPorted> {
        if self.target.schema.singular != PROGRAM || !is_event_program(values) {
            return Ok(());
        }
        let uid = match stages {
            [] => return Ok(()),
            [uid] => uid,
            // one of them, in no order
            _ => return Err(NotPorted("event program with several stages")),
        };
        let schema = registered::by_singular(PROGRAM_STAGE).ok_or(NotPorted("not registered"))?;
        let target = Arc::new(Target::of(schema)?);
        let user_id = self.user_id().await?;
        let now = time::now_millis();
        let by = self.last_updated_by();
        let mut w = self.of(&target);
        let mut persisted = w.lock_with_any(uid).await?;
        let mut sharing = sharing.clone();
        sharing.owner.get_or_insert_with(|| w.user.uid.to_string());
        let mut state = match w.audited {
            true => Some(w.state_with_attributes(&persisted).await?),
            false => None,
        };
        persisted.sharing = sharing.clone();
        persisted.creator = creator.map(str::to_string);
        w.can_update(&persisted)?;
        sqlx::query(
            "update programstage set sharing = $2::jsonb, lastupdatedby = $3, \
             lastupdated = $4::timestamp, \
             userid = (select userinfoid from userinfo where uid = $5) where programstageid = $1",
        )
        .bind(persisted.id)
        .bind(sharing_json(&sharing).to_string())
        .bind(user_id)
        .bind(time::format_iso_millis(now))
        .bind(creator)
        .execute(&mut *w.tx)
        .await
        .map_err(db)?;
        let same_creator = state
            .as_ref()
            .is_some_and(|s| s.created_by.as_deref() == creator);
        let same = |s: &ObjectState| sharing_json(&s.sharing) == sharing_json(&sharing);
        if same_creator && state.as_ref().is_some_and(same) {
            state = None;
        }
        if let Some(state) = &mut state {
            state.members = None;
            state.sharing = sharing;
            state.created_by = creator.map(str::to_string);
            state.last_updated = Some(time::format_iso_millis(now));
            state.last_updated_by = by;
        }
        self.stage = Some(persisted.id);
        if let Some(state) = state {
            let object = state.clone();
            let mut entry = Entry::new(AuditType::Update, state, &object);
            entry.of = Some((target.clone(), uid.clone()));
            self.audits.push(entry);
        }
        Ok(())
    }

    /// `ProgramStageObjectBundleHook`
    fn check_program_stage(&self, payload: &Payload) -> Result<(), NotPorted> {
        if self.target.schema.singular != PROGRAM_STAGE {
            return Ok(());
        }
        if !matches!(
            payload.values.get("program"),
            Some(Stored::Reference(Some(_)))
        ) {
            return Err(NotPorted("payload: no program"));
        }
        // has to be a date among the elements
        match payload.values.get("nextScheduleDate") {
            None | Some(Stored::Reference(None)) => Ok(()),
            _ => Err(NotPorted("payload: next schedule date")),
        }
    }

    async fn check_version(
        &mut self,
        payload: &mut Payload,
        persisted: Option<&Persisted>,
    ) -> Result<(), NotPorted> {
        let Some(persisted) = persisted else {
            return Ok(());
        };
        let sql = format!(
            "select version from {} where {} = $1",
            self.target.table, self.target.id_column
        );
        let stored: Option<i32> = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(persisted.id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
        let (Some(stored), Some(Stored::Int(given))) = (stored, payload.values.get("version"))
        else {
            return Err(NotPorted("version"));
        };
        let version = next_version(stored, *given).ok_or(NotPorted("version"))?;
        payload.values.insert("version", Stored::Int(version));
        Ok(())
    }

    /// `SortableObjectBundleHook` and `OptionObjectBundleHook`: gives the option a position and
    /// returns the set it will be in, as it is now.
    async fn check_option(
        &mut self,
        payload: &mut Payload,
        uid: &str,
        persisted: Option<&Persisted>,
    ) -> Result<Option<OptionSet>, NotPorted> {
        if self.target.schema.singular != OPTION {
            return Ok(None);
        }
        let position = match payload.values.get("sortOrder") {
            Some(Stored::Int(n)) => Some(*n),
            _ => None,
        };
        (payload.values).insert("sortOrder", Stored::Int(position.unwrap_or(0)));
        if let Some(persisted) = persisted {
            let before: Option<i64> =
                sqlx::query_scalar("select optionsetid from optionvalue where optionvalueid = $1")
                    .bind(persisted.id)
                    .fetch_one(&mut *self.tx)
                    .await
                    .map_err(db)?;
            self.option_sets.extend(before);
        }
        let Some(Stored::Reference(Some(set))) = payload.values.get("optionSet") else {
            return Ok(None);
        };
        let schema = registered::by_singular(OPTION_SET).ok_or(NotPorted("type"))?;
        let target = Arc::new(Target::of(schema)?);
        let mut w = self.of(&target);
        let persisted = w.lock(set).await?;
        let state = w.state_with_attributes(&persisted).await?;
        if state.values.get("valueType") == Some(&Stored::Text(Some("MULTI_TEXT".into()))) {
            return Err(NotPorted("payload: multiple options"));
        }
        let text = |name| match payload.values.get(name) {
            Some(Stored::Text(Some(s))) => Ok(s.clone()),
            _ => Err(NotPorted("payload: required property missing")),
        };
        let options: Vec<(String, String, String, Option<i32>)> = sqlx::query_as(
            "select uid, name, code, sort_order from optionvalue where optionsetid = $1 \
             order by sort_order, optionvalueid",
        )
        .bind(persisted.id)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db)?;
        let (name, code) = (text("name")?, text("code")?);
        if (options.iter()).any(|(other, n, c, _)| other != uid && (*n == name || *c == code)) {
            return Err(NotPorted("option exists in the set"));
        }
        if !self.option_sets.contains(&persisted.id) {
            self.option_sets.push(persisted.id);
        }
        Ok(Some(OptionSet {
            id: persisted.id,
            uid: set.clone(),
            position,
            positions: options.into_iter().map(|(_, _, _, n)| n).collect(),
            target,
            state,
        }))
    }

    /// `VersionedObjectObjectBundleHook`, for a new or patched option: its set gets a new version,
    /// which is audited, but is not otherwise updated.
    async fn raise_version(&mut self, mut set: OptionSet) -> Result<(), NotPorted> {
        let Some(Stored::Int(version)) = set.state.values.get_mut("version") else {
            return Err(NotPorted("version"));
        };
        *version = version.checked_add(1).ok_or(NotPorted("version"))?;
        sqlx::query("update optionset set version = $2 where optionsetid = $1")
            .bind(set.id)
            .bind(*version)
            .execute(&mut *self.tx)
            .await
            .map_err(db)?;
        if self.audited {
            let object = set.state.clone();
            let mut entry = Entry::new(AuditType::Update, set.state, &object);
            entry.of = Some((set.target, set.uid));
            self.audits.push(entry);
        }
        Ok(())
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
            let access = if public && !schema.default_private {
                "rw------"
            } else {
                dhis_acl::DEFAULT
            };
            let replaced = self.target.write_type.owner_replaced;
            let current = || self.user.uid.to_string();
            dhis_acl::Sharing {
                owner: given.owner.or_else(|| replaced.then(current)),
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
            // `verifyImplicitSharing`
            if schema.implicit_private_authority
                && access == dhis_acl::DEFAULT
                && !dhis_acl::can_write_by_sharing(self.user, &sharing)
            {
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
        if let Some(owner) = owner.filter(|_| !self.target.write_type.owner_replaced) {
            sharing.owner = Some(owner.to_string());
        }
        Ok(sharing)
    }

    /// The current user's database id, if the attribute values are what the attributes of the type
    /// ask for (`MandatoryAttributesCheck`, `UniqueAttributesCheck`, `MetadataAttributeCheck`).
    async fn prepare_write(
        &mut self,
        uid: &str,
        values: &AttributeValues,
    ) -> Result<i64, NotPorted> {
        if !self.target.has("attributeValues") {
            return self.user_id().await;
        }
        let attribute = hibernate::entity(ATTRIBUTE).ok_or(NotPorted("not mapped"))?;
        let flag = |t: &str| flag_sql(attribute, "a", t).ok_or(NotPorted("attribute types"));
        let upper = |s: &str| s.replace('_', "").to_ascii_uppercase();
        let constant = match OBJECT_TYPES
            .iter()
            .find(|t| upper(t) == upper(&self.target.schema.singular))
        {
            Some(constant) => constant,
            // no attribute can be assigned to the type
            None if values.is_empty() => return self.user_id().await,
            None => return Err(NotPorted("attribute types")),
        };
        let sql = format!(
            "select a.uid, a.valuetype, a.mandatory, coalesce(a.isunique, false), a.sharing::text \
             from attribute a \
             where {} and (a.mandatory or a.uid = any($1))",
            flag(constant)?
        );
        let uids: Vec<&str> = values.keys().map(String::as_str).collect();
        let attributes: Vec<(String, String, bool, bool, Option<String>)> =
            sqlx::query_as(AssertSqlSafe(sql))
                .bind(&uids)
                .fetch_all(&mut *self.tx)
                .await
                .map_err(db)?;
        let schema = registered::by_klass(ATTRIBUTE).ok_or(NotPorted("attribute types"))?;
        let (mut known, mut dates) = (0, false);
        for (attribute, value_type, mandatory, unique, sharing) in attributes {
            let sharing = acl_sharing(sharing.as_deref()).ok_or(NotPorted("sharing"))?;
            match values.get(&attribute) {
                None if mandatory => return Err(NotPorted("mandatory attribute")),
                None => {}
                Some(_) if !dhis_acl::can_read(self.user, schema, &sharing) => {
                    return Err(NotPorted("unreadable attribute"));
                }
                Some(v) if unique && self.is_attribute_value_taken(uid, &attribute, v).await? => {
                    return Err(NotPorted("unique attribute"));
                }
                Some(v) if is_valid_attribute_value(&value_type, v) => {
                    known += 1;
                    dates |= value_type == "DATE";
                }
                Some(_) => return Err(NotPorted("attribute value")),
            }
        }
        if dates {
            let other: bool = sqlx::query_scalar(
                "select exists (select 1 from systemsetting \
                 where name = 'keyCalendar' and value <> 'iso8601')",
            )
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
            if other {
                return Err(NotPorted("calendar"));
            }
        }
        if known != values.len() {
            return Err(NotPorted("attribute of another type"));
        }
        self.user_id().await
    }

    /// Whether another object of the type has the value, readable for the user or not.
    async fn is_attribute_value_taken(
        &mut self,
        uid: &str,
        attribute: &str,
        value: &str,
    ) -> Result<bool, NotPorted> {
        let sql = format!(
            "select exists (select 1 from {} where {} #>> array[$1, 'value'] = $2 and uid <> $3)",
            self.target.table,
            self.target.column("attributeValues")?
        );
        sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(attribute)
            .bind(value)
            .bind(uid)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)
    }

    /// `handleCreates` with `IdentifiableObjectBundleHook#preCreate`.
    async fn insert(&mut self, mut payload: Payload) -> Result<(i64, String), NotPorted> {
        let read = time::now_millis();
        if !dhis_acl::can_create(self.user, self.target.schema) {
            return Err(NotPorted("not allowed"));
        }
        if payload.names_user {
            return Err(NotPorted("payload: user"));
        }
        let uid = payload.uid.take().unwrap_or_else(generate_uid);
        if !is_valid_uid(&uid) {
            return Err(NotPorted("payload: id"));
        }
        self.default_category_combo(&mut payload).await?;
        self.check_data_element(&payload, None).await?;
        self.check_rule_variable(&mut payload, &uid).await?;
        self.check_rule(&payload, &uid).await?;
        self.check_rule_action(&payload, None).await?;
        self.check_organisation_unit(&mut payload, &uid, None)
            .await?;
        self.check_document(&payload)?;
        self.check_tracked_entity_attribute(&payload, None).await?;
        self.check_option_set(&mut payload, None).await?;
        self.check_data_set(&mut payload, None).await?;
        self.check_program_stage(&payload)?;
        self.check_program(&payload, &uid)?;
        self.check_expression_item(&payload).await?;
        self.check_criteria(&payload).await?;
        self.check_role(Some(&payload), None).await?;
        self.number_approval_level(&mut payload).await?;
        self.check_dashboard(&payload)?;
        if self.target.schema.singular == EXPRESSION_ITEM {
            // `ExpressionDimensionItemController#preCreateEntity`
            (payload.sharing.get_or_insert_default()).public = Some("r-------".into());
        }
        // Java takes out the references to what is not saved yet
        for element in &mut payload.set_elements {
            if element.of.as_ref() == Some(&uid) {
                element.of = None;
            }
        }
        let option_set = self.check_option(&mut payload, &uid, None).await?;
        self.check_category_combo(&payload, None)?;
        let user_id = self.prepare_write(&uid, &payload.attribute_values).await?;
        let mut sharing = self.new_sharing(payload.sharing.take(), None).await?;
        self.store_expressions(&mut payload).await?;
        if self.target.has("sharing") {
            sharing
                .owner
                .get_or_insert_with(|| self.user.uid.to_string());
        }
        let now = time::now_millis();
        // the constructor of a role sets it
        let created = match self.target.write_type.created_updatable
            || self.target.schema.singular == USER_ROLE
        {
            // before it is saved, however fast that is
            true => read.min(now - 1),
            false => now,
        };
        let created = time::format_iso_millis(payload.created.unwrap_or(created));
        if self.audited {
            let state = ObjectState {
                only_members: false,
                deleted: false,
                values: payload.values.clone(),
                sharing: sharing.clone(),
                translations: Vec::new(),
                members: Some(payload.members.clone()),
                more_members: payload.more_members.clone(),
                boundaries: payload.part_uids(),
                levels: payload.levels.len() + payload.channels.len(),
                role_texts: payload.role_texts.each_ref().map(|t| t.len()),
                only_authorities: None,
                period_type: None,
                attribute_values: Some(payload.attribute_values.clone()),
                created: Some(created.clone()),
                created_by: (self.target.has("createdBy")).then(|| self.user.uid.to_string()),
                last_updated: Some(time::format_iso_millis(now)),
                last_updated_by: self.last_updated_by(),
            };
            self.audit(AuditType::Create, state);
        }
        // the controller clears the translations of a new object
        payload.translations.clear();
        let references = self.reference_ids(&payload.values).await?;
        let mut a =
            Assignments::payload(self.target, user_id, now, &sharing, &payload, &references)?;
        a.add(self.target.column("uid")?, uid.clone(), "")?;
        a.add(self.target.column("created")?, created, "::timestamp")?;
        if let Some(column) = self.target.optional_column("createdBy") {
            a.add(column, user_id, "")?;
        }
        if self.target.schema.singular == USER_GROUP {
            a.add("uuid", uuid::Uuid::new_v4().to_string(), "::uuid")?;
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
        self.store_members(id, &payload, now).await?;
        self.note_parent(id).await?;
        self.generate_option_combos(id, user_id, now, false).await?;
        self.forget_deletion(id).await?;
        if let Some(mut set) = option_set {
            set.add(uid.clone());
            self.raise_version(set).await?;
        }
        Ok((id, uid))
    }

    /// `DeletedObjectPostInsertEventListener`: what is there again is no longer listed by
    /// `/api/deletedObjects`. It also looks for the uid among the codes if the object has a code.
    async fn forget_deletion(&mut self, id: i64) -> Result<(), NotPorted> {
        let by_code = match self.target.optional_column("code") {
            Some(code) => format!(
                " or (t.{code} <> '' and d.code = t.{})",
                self.target.column("uid")?
            ),
            None => String::new(),
        };
        let sql = format!(
            "delete from deletedobject d using {} t \
             where t.{} = $1 and d.klass = $2 and (d.uid = t.{}{by_code})",
            self.target.table,
            self.target.id_column,
            self.target.column("uid")?
        );
        sqlx::query(AssertSqlSafe(sql))
            .bind(id)
            .bind(self.target.short_klass())
            .execute(&mut *self.tx)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// `DeletedObjectPostDeleteEventListener`, before the object goes. Java only logs it if the uid
    /// is listed already.
    async fn record_deletion(&mut self, id: i64) -> Result<(), NotPorted> {
        let code = match self.target.optional_column("code") {
            Some(code) => format!("nullif({code}, '')"),
            None => "null".into(),
        };
        let sql = format!(
            "insert into deletedobject (deletedobjectid, klass, uid, code, deleted_at, deleted_by) \
             select nextval('deletedobject_sequence'), $2, {}, {code}, $3::timestamp, $4 \
             from {} where {} = $1 on conflict do nothing",
            self.target.column("uid")?,
            self.target.table,
            self.target.id_column
        );
        sqlx::query(AssertSqlSafe(sql))
            .bind(id)
            .bind(self.target.short_klass())
            .bind(time::format_iso_millis(time::now_millis()))
            .bind(self.username)
            .execute(&mut *self.tx)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// `handleUpdates` with `IdentifiableObjectBundleHook#preUpdate` and `DefaultMetadataMergeService`:
    /// everything is replaced but the id, the creation and the owner. (The merge ends with
    /// `setUser(createdBy)`, which makes the creator the owner whatever the payload says.)
    async fn update(
        &mut self,
        persisted: &Persisted,
        uid: &str,
        mut payload: Payload,
        patch: bool,
    ) -> Result<(), NotPorted> {
        let read = time::now_millis();
        self.can_update(persisted)?;
        // `@RequiresAuthority` of `LegendSetController#putJsonObject`
        let schema = self.target.schema;
        if schema.singular == LEGEND_SET && !patch && !dhis_acl::can_create(self.user, schema) {
            return Err(NotPorted("not allowed"));
        }
        self.default_category_combo(&mut payload).await?;
        self.check_data_element(&payload, Some(persisted)).await?;
        self.check_rule_variable(&mut payload, uid).await?;
        self.check_rule(&payload, uid).await?;
        self.check_rule_action(&payload, Some(persisted)).await?;
        self.check_organisation_unit(&mut payload, uid, Some(persisted))
            .await?;
        self.check_document(&payload)?;
        self.check_tracked_entity_attribute(&payload, Some(persisted))
            .await?;
        self.check_sql_view(uid).await?;
        self.check_option_set(&mut payload, Some(persisted)).await?;
        self.check_data_set(&mut payload, Some(persisted)).await?;
        self.check_program_stage(&payload)?;
        self.check_program(&payload, uid)?;
        self.check_expression_item(&payload).await?;
        self.check_criteria(&payload).await?;
        self.check_role(Some(&payload), Some(persisted)).await?;
        self.check_dashboard(&payload)?;
        if schema.singular == ENTITY_FILTER
            && let Some(criteria @ Stored::Text(None)) =
                payload.values.get_mut("entityQueryCriteria")
        {
            // with an update, unlike a new filter, Java stores empty ones
            let empty = Criteria::Entity.read("{}");
            *criteria = Stored::Json(empty.ok_or(NotPorted("payload: criteria"))?.stored());
        }
        let option_set = self
            .check_option(&mut payload, uid, Some(persisted))
            .await?;
        if self.option_combo_limits.is_some() {
            let before = self.state(persisted).await?;
            self.check_category_combo(&payload, Some(&before))?;
        }
        let user_id = self.prepare_write(uid, &payload.attribute_values).await?;
        let sharing = self
            .new_sharing(payload.sharing.take(), persisted.creator.as_deref())
            .await?;
        let now = time::now_millis();
        if schema.singular == PROGRAM_INDICATOR {
            let before = "select programid from programindicator where programindicatorid = $1";
            let before: i64 = sqlx::query_scalar(before)
                .bind(persisted.id)
                .fetch_one(&mut *self.tx)
                .await
                .map_err(db)?;
            self.programs.push(before);
        }
        if schema.singular == DATA_SET && !patch {
            self.prune_sections(persisted.id, &payload).await?;
        }
        let old_expressions = self.expressions(persisted.id).await?;
        self.store_expressions(&mut payload).await?;
        let updatable = self.target.write_type.created_updatable;
        if patch && updatable && payload.created.is_some() {
            return Err(NotPorted("patch: created"));
        }
        // elsewhere not stored, but Java audits it
        let created = (!patch).then(|| {
            let absent = match updatable || schema.singular == USER_ROLE {
                true => read.min(now - 1),
                false => now,
            };
            time::format_iso_millis(payload.created.unwrap_or(absent))
        });
        if self.audited {
            let mut before = self.state(persisted).await?;
            let after = ObjectState {
                only_members: false,
                deleted: false,
                values: payload.values.clone(),
                sharing: sharing.clone(),
                translations: payload.translations.clone(),
                members: Some(payload.members.clone()),
                more_members: payload.more_members.clone(),
                boundaries: payload.part_uids(),
                levels: payload.levels.len() + payload.channels.len(),
                role_texts: payload.role_texts.each_ref().map(|t| t.len()),
                only_authorities: None,
                period_type: None,
                attribute_values: Some(payload.attribute_values.clone()),
                created: created.clone().or_else(|| before.created.clone()),
                created_by: persisted.creator.clone(),
                last_updated: Some(time::format_iso_millis(now)),
                last_updated_by: self.last_updated_by(),
            };
            // the members are always taken out and put in anew
            let has_members = |state: &ObjectState| {
                (state.members.iter().chain(state.more_members.values())).any(|m| !m.is_empty())
            };
            // a list of new objects; the boundaries of a program indicator do not count
            let has_attributes = |state: &ObjectState| {
                [TRACKED_ENTITY_TYPE, PROGRAM, PROGRAM_STAGE].contains(&&*schema.singular)
                    && !state.boundaries.is_empty()
                    || schema.singular == DATA_SET_NOTIFICATION && state.levels > 0
                    || state.role_texts != [0, 0]
            };
            let has_members = [&before, &after]
                .into_iter()
                .any(|state| has_members(state) || has_attributes(state));
            // the members are the new ones already
            before.members.clone_from(&after.members);
            before.more_members.clone_from(&after.more_members);
            before.boundaries.clone_from(&after.boundaries);
            before.levels = after.levels;
            before.role_texts = after.role_texts;
            let styles: Vec<&'static str> = (self.target.fields.iter())
                .filter(|f| f.kind == Column::Style || f.has_own_row())
                .map(|f| f.name)
                .filter(|name| {
                    let value = before.values.get(name);
                    matches!(value, Some(Stored::Json(_) | Stored::Row(_)))
                })
                .collect();
            if schema.singular == PREDICTOR {
                // here each class is referred to once, and it is known which ones: in a PUT the new
                // ones, but for a default
                for f in (self.target.fields.iter()).filter(|f| f.kind == Column::Reference) {
                    if !patch
                        && !self
                            .is_default(f.property, before.values.get(f.name))
                            .await?
                    {
                        (before.values).insert(f.name, after.values[f.name].clone());
                    }
                }
            } else if schema.singular == PROGRAM_STAGE {
                // without its style, which a PUT has saved after it has replaced the references
                if !styles.is_empty() && !patch {
                    for f in self.target.fields.iter().filter(|f| f.reference.is_some()) {
                        if let Some(value @ Stored::Reference(Some(_))) =
                            before.values.get_mut(f.name)
                        {
                            value.clone_from(&after.values[f.name]);
                        }
                    }
                }
            } else if !styles.is_empty()
                && self.target.write_type.references_loaded
                && after.values.iter().any(|(name, value)| {
                    matches!(value, Stored::Reference(_)) && before.values.get(name) != Some(value)
                })
            {
                // Java audits the object without its style halfway through the merge: with some of
                // the new references and some of the old ones
                return Err(NotPorted("audit of a style and a reference"));
            }
            if patch && self.target.has_inverse {
                // `resetNonOwnerProperties`, saved with the values from before, but for a style
                let mut first = before.clone();
                for style in &styles {
                    first.values.insert(style, after.values[style].clone());
                }
                self.audits
                    .push(Entry::new(AuditType::Update, first, &after));
            }
            if !styles.is_empty() && !patch && [DATA_SET, PROGRAM].contains(&&*schema.singular) {
                // Java saves it before it has loaded what the object refers to, except for what the
                // payload names as well
                let named: Vec<&String> = (after.values.values())
                    .filter_map(|value| match value {
                        Stored::Reference(uid) => uid.as_ref(),
                        _ => None,
                    })
                    .chain(payload.set_elements.iter().flat_map(|e| &e.category_combo))
                    .collect();
                for f in (self.target.fields.iter()).filter(|f| f.kind == Column::Reference) {
                    let value = before.values.get(f.name);
                    let loaded =
                        matches!(value, Some(Stored::Reference(Some(uid))) if named.contains(&uid));
                    if !loaded && !self.is_default(f.property, value).await? {
                        before.values.insert(f.name, Stored::Reference(None));
                    }
                }
            }
            if !styles.is_empty() {
                // `EmbeddedObjectObjectBundleHook#clearEmbeddedObjects`, saved as well
                for style in &styles {
                    before.values.insert(style, Stored::Text(None));
                }
                self.audits
                    .push(Entry::new(AuditType::Update, before.clone(), &after));
            }
            let changed = after.differs(&before)
                || updatable && after.created != before.created
                || self.target.has_inverse
                || self.target.write_type.members_replaced
                || has_members;
            if changed {
                self.audit(AuditType::Update, after);
            }
        }
        let references = self.reference_ids(&payload.values).await?;
        let mut a =
            Assignments::payload(self.target, user_id, now, &sharing, &payload, &references)?;
        if let Some(created) = created.filter(|_| updatable) {
            a.add(self.target.column("created")?, created, "::timestamp")?;
        }
        self.note_parent(persisted.id).await?;
        self.execute_update(persisted, a).await?;
        self.note_parent(persisted.id).await?;
        if !old_expressions.is_empty() {
            let ids: Vec<i64> = old_expressions.into_values().collect();
            let delete = match schema.singular.as_str() {
                RELATIONSHIP_TYPE => {
                    "delete from relationshipconstraint where relationshipconstraintid = any($1)"
                }
                _ => "delete from expression where expressionid = any($1)",
            };
            sqlx::query(delete)
                .bind(ids)
                .execute(&mut *self.tx)
                .await
                .map_err(db)?;
        }
        self.store_members(persisted.id, &payload, now).await?;
        self.generate_option_combos(persisted.id, user_id, now, patch)
            .await?;
        let stages = self.target.members_of(PROGRAM_STAGES, &payload).to_vec();
        let creator = persisted.creator.as_deref();
        self.share_with_stage(&payload.values, &stages, &sharing, creator)
            .await?;
        match option_set {
            Some(set) if patch => self.raise_version(set).await,
            _ => Ok(()),
        }
    }

    /// The ids of references. They must exist and be readable for the user (`ReferencesCheck`).
    async fn resolve(&mut self, to: Referenced, uids: &[String]) -> Result<Vec<i64>, NotPorted> {
        let sharing = (to.entity.properties.get("sharing")).and_then(|m| m.column.as_deref());
        let sql = format!(
            "select e.{}, e.{uid}, {}::text from {} e where e.{uid} = any($1)",
            to.id,
            sharing.map_or("null".into(), |c| format!("e.{c}")),
            to.table,
            uid = to.uid,
        );
        let found: Vec<(i64, String, Option<String>)> = sqlx::query_as(AssertSqlSafe(sql))
            .bind(uids)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(db)?;
        let mut ids = BTreeMap::new();
        for (id, uid, sharing) in found {
            let sharing = acl_sharing(sharing.as_deref()).ok_or(NotPorted("sharing"))?;
            if to.schema.shareable && !dhis_acl::can_read(self.user, to.schema, &sharing) {
                return Err(NotPorted("payload: unreadable reference"));
            }
            ids.insert(uid, id);
        }
        (uids.iter())
            .map(|uid| ids.get(uid).copied())
            .collect::<Option<_>>()
            .ok_or(NotPorted("payload: unknown reference"))
    }

    /// The stored expressions or constraints of the object, by property.
    async fn expressions(&mut self, id: i64) -> Result<BTreeMap<&'static str, i64>, NotPorted> {
        let mut ids = BTreeMap::new();
        let target = self.target;
        for f in (target.fields.iter()).filter(|f| f.has_own_row()) {
            let sql = format!(
                "select {}::bigint from {} where {} = $1",
                f.column, target.table, target.id_column
            );
            let expression: Option<i64> = sqlx::query_scalar(AssertSqlSafe(sql))
                .bind(id)
                .fetch_one(&mut *self.tx)
                .await
                .map_err(db)?;
            ids.extend(expression.map(|e| (f.name, e)));
        }
        Ok(ids)
    }

    /// `RelationshipTypeObjectBundleHook`: what a constraint can have depends on its kind.
    async fn store_constraint(&mut self, c: &Value) -> Result<i64, NotPorted> {
        let bad = NotPorted("payload: constraint");
        let of = |name: &str| c[name].as_str().map(str::to_owned);
        let list = |name: &str| -> Vec<String> {
            let view = c["trackerDataView"][name].as_array().into_iter().flatten();
            view.filter_map(|v| v.as_str().map(str::to_owned)).collect()
        };
        let mut ids = [None; 3];
        for (id, (name, klass)) in ids.iter_mut().zip([
            (
                "trackedEntityType",
                "org.hisp.dhis.trackedentity.TrackedEntityType",
            ),
            ("program", PROGRAM_CLASS),
            ("programStage", "org.hisp.dhis.program.ProgramStage"),
        ]) {
            if let Some(uid) = of(name) {
                let to = Referenced::of(klass).ok_or(NotPorted("reference mapping"))?;
                *id = self.resolve(to, &[uid]).await?.first().copied();
            }
        }
        let [entity_type, program, stage] = ids;
        let kind = c["relationshipEntity"].as_str().ok_or(bad)?;
        let (attributes, elements) = (list("attributes"), list("dataElements"));
        let allowed = match kind {
            "TRACKED_ENTITY_INSTANCE" => {
                entity_type.is_some() && stage.is_none() && elements.is_empty()
            }
            "PROGRAM_INSTANCE" => {
                entity_type.is_none() && stage.is_none() && program.is_some() && elements.is_empty()
            }
            "PROGRAM_STAGE_INSTANCE" => entity_type.is_none() && stage.is_some(),
            _ => false,
        };
        if !allowed {
            return Err(bad);
        }
        let known: bool = sqlx::query_scalar(
            "select $1::text[] <@ array(select t.uid::text from trackedentityattribute t where \
             exists (select from trackedentitytypeattribute a where a.trackedentitytypeid = $2 \
             and a.trackedentityattributeid = t.trackedentityattributeid) or exists (select from \
             program_attributes a join program p using (programid) where a.programid = $3 \
             and a.trackedentityattributeid = t.trackedentityattributeid \
             and (p.type = 'WITH_REGISTRATION' or $4 <> 'PROGRAM_INSTANCE'))) \
             and $5::text[] <@ array(select d.uid::text from programstagedataelement s \
             join dataelement d using (dataelementid) where s.programstageid = $6)",
        )
        .bind(&attributes)
        .bind(entity_type)
        .bind(program)
        .bind(kind)
        .bind(&elements)
        .bind(stage)
        .fetch_one(&mut *self.tx)
        .await
        .map_err(db)?;
        if !known {
            return Err(bad);
        }
        let view = c["trackerDataView"].is_object().then(|| {
            serde_json::json!({"attributes": attributes, "dataElements": elements}).to_string()
        });
        sqlx::query_scalar(
            "insert into relationshipconstraint (relationshipconstraintid, entity, \
             trackedentitytypeid, programid, programstageid, dataview) values \
             (nextval('hibernate_sequence'), $1, $2, $3, $4, $5::jsonb) \
             returning relationshipconstraintid::bigint",
        )
        .bind(kind)
        .bind(entity_type)
        .bind(program)
        .bind(stage)
        .bind(view)
        .fetch_one(&mut *self.tx)
        .await
        .map_err(db)
    }

    /// Writes the payload's expressions and constraints and puts their ids in their place.
    async fn store_expressions(&mut self, payload: &mut Payload) -> Result<(), NotPorted> {
        let target = self.target;
        for f in (target.fields.iter()).filter(|f| f.has_own_row()) {
            let Some(Stored::Json(e)) = payload.values.get(f.name) else {
                continue;
            };
            if f.kind == Column::Constraint {
                let id = self.store_constraint(&e.clone()).await?;
                payload.values.insert(f.name, Stored::Row(id));
                continue;
            }
            let id: i64 = sqlx::query_scalar(
                "insert into expression (expressionid, expression, description, slidingwindow, \
                 missingvaluestrategy, translations) values (nextval('hibernate_sequence'), \
                 $1, $2, $3, $4, $5::jsonb) returning expressionid",
            )
            .bind(e["expression"].as_str())
            .bind(e["description"].as_str())
            .bind(e["slidingWindow"].as_bool())
            .bind(e["missingValueStrategy"].as_str())
            .bind(e["translations"].to_string())
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
            payload.values.insert(f.name, Stored::Row(id));
        }
        Ok(())
    }

    async fn store_levels(&mut self, id: i64, payload: &Payload) -> Result<(), NotPorted> {
        let levels: Vec<i32> = payload.levels.iter().copied().collect();
        sqlx::query("delete from validationruleorganisationunitlevels where validationruleid = $1")
            .bind(id)
            .execute(&mut *self.tx)
            .await
            .map_err(db)?;
        sqlx::query(
            "insert into validationruleorganisationunitlevels \
             (validationruleid, organisationunitlevel) select $1, unnest($2::int[])",
        )
        .bind(id)
        .bind(&levels)
        .execute(&mut *self.tx)
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn store_role_texts(
        &mut self,
        id: i64,
        texts: &[std::collections::BTreeSet<String>; 2],
    ) -> Result<(), NotPorted> {
        for ((_, table, column), texts) in ROLE_TEXTS.iter().zip(texts) {
            // empty text is null in Java, which Hibernate leaves out
            let texts: Vec<&String> = texts.iter().filter(|t| !t.is_empty()).collect();
            sqlx::query(AssertSqlSafe(format!(
                "delete from {table} where userroleid = $1"
            )))
            .bind(id)
            .execute(&mut *self.tx)
            .await
            .map_err(db)?;
            sqlx::query(AssertSqlSafe(format!(
                "insert into {table} (userroleid, {column}) select $1, unnest($2::text[])"
            )))
            .bind(id)
            .bind(&texts)
            .execute(&mut *self.tx)
            .await
            .map_err(db)?;
        }
        Ok(())
    }

    async fn role_authorities(&mut self, id: i64) -> Result<Vec<String>, NotPorted> {
        // null is an authority nobody has
        sqlx::query_scalar(
            "select coalesce(authority, '') from userroleauthorities \
             where userroleid = $1 order by 1",
        )
        .bind(id)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db)
    }

    /// `UserService#validateUserRoleCreateOrUpdate`, and what a changed role means to others.
    /// Without a payload the role keeps its authorities.
    async fn check_role(
        &mut self,
        payload: Option<&Payload>,
        persisted: Option<&Persisted>,
    ) -> Result<(), NotPorted> {
        if self.target.schema.singular != USER_ROLE {
            return Ok(());
        }
        let stored = match persisted {
            Some(p) => self.role_authorities(p.id).await?,
            None => Vec::new(),
        };
        let result: Vec<String> = match payload {
            Some(p) => p.role_texts[0].iter().cloned().collect(),
            None => stored.clone(),
        };
        let is_all = |a: &String| a == "ALL";
        if !self.user.superuser
            && (stored.iter().any(is_all)
                || !result.iter().all(|a| self.user.authorities.contains(a)))
        {
            return Err(NotPorted("authorities the user does not have"));
        }
        let sorted: std::collections::BTreeSet<&String> = stored.iter().collect();
        if let Some(p) = persisted
            && !sorted.into_iter().eq(result.iter())
        {
            // Java ends the sessions of the role's members, which are in its memory
            let members = "select exists (select 1 from userrolemembers where userroleid = $1)";
            let has_members: bool = sqlx::query_scalar(members)
                .bind(p.id)
                .fetch_one(&mut *self.tx)
                .await
                .map_err(db)?;
            if has_members {
                return Err(NotPorted("sessions of the role's members"));
            }
        }
        Ok(())
    }

    fn check_dashboard(&self, payload: &Payload) -> Result<(), NotPorted> {
        if self.target.schema.singular != DASHBOARD {
            return Ok(());
        }
        let columns = match payload.values.get("layout") {
            Some(Stored::Json(layout)) => layout["columns"].as_array().map_or(0, Vec::len),
            _ => 0,
        };
        match columns > LAYOUT_COLUMNS {
            true => Err(NotPorted("payload: layout columns")),
            false => Ok(()),
        }
    }

    /// Takes the items of a dashboard away, and what they link to.
    async fn delete_dashboard_items(&mut self, id: i64) -> Result<(), NotPorted> {
        self.old_legends = sqlx::query_scalar(
            "delete from dashboard_items where dashboardid = $1 returning dashboarditemid",
        )
        .bind(id)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db)?;
        let tables = ITEM_LISTS.iter().map(|l| l.2).chain(["dashboarditem"]);
        for table in tables {
            sqlx::query(AssertSqlSafe(format!(
                "delete from {table} where dashboarditemid = any($1)"
            )))
            .bind(&self.old_legends)
            .execute(&mut *self.tx)
            .await
            .map_err(db)?;
        }
        Ok(())
    }

    async fn store_dashboard_items(
        &mut self,
        id: i64,
        items: &[DashboardItem],
        now: i64,
    ) -> Result<(), NotPorted> {
        self.delete_dashboard_items(id).await?;
        for (position, item) in items.iter().enumerate() {
            let mut objects = [None; 5];
            for ((object, uid), (_, klass, _)) in
                objects.iter_mut().zip(&item.objects).zip(ITEM_OBJECTS)
            {
                let Some(uid) = uid else { continue };
                let class = Referenced::of(klass).ok_or(NotPorted("reference mapping"))?;
                *object = self
                    .resolve(class, std::slice::from_ref(uid))
                    .await?
                    .first()
                    .copied();
            }
            let columns = ITEM_OBJECTS.map(|o| o.2).join(", ");
            let sql = format!(
                "insert into dashboarditem (dashboarditemid, uid, created, lastupdated, code, \
                 textcontent, messages, appkey, shape, x, y, height, width, translations, {columns}) \
                 values (nextval('hibernate_sequence'), $1, $2::timestamp, $3::timestamp, $4, $5, \
                 $6, $7, $8, $9, $10, $11, $12, $13::jsonb, $14, $15, $16, $17, $18) \
                 returning dashboarditemid"
            );
            let [x, y, height, width] = item.place;
            let mut insert = sqlx::query_scalar(AssertSqlSafe(sql))
                .bind(&item.uid)
                .bind(time::format_iso_millis(item.created.unwrap_or(now)))
                .bind(time::format_iso_millis(now))
                .bind(&item.code)
                .bind(&item.text)
                .bind(item.messages)
                .bind(&item.app_key)
                .bind(&item.shape)
                .bind(x)
                .bind(y)
                .bind(height)
                .bind(width)
                .bind(Value::from(item.translations.clone()).to_string());
            for object in objects {
                insert = insert.bind(object);
            }
            let new: i64 = insert.fetch_one(&mut *self.tx).await.map_err(db)?;
            self.new_legends.push(new);
            for (uids, (_, klass, table, column)) in item.lists.iter().zip(ITEM_LISTS) {
                if uids.is_empty() {
                    continue;
                }
                let class = Referenced::of(klass).ok_or(NotPorted("reference mapping"))?;
                let ids = self.resolve(class, uids).await?;
                sqlx::query(AssertSqlSafe(format!(
                    "insert into {table} (dashboarditemid, {column}, sort_order) \
                     select $1, m.id, (m.n - 1)::int \
                     from unnest($2::bigint[]) with ordinality m(id, n)"
                )))
                .bind(new)
                .bind(ids)
                .execute(&mut *self.tx)
                .await
                .map_err(db)?;
            }
            sqlx::query(
                "insert into dashboard_items (dashboardid, dashboarditemid, sort_order) \
                 values ($1, $2, $3)",
            )
            .bind(id)
            .bind(new)
            .bind(position as i32)
            .execute(&mut *self.tx)
            .await
            .map_err(db)?;
        }
        Ok(())
    }

    /// `DataApprovalLevelService#prepareAddDataApproval`: the place of a new level among the others.
    /// Only the last one leaves them as they are.
    async fn number_approval_level(&mut self, payload: &mut Payload) -> Result<(), NotPorted> {
        if self.target.schema.singular != APPROVAL_LEVEL {
            return Ok(());
        }
        let Some(Stored::Int(unit_level)) = payload.values.get("orgUnitLevel").cloned() else {
            return Err(NotPorted("payload: organisation unit level"));
        };
        let (levels, before): (i64, i64) = sqlx::query_as(
            "select count(*), count(*) filter (where orgunitlevel < $1) from dataapprovallevel",
        )
        .bind(unit_level)
        .fetch_one(&mut *self.tx)
        .await
        .map_err(db)?;
        let last: Option<i32> = sqlx::query_scalar(
            "select orgunitlevel from dataapprovallevel order by level desc limit 1",
        )
        .fetch_optional(&mut *self.tx)
        .await
        .map_err(db)?;
        if before != levels || last.is_some_and(|last| last >= unit_level) {
            return Err(NotPorted("approval levels: others get new numbers"));
        }
        let level = i32::try_from(levels + 1).map_err(|_| NotPorted("approval levels"))?;
        payload.values.insert("level", Stored::Int(level));
        Ok(())
    }

    /// Java numbers the remaining levels anew, and takes this one out of the workflows.
    async fn check_level_deletion(&mut self, persisted: &Persisted) -> Result<(), NotPorted> {
        if self.target.schema.singular != APPROVAL_LEVEL {
            return Ok(());
        }
        let stays: bool = sqlx::query_scalar(
            "select not exists (select 1 from dataapprovalworkflowlevels \
             where dataapprovallevelid = $1) \
             and not exists (select 1 from dataapproval where dataapprovallevelid = $1) \
             and not exists (select 1 from (select level, row_number() over (order by level) n \
             from dataapprovallevel where dataapprovallevelid <> $1) l where level <> n)",
        )
        .bind(persisted.id)
        .fetch_one(&mut *self.tx)
        .await
        .map_err(db)?;
        match stays {
            true => Ok(()),
            false => Err(NotPorted("deletion: approval level in use or not the last")),
        }
    }

    /// Java refuses to delete a role somebody has, and takes it out of the programs.
    async fn check_role_deletion(&mut self, persisted: &Persisted) -> Result<(), NotPorted> {
        if self.target.schema.singular != USER_ROLE {
            return Ok(());
        }
        let stored = self.role_authorities(persisted.id).await?;
        if !self.user.superuser && stored.iter().any(|a| a == "ALL") {
            return Err(NotPorted("authorities the user does not have"));
        }
        let used: bool = sqlx::query_scalar(
            "select exists (select 1 from userrolemembers where userroleid = $1) \
             or exists (select 1 from program_userroles where userroleid = $1) \
             or exists (select 1 from configuration where selfregistrationrole = $1)",
        )
        .bind(persisted.id)
        .fetch_one(&mut *self.tx)
        .await
        .map_err(db)?;
        if used {
            return Err(NotPorted("deletion: role in use"));
        }
        self.store_role_texts(persisted.id, &Default::default())
            .await
    }

    async fn store_channels(&mut self, id: i64, payload: &Payload) -> Result<(), NotPorted> {
        let channels: Vec<String> = payload.channels.iter().cloned().collect();
        sqlx::query(
            "delete from datasetnotificationtemplate_deliverychannel \
             where datasetnotificationtemplateid = $1",
        )
        .bind(id)
        .execute(&mut *self.tx)
        .await
        .map_err(db)?;
        sqlx::query(
            "insert into datasetnotificationtemplate_deliverychannel \
             (datasetnotificationtemplateid, deliverychannel) select $1, unnest($2::text[])",
        )
        .bind(id)
        .bind(&channels)
        .execute(&mut *self.tx)
        .await
        .map_err(db)?;
        Ok(())
    }

    /// The ids of the payload's single references, by property.
    async fn reference_ids(
        &mut self,
        values: &BTreeMap<&'static str, Stored>,
    ) -> Result<BTreeMap<&'static str, i64>, NotPorted> {
        let mut ids = BTreeMap::new();
        let target = self.target;
        for f in &target.fields {
            if let (Some(to), Some(Stored::Reference(Some(uid)))) =
                (f.reference, values.get(f.name))
            {
                let found = self.resolve(to, std::slice::from_ref(uid)).await?;
                ids.extend(found.first().map(|id| (f.name, *id)));
            }
            if let (Column::PeriodType, Some(Stored::Text(Some(name)))) =
                (f.kind, values.get(f.name))
            {
                let id: Option<i32> =
                    sqlx::query_scalar("select periodtypeid from periodtype where name = $1")
                        .bind(name)
                        .fetch_optional(&mut *self.tx)
                        .await
                        .map_err(db)?;
                let id = id.ok_or(NotPorted("payload: period type"))?;
                ids.insert(f.name, id.into());
            }
        }
        Ok(ids)
    }

    /// The elements of the collection, a list's in order.
    async fn member_uids(&mut self, c: &Collection, id: i64) -> Result<Vec<String>, NotPorted> {
        let sql = format!(
            "select x.{} from {} m join {} x on x.{} = m.{} where m.{} = $1 order by m.{}, x.{}",
            c.element.uid,
            c.table,
            c.element.table,
            c.element.id,
            c.element_column,
            c.key_column,
            c.index_column.unwrap_or(c.element_column),
            c.element.id
        );
        sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(id)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(db)
    }

    /// Java numbers and audits the elements whose position changes, which Rust leaves to it.
    async fn check_same_elements(
        &mut self,
        c: &Collection,
        id: i64,
        new: &[i64],
    ) -> Result<(), NotPorted> {
        let Some(position) = c.index_column else {
            // Java deletes the actions a rule loses
            let sql = format!(
                "select {} from {} where {} = $1",
                c.element_column, c.table, c.key_column
            );
            let old: Vec<i64> = sqlx::query_scalar(AssertSqlSafe(sql))
                .bind(id)
                .fetch_all(&mut *self.tx)
                .await
                .map_err(db)?;
            let set =
                |ids: &[i64]| -> std::collections::BTreeSet<i64> { ids.iter().copied().collect() };
            return (set(&old) == set(new))
                .then_some(())
                .ok_or(NotPorted("elements change"));
        };
        let sql = format!(
            "select {element}, {position} from {} where {} = $1 order by {position}, {element}",
            c.table,
            c.key_column,
            element = c.element_column
        );
        let old: Vec<(i64, Option<i32>)> = sqlx::query_as(AssertSqlSafe(sql))
            .bind(id)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(db)?;
        let new = new.iter().zip(0..).map(|(id, n)| (*id, Some(n)));
        (old.into_iter().eq(new))
            .then_some(())
            .ok_or(NotPorted("other elements or positions"))
    }

    /// `CategoryOptionComboGenerateService#addAndPruneOptionCombos`. A PATCH leaves them as they
    /// are, whatever it does to the categories: `CategoryComboController` has no `postPatchEntity`.
    async fn generate_option_combos(
        &mut self,
        id: i64,
        user_id: i64,
        now: i64,
        patch: bool,
    ) -> Result<(), NotPorted> {
        let Some(limits) = self.option_combo_limits else {
            return Ok(());
        };
        let rows: Vec<PositionedOption> = sqlx::query_as(
            "select m.sort_order, o.categoryoptionid, o.uid, o.name from categorycombos_categories m \
             left join categories_categoryoptions c on c.categoryid = m.categoryid \
             left join categoryoption o on o.categoryoptionid = c.categoryoptionid \
             where m.categorycomboid = $1 order by m.sort_order, c.sort_order",
        )
        .bind(id)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db)?;
        let mut categories: BTreeMap<i32, Vec<CategoryOption>> = BTreeMap::new();
        for (position, id, uid, name) in rows {
            let options = categories.entry(position).or_default();
            if let (Some(id), Some(uid), Some(name)) = (id, uid, name) {
                options.push((id, uid, name));
            }
        }
        let categories: Vec<_> = categories.into_values().collect();
        let count = (categories.iter()).fold(1, |n: usize, c| n.saturating_mul(c.len()));
        if categories.len() > limits.categories
            || categories.iter().any(|c| c.len() > limits.options)
            || count > limits.combinations
        {
            return Err(NotPorted("limits of category combos"));
        }
        // the audit of a creation lacks it
        let default: bool = sqlx::query_scalar(
            "select exists (select 1 from categorycombos_categories m join category c \
             on c.categoryid = m.categoryid where m.categorycomboid = $1 and c.name = 'default')",
        )
        .bind(id)
        .fetch_one(&mut *self.tx)
        .await
        .map_err(db)?;
        if default {
            return Err(NotPorted("default category"));
        }
        if patch {
            return self.check_no_data(id).await;
        }
        let wanted = combinations(&categories, limits.combinations)?;

        self.check_no_data(id).await?;
        let wanted = self.align_option_combos(id, wanted).await?;
        let time = time::format_iso_millis(now);
        for (name, options) in wanted {
            let uid = generate_uid();
            let options: Vec<(i64, String)> = (options.into_iter())
                .map(|(id, uid, _)| (*id, uid.clone()))
                .collect();
            let new: i64 = sqlx::query_scalar(
                "insert into categoryoptioncombo (categoryoptioncomboid, uid, name, created, \
                 lastupdated, lastupdatedby, ignoreapproval, translations, attributevalues) values \
                 (nextval('hibernate_sequence'), $1, $2, $3::timestamp, $3::timestamp, $4, false, \
                 '[]', '{}') returning categoryoptioncomboid",
            )
            .bind(&uid)
            .bind(&name)
            .bind(&time)
            .bind(user_id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
            let ids: Vec<i64> = options.iter().map(|(id, _)| *id).collect();
            sqlx::query(
                "with combo as (insert into categorycombos_optioncombos \
                 (categoryoptioncomboid, categorycomboid) values ($1, $2)) \
                 insert into categoryoptioncombos_categoryoptions \
                 (categoryoptioncomboid, categoryoptionid) select $1, unnest($3::bigint[])",
            )
            .bind(new)
            .bind(id)
            .bind(ids)
            .execute(&mut *self.tx)
            .await
            .map_err(db)?;
            self.option_combos.push(OptionCombo {
                change: Change::Insert,
                id: new,
                uid,
                name,
                options,
                created: time.clone(),
                last_updated: time.clone(),
                last_updated_by: self.user.uid.to_string(),
            });
        }
        Ok(())
    }

    /// Renames and deletes the option combos that a category combo has, and returns those it lacks.
    async fn align_option_combos<'o>(
        &mut self,
        id: i64,
        mut wanted: Vec<(String, Vec<&'o CategoryOption>)>,
    ) -> Result<Vec<(String, Vec<&'o CategoryOption>)>, NotPorted> {
        let stored: Vec<StoredOptionCombo> = sqlx::query_as(
            "select o.categoryoptioncomboid as id, o.uid, coalesce(o.name, '') as name, \
             to_char(o.created, 'YYYY-MM-DD\"T\"HH24:MI:SS.MS') as created, \
             to_char(o.lastupdated, 'YYYY-MM-DD\"T\"HH24:MI:SS.MS') as last_updated, \
             u.uid as last_updated_by, \
             o.code is null and o.ignoreapproval is false and o.translations = '[]' \
             and coalesce(o.attributevalues, '{}') = '{}' and o.name is not null and u.uid is not null as plain, \
             array(select c.categoryoptionid from categoryoptioncombos_categoryoptions c \
             where c.categoryoptioncomboid = o.categoryoptioncomboid order by 1) as option_ids, \
             array(select p.uid::text from categoryoptioncombos_categoryoptions c \
             join categoryoption p on p.categoryoptionid = c.categoryoptionid \
             where c.categoryoptioncomboid = o.categoryoptioncomboid order by c.categoryoptionid) \
             as option_uids \
             from categorycombos_optioncombos m join categoryoptioncombo o \
             on o.categoryoptioncomboid = m.categoryoptioncomboid \
             left join userinfo u on u.userinfoid = o.lastupdatedby \
             where m.categorycomboid = $1 order by o.categoryoptioncomboid",
        )
        .bind(id)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db)?;
        let ids = |options: &[&CategoryOption]| {
            let mut ids: Vec<i64> = options.iter().map(|(id, ..)| *id).collect();
            ids.sort_unstable();
            ids
        };
        let mut seen = std::collections::HashSet::new();
        for combo in stored {
            if !seen.insert(combo.option_ids.clone()) {
                return Err(NotPorted("option combos with the same options"));
            }
            let found = wanted.iter().position(|(_, o)| ids(o) == combo.option_ids);
            let name = found.map(|i| wanted.remove(i).0);
            let change = match &name {
                Some(name) if *name == combo.name => continue,
                Some(_) => Change::Update,
                None => Change::Delete,
            };
            // its audit would show more than is read here
            if !combo.plain {
                return Err(NotPorted("option combo with values of its own"));
            }
            if let Some(name) = &name {
                sqlx::query(
                    "update categoryoptioncombo set name = $2 where categoryoptioncomboid = $1",
                )
                .bind(combo.id)
                .bind(name)
                .execute(&mut *self.tx)
                .await
                .map_err(db)?;
            } else {
                self.delete_option_combo(&combo).await?;
            }
            self.option_combos.push(OptionCombo {
                change,
                id: combo.id,
                uid: combo.uid,
                name: name.unwrap_or(combo.name),
                options: std::iter::zip(combo.option_ids, combo.option_uids).collect(),
                created: combo.created,
                last_updated: combo.last_updated,
                last_updated_by: combo.last_updated_by.unwrap_or_default(),
            });
        }
        Ok(wanted)
    }

    /// What Java's `DeletionHandler`s look for, all refers to the option combo by foreign key: then
    /// the deletion fails here, and Java decides.
    async fn delete_option_combo(&mut self, combo: &StoredOptionCombo) -> Result<(), NotPorted> {
        for sql in [
            "delete from categoryoptioncombos_categoryoptions where categoryoptioncomboid = $1",
            "delete from categorycombos_optioncombos where categoryoptioncomboid = $1",
            "delete from categoryoptioncombo where categoryoptioncomboid = $1",
        ] {
            (sqlx::query(sql).bind(combo.id).execute(&mut *self.tx).await).map_err(|e| match e
                .as_database_error()
                .is_some_and(|e| e.is_foreign_key_violation())
            {
                true => NotPorted("option combo in use"),
                false => db(e),
            })?;
        }
        sqlx::query(
            "insert into deletedobject (deletedobjectid, klass, uid, deleted_at, deleted_by) values \
             (nextval('deletedobject_sequence'), 'CategoryOptionCombo', $1, $2::timestamp, $3) \
             on conflict do nothing",
        )
        .bind(&combo.uid)
        .bind(time::format_iso_millis(time::now_millis()))
        .bind(self.username)
        .execute(&mut *self.tx)
        .await
        .map_err(db)?;
        Ok(())
    }

    /// `SqlViewController#preUpdateEntity` takes the view out of the jobs that update it.
    async fn check_sql_view(&mut self, uid: &str) -> Result<(), NotPorted> {
        if self.target.schema.singular != SQL_VIEW {
            return Ok(());
        }
        let in_job: bool = sqlx::query_scalar(
            "select exists (select 1 from jobconfiguration where \
             jobtype = 'MATERIALIZED_SQL_VIEW_UPDATE' \
             and position($1 in jsonbjobparameters::text) > 0)",
        )
        .bind(uid)
        .fetch_one(&mut *self.tx)
        .await
        .map_err(db)?;
        (!in_job)
            .then_some(())
            .ok_or(NotPorted("job of a SQL view"))
    }

    /// `DataValueService#checkNoDataValueBecomesInaccessible`, for other categories.
    async fn check_no_data(&mut self, id: i64) -> Result<(), NotPorted> {
        if self.changed_members.is_empty() {
            return Ok(());
        }
        let exists: bool = sqlx::query_scalar(
            "select exists (select 1 from categorycombos_optioncombos m join datavalue v \
             on v.categoryoptioncomboid = m.categoryoptioncomboid where m.categorycomboid = $1) \
             or exists (select 1 from categorycombos_optioncombos m join datavalue v \
             on v.attributeoptioncomboid = m.categoryoptioncomboid where m.categorycomboid = $1)",
        )
        .bind(id)
        .fetch_one(&mut *self.tx)
        .await
        .map_err(db)?;
        (!exists)
            .then_some(())
            .ok_or(NotPorted("data of a category combo"))
    }

    /// The combo `default` is Java's: it has its option combo without being given one.
    fn check_category_combo(
        &self,
        payload: &Payload,
        before: Option<&ObjectState>,
    ) -> Result<(), NotPorted> {
        let default = Some(Stored::Text(Some("default".into())));
        let is_default =
            |values: &BTreeMap<&'static str, Stored>| values.get("name") == default.as_ref();
        if self.option_combo_limits.is_some()
            && (is_default(&payload.values) || before.is_some_and(|b| is_default(&b.values)))
        {
            return Err(NotPorted("default category combo"));
        }
        Ok(())
    }

    /// See [`PARENT_LISTS`].
    async fn note_parent(&mut self, id: i64) -> Result<(), NotPorted> {
        let singular = &self.target.schema.singular;
        let Some((_, property, ..)) = PARENT_LISTS.iter().find(|(t, ..)| t == singular) else {
            return Ok(());
        };
        let sql = format!(
            "select {} from {} where {} = $1",
            self.target.column(property)?,
            self.target.table,
            self.target.id_column
        );
        let parent: Option<i64> = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
        self.programs.extend(parent);
        Ok(())
    }

    /// Writes the collection of a new or updated object.
    async fn store_members(
        &mut self,
        id: i64,
        payload: &Payload,
        now: i64,
    ) -> Result<(), NotPorted> {
        if self.target.schema.singular == PROGRAM_INDICATOR {
            self.store_boundaries(id, payload, now).await?;
        }
        if self.target.schema.singular == TRACKED_ENTITY_TYPE {
            self.store_type_attributes(id, payload, now).await?;
        }
        if self.target.schema.singular == PROGRAM {
            self.store_program_attributes(id, payload, now).await?;
        }
        if self.target.schema.singular == PROGRAM_STAGE {
            self.store_stage_elements(id, payload, now).await?;
        }
        if self.target.schema.singular == DATA_SET {
            self.store_set_elements(id, payload).await?;
        }
        if self.target.schema.singular == VALIDATION_RULE {
            self.store_levels(id, payload).await?;
        }
        if self.target.schema.singular == DATA_SET_NOTIFICATION {
            self.store_channels(id, payload).await?;
        }
        if self.target.schema.singular == USER_ROLE {
            self.store_role_texts(id, &payload.role_texts).await?;
        }
        if !self.target.collection.as_ref().is_some_and(|c| c.embedded) {
            self.set_members(id, &payload.members).await?;
            let target = self.target;
            for c in &target.more_collections {
                let uids = payload.more_members.get(c.field).map_or(&[][..], |m| m);
                let changed = self.set_collection(c, id, uids).await?;
                self.more_changed.push(changed);
            }
            return Ok(());
        }
        if self.target.schema.singular == DASHBOARD {
            return self.store_dashboard_items(id, &payload.items, now).await;
        }
        self.old_legends = sqlx::query_scalar(
            "delete from maplegend where maplegendsetid = $1 returning maplegendid",
        )
        .bind(id)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db)?;
        for l in &payload.legends {
            let new = sqlx::query_scalar(
                "insert into maplegend (maplegendid, uid, created, lastupdated, code, name, color, \
                 image, startvalue, endvalue, translations, maplegendsetid) values \
                 (nextval('hibernate_sequence'), $1, $2::timestamp, $3::timestamp, $4, $5, $6, $7, \
                 $8, $9, $10::jsonb, $11) returning maplegendid",
            )
            .bind(&l.uid)
            .bind(time::format_iso_millis(l.created.unwrap_or(now)))
            .bind(time::format_iso_millis(now))
            .bind(&l.code)
            .bind(&l.name)
            .bind(&l.color)
            .bind(&l.image)
            .bind(l.start)
            .bind(l.end)
            .bind(Value::from(l.translations.clone()).to_string())
            .bind(id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
            self.new_legends.push(new);
        }
        Ok(())
    }

    async fn store_type_attributes(
        &mut self,
        id: i64,
        payload: &Payload,
        now: i64,
    ) -> Result<(), NotPorted> {
        let uid: String =
            sqlx::query_scalar("select uid from trackedentitytype where trackedentitytypeid = $1")
                .bind(id)
                .fetch_one(&mut *self.tx)
                .await
                .map_err(db)?;
        let named: Vec<String> = (payload.type_attributes.iter())
            .map(|a| a.attribute.clone())
            .collect();
        let others = |a: &TypeAttribute| a.of.as_ref().is_some_and(|of| *of != uid);
        let distinct: std::collections::BTreeSet<_> = named.iter().collect();
        if distinct.len() < named.len() || payload.type_attributes.iter().any(others) {
            return Err(NotPorted("payload: attribute of a type"));
        }
        let to = Referenced::of("org.hisp.dhis.trackedentity.TrackedEntityAttribute")
            .ok_or(NotPorted("property mapping"))?;
        let attributes = self.resolve(to, &named).await?;
        let gone: Vec<i64> = sqlx::query_scalar(
            "delete from trackedentitytypeattribute where trackedentitytypeid = $1 \
             returning trackedentitytypeattributeid",
        )
        .bind(id)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db)?;
        (self.boundaries).extend(gone.into_iter().map(|id| (Change::Delete, id)));
        for ((a, attribute), position) in payload.type_attributes.iter().zip(attributes).zip(1..) {
            let new: i64 = sqlx::query_scalar(
                "insert into trackedentitytypeattribute (trackedentitytypeattributeid, uid, created, \
                 lastupdated, code, trackedentitytypeid, trackedentityattributeid, displayinlist, \
                 mandatory, searchable, sort_order) values (nextval('hibernate_sequence'), $1, \
                 $2::timestamp, $3::timestamp, $4, $5, $6, $7, $8, $9, $10) \
                 returning trackedentitytypeattributeid",
            )
            .bind(&a.uid)
            .bind(time::format_iso_millis(a.created.unwrap_or(now)))
            .bind(time::format_iso_millis(now))
            .bind(&a.code)
            .bind(id)
            .bind(attribute)
            .bind(a.display_in_list)
            .bind(a.mandatory)
            .bind(a.searchable)
            .bind(position)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
            self.boundaries.push((Change::Insert, new));
        }
        Ok(())
    }

    async fn store_program_attributes(
        &mut self,
        id: i64,
        payload: &Payload,
        now: i64,
    ) -> Result<(), NotPorted> {
        let uid: String = sqlx::query_scalar("select uid from program where programid = $1")
            .bind(id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
        let given = &payload.program_attributes;
        let others = |a: &ProgramAttribute| a.of.as_ref().is_some_and(|of| *of != uid);
        let named: Vec<String> = given.iter().map(|a| a.attribute.clone()).collect();
        let distinct: std::collections::BTreeSet<_> = named.iter().collect();
        if distinct.len() < named.len() || given.iter().any(others) {
            return Err(NotPorted("payload: attribute of a program"));
        }
        let to = Referenced::of("org.hisp.dhis.trackedentity.TrackedEntityAttribute")
            .ok_or(NotPorted("property mapping"))?;
        let attributes = self.resolve(to, &named).await?;
        let gone: Vec<i64> = sqlx::query_scalar(
            "delete from program_attributes where programid = $1 \
             returning programtrackedentityattributeid",
        )
        .bind(id)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db)?;
        (self.boundaries).extend(gone.into_iter().map(|id| (Change::Delete, id)));
        for ((a, attribute), position) in given.iter().zip(attributes).zip(1..) {
            let new: i64 = sqlx::query_scalar(
                "insert into program_attributes (programtrackedentityattributeid, uid, created, \
                 lastupdated, code, programid, trackedentityattributeid, displayinlist, mandatory, \
                 sort_order, allowfuturedate, renderoptionsasradio, rendertype, searchable) values \
                 (nextval('hibernate_sequence'), $1, $2::timestamp, $3::timestamp, $4, $5, $6, $7, \
                 $8, $9, $10, $11, $12::jsonb, $13) returning programtrackedentityattributeid",
            )
            .bind(&a.uid)
            .bind(time::format_iso_millis(a.created.unwrap_or(now)))
            .bind(time::format_iso_millis(now))
            .bind(&a.code)
            .bind(id)
            .bind(attribute)
            .bind(a.display_in_list)
            .bind(a.mandatory)
            .bind(position)
            .bind(a.allow_future_date)
            .bind(a.options_as_radio)
            .bind(a.render_type.as_ref().map(Value::to_string))
            .bind(a.searchable)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
            self.boundaries.push((Change::Insert, new));
        }
        Ok(())
    }

    async fn store_stage_elements(
        &mut self,
        id: i64,
        payload: &Payload,
        now: i64,
    ) -> Result<(), NotPorted> {
        let uid: String =
            sqlx::query_scalar("select uid from programstage where programstageid = $1")
                .bind(id)
                .fetch_one(&mut *self.tx)
                .await
                .map_err(db)?;
        let elements = &payload.stage_elements;
        let others = |e: &StageElement| e.of.as_ref().is_some_and(|of| *of != uid);
        let named: Vec<String> = elements.iter().map(|e| e.data_element.clone()).collect();
        let distinct: std::collections::BTreeSet<_> = named.iter().collect();
        if distinct.len() < named.len() || elements.iter().any(others) {
            return Err(NotPorted("payload: element of a stage"));
        }
        let to = Referenced::of(DATA_ELEMENT_CLASS).ok_or(NotPorted("property mapping"))?;
        let data_elements = self.resolve(to, &named).await?;
        let gone: Vec<i64> = sqlx::query_scalar(
            "delete from programstagedataelement where programstageid = $1 \
             returning programstagedataelementid",
        )
        .bind(id)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db)?;
        (self.boundaries).extend(gone.into_iter().map(|id| (Change::Delete, id)));
        let flags = STAGE_ELEMENT_FLAGS.map(|(_, column)| column).join(", ");
        let sql = format!(
            "insert into programstagedataelement (programstagedataelementid, uid, created, \
             lastupdated, code, programstageid, dataelementid, compulsory, sort_order, rendertype, \
             {flags}) values (nextval('hibernate_sequence'), $1, $2::timestamp, $3::timestamp, $4, \
             $5, $6, $7, $8, $9::jsonb, $10, $11, $12, $13, $14, $15) \
             returning programstagedataelementid"
        );
        for (e, data_element) in elements.iter().zip(data_elements) {
            let mut insert = sqlx::query_scalar(AssertSqlSafe(sql.clone()))
                .bind(&e.uid)
                .bind(time::format_iso_millis(e.created.unwrap_or(now)))
                .bind(time::format_iso_millis(now))
                .bind(&e.code)
                .bind(id)
                .bind(data_element)
                .bind(e.compulsory)
                .bind(e.sort_order)
                .bind(e.render_type.as_ref().map(Value::to_string));
            for (name, _) in STAGE_ELEMENT_FLAGS {
                insert = insert.bind(e.flags.get(name).copied().flatten());
            }
            let new: i64 = insert.fetch_one(&mut *self.tx).await.map_err(db)?;
            self.boundaries.push((Change::Insert, new));
        }
        Ok(())
    }

    async fn store_set_elements(&mut self, id: i64, payload: &Payload) -> Result<(), NotPorted> {
        let uid: String = sqlx::query_scalar("select uid from dataset where datasetid = $1")
            .bind(id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
        let elements = &payload.set_elements;
        let others = |e: &SetElement| e.of.as_ref().is_some_and(|of| *of != uid);
        let distinct: std::collections::BTreeSet<_> =
            elements.iter().map(|e| &e.data_element).collect();
        if distinct.len() < elements.len() || elements.iter().any(others) {
            return Err(NotPorted("payload: element of a data set"));
        }
        let to = Referenced::of(DATA_ELEMENT_CLASS).ok_or(NotPorted("property mapping"))?;
        let named: Vec<String> = elements.iter().map(|e| e.data_element.clone()).collect();
        let data_elements = self.resolve(to, &named).await?;
        let gone: Vec<(i32, i64)> = sqlx::query_as(
            "delete from datasetelement where datasetid = $1 \
             returning datasetelementid, dataelementid",
        )
        .bind(id)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db)?;
        for (element, data_element) in gone {
            (self.boundaries).push((Change::Delete, element.into()));
            self.data_elements.push(data_element);
        }
        for (element, data_element) in elements.iter().zip(data_elements) {
            let combo = match &element.category_combo {
                None => None,
                Some(combo) => {
                    let to = Referenced::of(CATEGORY_COMBO).ok_or(NotPorted("property mapping"))?;
                    let ids = self.resolve(to, std::slice::from_ref(combo)).await?;
                    ids.first().copied()
                }
            };
            let new: i32 = sqlx::query_scalar(
                "insert into datasetelement (datasetelementid, datasetid, dataelementid, \
                 categorycomboid) values (nextval('hibernate_sequence'), $1, $2, $3) \
                 returning datasetelementid",
            )
            .bind(id)
            .bind(data_element)
            .bind(combo)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
            self.boundaries.push((Change::Insert, new.into()));
            self.data_elements.push(data_element);
        }
        Ok(())
    }

    /// `DataSetObjectBundleHook`: takes what a data set no longer has out of its sections, and saves
    /// all of them. Not for a patch, which comes without the sections.
    async fn prune_sections(&mut self, id: i64, payload: &Payload) -> Result<(), NotPorted> {
        let sections: Vec<(i64, String)> = sqlx::query_as(
            "select sectionid, uid from section where datasetid = $1 order by sortorder, sectionid",
        )
        .bind(id)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db)?;
        if sections.is_empty() {
            return Ok(());
        }
        let removed: Vec<String> = sqlx::query_scalar(
            "select i.uid from datasetindicators d join indicator i using (indicatorid) \
             where d.datasetid = $1 and i.uid <> all($2)",
        )
        .bind(id)
        .bind(&payload.members)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db)?;
        let schema = registered::by_singular(SECTION).ok_or(NotPorted("not registered"))?;
        let target = Arc::new(Target::of(schema)?);
        let elements = &payload.set_elements;
        let stays = |list: &str, uid: &String| match list {
            "dataElements" => elements.iter().any(|e| e.data_element == *uid),
            _ => !removed.contains(uid),
        };
        let mut audits = Vec::new();
        let mut w = self.of(&target);
        for (section, uid) in &sections {
            let persisted = w.lock_with_any(uid).await?;
            let mut state = w.state_with_attributes(&persisted).await?;
            // not the greyed fields
            state.only_members = true;
            let first = target.collection.iter().map(|c| c.field);
            for (c, field) in target.collections().zip(first.map(Some).chain([None; 2])) {
                let list = match field {
                    Some(_) => state.members.get_or_insert_default(),
                    None => state.more_members.entry(c.field).or_default(),
                };
                let before = list.len();
                list.retain(|uid| stays(c.name, uid));
                if list.len() < before {
                    let list = list.clone();
                    w.set_collection(c, *section, &list).await?;
                }
            }
            if w.audited {
                let object = state.clone();
                let mut entry = Entry::new(AuditType::Update, state, &object);
                entry.of = Some((target.clone(), uid.clone()));
                audits.push(entry);
            }
        }
        self.audits.append(&mut audits);
        self.sections = sections.into_iter().map(|(id, _)| id).collect();
        Ok(())
    }

    async fn store_boundaries(
        &mut self,
        id: i64,
        payload: &Payload,
        now: i64,
    ) -> Result<(), NotPorted> {
        let program: i64 = sqlx::query_scalar(
            "select programid from programindicator where programindicatorid = $1",
        )
        .bind(id)
        .fetch_one(&mut *self.tx)
        .await
        .map_err(db)?;
        if !self.programs.contains(&program) {
            self.programs.push(program);
        }
        let gone: Vec<i64> = sqlx::query_scalar(
            "delete from periodboundary where programindicatorid = $1 returning periodboundaryid",
        )
        .bind(id)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db)?;
        (self.boundaries).extend(gone.into_iter().map(|id| (Change::Delete, id)));
        for b in &payload.boundaries {
            let offset_type: Option<i32> = match &b.offset_type {
                None => None,
                Some(name) => {
                    let id =
                        sqlx::query_scalar("select periodtypeid from periodtype where name = $1")
                            .bind(name)
                            .fetch_optional(&mut *self.tx)
                            .await
                            .map_err(db)?;
                    Some(id.ok_or(NotPorted("payload: period type"))?)
                }
            };
            let new: i64 = sqlx::query_scalar(
                "insert into periodboundary (periodboundaryid, uid, created, lastupdated, code, \
                 boundarytarget, analyticsperiodboundarytype, offsetperiods, offsetperiodtypeid, \
                 programindicatorid) values (nextval('hibernate_sequence'), $1, $2::timestamp, \
                 $3::timestamp, $4, $5, $6, $7, $8, $9) returning periodboundaryid",
            )
            .bind(&b.uid)
            .bind(time::format_iso_millis(b.created.unwrap_or(now)))
            .bind(time::format_iso_millis(now))
            .bind(&b.code)
            .bind(&b.target)
            .bind(&b.kind)
            .bind(b.offset)
            .bind(offset_type)
            .bind(id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
            self.boundaries.push((Change::Insert, new));
        }
        Ok(())
    }

    /// Makes `uids` the elements of the collection, in this order.
    async fn set_members(&mut self, id: i64, uids: &[String]) -> Result<(), NotPorted> {
        let target = self.target;
        if let Some(c) = &target.collection {
            self.changed_members = self.set_collection(c, id, uids).await?;
        }
        Ok(())
    }

    /// Returns which elements have come or gone.
    async fn set_collection(
        &mut self,
        c: &Collection,
        id: i64,
        uids: &[String],
    ) -> Result<Vec<i64>, NotPorted> {
        if c.embedded {
            return Err(NotPorted("collection of embedded objects"));
        }
        let new = self.resolve(c.element, uids).await?;
        if c.by_reference {
            self.check_same_elements(c, id, &new).await?;
            return Ok(Vec::new());
        }

        let sql = format!(
            "select {} from {} where {} = $1 order by {}",
            c.element_column,
            c.table,
            c.key_column,
            c.index_column.unwrap_or(c.element_column)
        );
        let old: Vec<i64> = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(id)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(db)?;
        // without any Java counts the stored ones
        let count = if new.is_empty() { old.len() } else { new.len() };
        if self.max_members.is_some_and(|max| count > max) {
            return Err(NotPorted("too many members"));
        }
        let (new_set, old_set): (
            std::collections::BTreeSet<i64>,
            std::collections::BTreeSet<i64>,
        ) = (new.iter().copied().collect(), old.iter().copied().collect());
        let moves =
            (old.iter().enumerate()).any(|(i, id)| new.get(i) != Some(id) && new_set.contains(id));
        if self.target.write_type.unique_members && moves {
            return Err(NotPorted("list order of unique members"));
        }
        let changed: Vec<i64> = new_set.symmetric_difference(&old_set).copied().collect();
        if !changed.is_empty() && self.target.schema.singular == USER_GROUP && c.field == "members"
        {
            // `DefaultAclService#userGroupInfoCache`: for an hour Java would let those in who have
            // just been taken out. No message empties it.
            return Err(NotPorted("members of a user group"));
        }
        // a list is written anew, as positions may have changed
        let (gone, added): (Vec<i64>, Vec<i64>) = if c.index_column.is_some() {
            (old, new)
        } else {
            (
                old_set.difference(&new_set).copied().collect(),
                new_set.difference(&old_set).copied().collect(),
            )
        };
        if !gone.is_empty() {
            let sql = format!(
                "delete from {} where {} = $1 and {} = any($2)",
                c.table, c.key_column, c.element_column
            );
            sqlx::query(AssertSqlSafe(sql))
                .bind(id)
                .bind(gone)
                .execute(&mut *self.tx)
                .await
                .map_err(db)?;
        }
        if !added.is_empty() {
            let (index, position) = match (c.index_column, self.target.write_type.first_position) {
                (Some(column), Some(first)) => {
                    (format!(", {column}"), format!(", (m.n - 1 + {first})::int"))
                }
                (None, _) => (String::new(), String::new()),
                (Some(_), None) => return Err(NotPorted("list positions")),
            };
            let sql = format!(
                "insert into {} ({}, {}{index}) select $1, m.id{position} \
                 from unnest($2::bigint[]) with ordinality m(id, n)",
                c.table, c.key_column, c.element_column
            );
            sqlx::query(AssertSqlSafe(sql))
                .bind(id)
                .bind(added)
                .execute(&mut *self.tx)
                .await
                .map_err(db)?;
        }
        Ok(changed)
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
        if self.target.write_type.never_deleted {
            return Err(NotPorted("deletion: special handler"));
        }
        if !dhis_acl::can_delete(self.user, self.target.schema, &persisted.sharing) {
            return Err(NotPorted("not allowed"));
        }
        // The deletion handlers also update each member; those of the sets this object is in have
        // foreign keys.
        let audited = match self.audited {
            true => Some(self.state_with_attributes(persisted).await?),
            false => None,
        };
        if self.target.schema.singular == DASHBOARD {
            self.delete_dashboard_items(persisted.id).await?;
        } else if let Some(c) = &self.target.collection {
            let sql = format!(
                "delete from {} where {} = $1 returning {}",
                c.table, c.key_column, c.element_column
            );
            self.changed_members = sqlx::query_scalar(AssertSqlSafe(sql))
                .bind(persisted.id)
                .fetch_all(&mut *self.tx)
                .await
                .map_err(db)?;
            if self.changed_members.is_empty() || self.target.write_type.deleted_with_members {
            } else if self.target.write_type.members_updated {
                self.update_members(c).await?;
            } else {
                return Err(NotPorted("deletion: has members"));
            }
        }
        for c in &self.target.more_collections {
            let sql = format!("delete from {} where {} = $1", c.table, c.key_column);
            let gone = sqlx::query(AssertSqlSafe(sql))
                .bind(persisted.id)
                .execute(&mut *self.tx)
                .await
                .map_err(db)?;
            if gone.rows_affected() > 0 && !self.target.write_type.deleted_with_members {
                return Err(NotPorted("deletion: has members"));
            }
        }
        if let Some(mut state) = audited {
            // set on the object before it goes
            let user = Some(self.user.uid.to_string());
            let other_user = state.last_updated_by != user;
            state.deleted = true;
            // but not before `DocumentService` has deleted a document
            if self.target.schema.singular != DOCUMENT {
                state.last_updated_by = user;
            }
            let has_list = self.target.collection.is_some()
                || [TRACKED_ENTITY_TYPE, USER_ROLE].contains(&&*self.target.schema.singular);
            // `validateUserRoleDelete` has looked at them
            let authorities = match self.target.schema.singular.as_str() {
                USER_ROLE if !self.user.superuser => {
                    Some(self.role_authorities(persisted.id).await?)
                }
                _ => None,
            };
            if other_user && has_list {
                let mut state = state.clone();
                state.only_authorities = (authorities.as_ref())
                    .map(|a| Value::Array(vec![serde_json::json!({}); a.len()]));
                self.audit(AuditType::Update, state);
            }
            state.only_authorities = authorities.map(Value::from);
            self.audit(AuditType::Delete, state);
        }
        self.check_role_deletion(persisted).await?;
        self.check_level_deletion(persisted).await?;
        // the parts go with it
        let parts = match self.target.schema.singular.as_str() {
            TRACKED_ENTITY_TYPE => {
                "delete from trackedentitytypeattribute where trackedentitytypeid = $1 \
                 returning trackedentitytypeattributeid"
            }
            DATA_SET_NOTIFICATION => {
                "delete from datasetnotificationtemplate_deliverychannel \
                 where datasetnotificationtemplateid = $1 returning datasetnotificationtemplateid"
            }
            _ => "",
        };
        if !parts.is_empty() {
            let gone: Vec<i64> = sqlx::query_scalar(parts)
                .bind(persisted.id)
                .fetch_all(&mut *self.tx)
                .await
                .map_err(db)?;
            if self.target.schema.singular == TRACKED_ENTITY_TYPE {
                (self.boundaries).extend(gone.into_iter().map(|id| (Change::Delete, id)));
            }
        }
        if self.target.schema.singular == PROGRAM_RULE_ACTION {
            let rule: Option<i64> = sqlx::query_scalar(
                "select programruleid from programruleaction where programruleactionid = $1",
            )
            .bind(persisted.id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
            self.programs.extend(rule);
        }
        self.note_parent(persisted.id).await?;
        self.record_deletion(persisted.id).await?;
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

    /// What the deletion handlers of Java do with the members of a group that goes: each has been
    /// updated now and by the user, who has to be allowed to.
    async fn update_members(&mut self, c: &Collection) -> Result<(), NotPorted> {
        let target = Arc::new(Target::of(c.element.schema)?);
        let data_element = target.schema.singular == DATA_ELEMENT;
        let ids = self.changed_members.clone();
        if target.has("sharing") {
            // `HibernateIdentifiableObjectStore#update` refuses what the user may not update
            let sql = format!(
                "select {}::text from {} where {id} = any($1) order by {id} for update",
                target.column("sharing")?,
                target.table,
                id = target.id_column
            );
            let all: Vec<Option<String>> = sqlx::query_scalar(AssertSqlSafe(sql))
                .bind(&ids)
                .fetch_all(&mut *self.tx)
                .await
                .map_err(db)?;
            for sharing in all {
                let sharing = acl_sharing(sharing.as_deref()).ok_or(NotPorted("sharing"))?;
                if sharing.owner.is_none() {
                    // it would get one
                    return Err(NotPorted("deletion: member without an owner"));
                }
                if target.schema.shareable
                    && !dhis_acl::can_update(self.user, target.schema, &sharing)
                {
                    return Err(NotPorted("not allowed"));
                }
            }
        }
        if data_element && self.audited {
            let sql = "select exists(select from dataelement \
                       where dataelementid = any($1) and optionsetid is not null)";
            let option_set: bool = sqlx::query_scalar(sql)
                .bind(&ids)
                .fetch_one(&mut *self.tx)
                .await
                .map_err(db)?;
            if option_set {
                // Java fails to audit the member, an error 500 after the deletion
                return Err(NotPorted("deletion: member with an option set"));
            }
        }
        let user_id = self.user_id().await?;
        let now = time::format_iso_millis(time::now_millis());
        let mut audits = Vec::new();
        if self.audited {
            let sql = format!(
                "select {} from {} where {} = any($1) order by {}",
                c.element.uid, c.element.table, c.element.id, c.element.id
            );
            let uids: Vec<String> = sqlx::query_scalar(AssertSqlSafe(sql))
                .bind(&ids)
                .fetch_all(&mut *self.tx)
                .await
                .map_err(db)?;
            let mut w = self.of(&target);
            for uid in uids {
                let persisted = w.lock_unchecked(&uid).await?;
                let mut state = w.state_with_attributes(&persisted).await?;
                state.last_updated = Some(now.clone());
                state.last_updated_by = w.last_updated_by();
                if (target.collection.as_ref()).is_none_or(|c| c.index_column.is_none()) {
                    // the organisation unit levels are not loaded, unlike a list of legend sets
                    state.members = None;
                }
                state.only_members = true;
                if data_element {
                    // of what it refers to, only the default category combo is loaded
                    for f in target.fields.iter().filter(|f| f.reference.is_some()) {
                        if !w.is_default(f.property, state.values.get(f.name)).await? {
                            state.values.insert(f.name, Stored::Reference(None));
                        }
                    }
                }
                let object = state.clone();
                let mut entry = Entry::new(AuditType::Update, state, &object);
                entry.of = Some((target.clone(), uid));
                audits.push(entry);
            }
        }
        self.audits.append(&mut audits);
        let sql = format!(
            "update {} set {} = $2::timestamp, {} = $3 where {} = any($1)",
            target.table,
            target.column("lastUpdated")?,
            target.column("lastUpdatedBy")?,
            target.id_column
        );
        sqlx::query(AssertSqlSafe(sql))
            .bind(&ids)
            .bind(now)
            .bind(user_id)
            .execute(&mut *self.tx)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// The stored state, unless there is null in the place of the attribute values, which Java
    /// audits as a change of its own.
    async fn state_with_attributes(
        &mut self,
        persisted: &Persisted,
    ) -> Result<ObjectState, NotPorted> {
        let state = self.state(persisted).await?;
        if state.attribute_values.is_none() {
            return Err(NotPorted("metadata audit: attribute values"));
        }
        Ok(state)
    }

    /// The stored state.
    async fn state(&mut self, persisted: &Persisted) -> Result<ObjectState, NotPorted> {
        let (object, without_attribute_values) = self.members(persisted).await?;
        // read from a payload it would be null
        let pattern = |name: &str| {
            name == "pattern" && self.target.schema.singular == TRACKED_ENTITY_ATTRIBUTE
        };
        if (object.0.iter()).any(|(name, v)| v.get() == r#""""# && !pattern(name)) {
            return Err(NotPorted("metadata audit: empty string stored"));
        }
        let mut stored = payload(self.target, &object)?;
        // not in the object a patch is applied to, which therefore takes them away
        if self.target.schema.singular == REPORT {
            let periods: Option<String> =
                sqlx::query_scalar("select relativeperiods::text from report where reportid = $1")
                    .bind(persisted.id)
                    .fetch_one(&mut *self.tx)
                    .await
                    .map_err(db)?;
            let periods = serde_json::from_str(periods.as_deref().unwrap_or("null"))
                .map_err(|_| NotPorted("relative periods"))?;
            (stored.values).insert(RELATIVE_PERIODS_NAME, Stored::Json(periods));
        }
        let sql = format!(
            "select date_trunc('milliseconds', e.{})::text, date_trunc('milliseconds', e.{})::text, \
             u.uid from {} e left join userinfo u on u.userinfoid = {} where e.{} = $1",
            self.target.column("created")?,
            self.target.column("lastUpdated")?,
            self.target.table,
            (self.target.optional_column("lastUpdatedBy"))
                .map_or("null".into(), |column| format!("e.{column}")),
            self.target.id_column
        );
        type Row = (Option<String>, Option<String>, Option<String>);
        let (created, last_updated, last_updated_by): Row = sqlx::query_as(AssertSqlSafe(sql))
            .bind(persisted.id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
        if self.target.schema.singular == ORGANISATION_UNIT {
            let path = self.unit_path(persisted.id).await?;
            (stored.values).insert(UNIT_PATH, Stored::Text(Some(path)));
        }
        for (name, id) in self.expressions(persisted.id).await? {
            stored.values.insert(name, Stored::Row(id));
        }
        // Java shows none of the elements of a data set that it has read from the database
        stored.set_elements.clear();
        let boundaries = stored.part_uids();
        Ok(ObjectState {
            only_members: false,
            deleted: false,
            boundaries,
            levels: stored.levels.len() + stored.channels.len(),
            role_texts: stored.role_texts.each_ref().map(|t| t.len()),
            only_authorities: None,
            period_type: None,
            values: stored.values,
            sharing: persisted.sharing.clone(),
            translations: stored.translations,
            members: Some(stored.members),
            more_members: stored.more_members,
            attribute_values: (!without_attribute_values).then_some(stored.attribute_values),
            created: created.as_deref().map(iso_millis),
            created_by: persisted.creator.clone(),
            last_updated: last_updated.as_deref().map(iso_millis),
            last_updated_by,
        })
    }

    /// The object as the JSON `JsonPatchManager` applies a patch to, without what an update
    /// keeps anyway; and whether it has attribute values
    /// (`None` where the column is null).
    async fn members(&mut self, persisted: &Persisted) -> Result<(Members, bool), NotPorted> {
        let mut columns: Vec<(&str, &str)> = (self.target.fields.iter())
            .map(|f| (f.name, f.column))
            .collect();
        if let Some(column) = self.target.optional_column("translations") {
            columns.push(("translations", column));
        }
        if let Some(column) = self.target.optional_column("sharing") {
            columns.push(("sharing", column));
        }
        let references: BTreeMap<&str, Referenced> = (self.target.fields.iter())
            .filter_map(|f| Some((f.name, f.reference?)))
            .collect();
        let serialized: Vec<&str> = (self.target.fields.iter())
            .filter(|f| f.kind == Column::SerializedEnum)
            .map(|f| f.name)
            .collect();
        let of_kind = |name: &str, kind: Column| {
            (self.target.fields.iter()).any(|f| f.name == name && f.kind == kind)
        };
        let object: Vec<String> = (columns.iter())
            .map(|(name, column)| match references.get(name) {
                Some(o) => format!(
                    "'{name}', (select json_build_object('id', x.{}) from {} x where x.{} = e.{column})",
                    o.uid, o.table, o.id
                ),
                None if serialized.contains(name) => {
                    format!("'{name}', substring(encode(e.{column}, 'escape') from '[^A-Z_]([A-Z_]+)$')")
                }
                None if of_kind(name, Column::Expression) => format!(
                    "'{name}', (select json_build_object('expression', x.expression, \
                     'description', x.description, 'slidingWindow', x.slidingwindow, \
                     'missingValueStrategy', x.missingvaluestrategy, \
                     'translations', coalesce(x.translations, '[]')) \
                     from expression x where x.expressionid = e.{column})"
                ),
                None if of_kind(name, Column::Constraint) => format!(
                    "'{name}', (select json_strip_nulls(json_build_object(\
                     'relationshipEntity', x.entity, \
                     'trackedEntityType', (select json_build_object('id', t.uid) \
                     from trackedentitytype t where t.trackedentitytypeid = x.trackedentitytypeid), \
                     'program', (select json_build_object('id', p.uid) \
                     from program p where p.programid = x.programid), \
                     'programStage', (select json_build_object('id', s.uid) \
                     from programstage s where s.programstageid = x.programstageid), \
                     'trackerDataView', x.dataview)) \
                     from relationshipconstraint x where x.relationshipconstraintid = e.{column})"
                ),
                None if of_kind(name, Column::PeriodType) => format!(
                    "'{name}', (select x.name from periodtype x where x.periodtypeid = e.{column})"
                ),
                None if *name == "reportParams" => {
                    let [(period, a), (unit, b)] = REPORT_PARAMS;
                    format!(
                        "'{name}', case when coalesce(e.{a}, e.{b}) is not null then \
                         json_build_object('{period}', coalesce(e.{a}, false), \
                         '{unit}', coalesce(e.{b}, false)) end"
                    )
                }
                None if of_kind(name, Column::JsonText) => format!("'{name}', e.{column}::text"),
                None => format!("'{name}', e.{column}"),
            })
            .collect();
        // PostgreSQL takes 100 arguments at most, two for each
        let mut parts = object.chunks(40);
        let mut object = parts.next().unwrap_or_default().join(", ");
        let more: String = parts
            .map(|part| format!(", json_build_object({})::text", part.join(", ")))
            .collect();
        if self.target.schema.singular == VALIDATION_RULE {
            object.push_str(&format!(
                ", '{LEVELS}', (select coalesce(json_agg(l.organisationunitlevel), '[]') \
                 from validationruleorganisationunitlevels l where l.validationruleid = e.{})",
                self.target.id_column
            ));
        }
        let collection = self.target.collection.as_ref();
        if self.target.schema.singular == DASHBOARD {
            let objects: String = (ITEM_OBJECTS.iter())
                .filter_map(|(name, klass, column)| {
                    let Referenced { table, id, uid, .. } = Referenced::of(klass)?;
                    Some(format!(
                        ", '{name}', (select json_build_object('id', x.{uid}) \
                         from {table} x where x.{id} = i.{column})"
                    ))
                })
                .collect();
            let lists: String = (ITEM_LISTS.iter())
                .filter_map(|(name, klass, links, column)| {
                    let Referenced { table, id, uid, .. } = Referenced::of(klass)?;
                    Some(format!(
                        ", '{name}', (select coalesce(json_agg(json_build_object('id', x.{uid}) \
                         order by m.sort_order), '[]') from {links} m \
                         join {table} x on x.{id} = m.{column} \
                         where m.dashboarditemid = i.dashboarditemid)"
                    ))
                })
                .collect();
            object.push_str(&format!(
                ", 'dashboardItems', (select coalesce(json_agg(json_strip_nulls(json_build_object(\
                 'id', i.uid, 'created', to_char(i.created, 'YYYY-MM-DD\"T\"HH24:MI:SS.MS'), \
                 'code', i.code, 'text', i.textcontent, 'messages', i.messages, \
                 'appKey', i.appkey, 'shape', i.shape, 'x', i.x, 'y', i.y, 'height', i.height, \
                 'width', i.width, 'translations', coalesce(i.translations, '[]'), \
                 'lastUpdatedBy', i.lastupdatedby{objects}{lists})) order by d.sort_order), '[]') \
                 from dashboard_items d join dashboarditem i using (dashboarditemid) \
                 where d.dashboardid = e.{})",
                self.target.id_column
            ));
        } else if let Some(c) = collection.filter(|c| c.embedded) {
            object.push_str(&format!(
                ", '{}', (select coalesce(json_agg(json_strip_nulls(json_build_object(\
                 'id', l.uid, 'created', to_char(l.created, 'YYYY-MM-DD\"T\"HH24:MI:SS.MS'), \
                 'code', l.code, 'name', l.name, 'color', l.color, 'image', l.image, \
                 'startValue', l.startvalue, 'endValue', l.endvalue, 'translations', l.translations, \
                 'lastUpdatedBy', l.lastupdatedby)) order by l.uid), '[]') \
                 from maplegend l where l.maplegendsetid = e.{})",
                c.name, self.target.id_column
            ));
        }
        for c in self.target.collections().filter(|c| !c.embedded) {
            let Referenced { table, id, uid, .. } = c.element;
            object.push_str(&format!(
                ", '{}', (select coalesce(json_agg(json_build_object('id', x.{uid}) order by {}), '[]') \
                 from {} m join {table} x on x.{id} = m.{} where m.{} = e.{})",
                c.name,
                c.index_column.map_or(format!("x.{uid}"), |i| format!("m.{i}, x.{id}")),
                c.table,
                c.element_column,
                c.key_column,
                self.target.id_column
            ));
        }
        if self.target.schema.singular == PROGRAM_INDICATOR {
            object.push_str(&format!(
                ", '{BOUNDARIES}', (select coalesce(json_agg(json_strip_nulls(json_build_object(\
                 'id', b.uid, 'created', to_char(b.created, 'YYYY-MM-DD\"T\"HH24:MI:SS.MS'), \
                 'code', b.code, 'boundaryTarget', b.boundarytarget, \
                 'analyticsPeriodBoundaryType', b.analyticsperiodboundarytype, \
                 'offsetPeriods', b.offsetperiods, 'offsetPeriodType', t.name, \
                 'lastUpdatedBy', b.lastupdatedby)) order by b.uid), '[]') \
                 from periodboundary b left join periodtype t \
                 on t.periodtypeid = b.offsetperiodtypeid where b.programindicatorid = e.{})",
                self.target.id_column
            ));
        }
        if self.target.schema.singular == DATA_SET_NOTIFICATION {
            object.push_str(&format!(
                ", '{CHANNELS}', (select coalesce(json_agg(c.deliverychannel), '[]') \
                 from datasetnotificationtemplate_deliverychannel c \
                 where c.datasetnotificationtemplateid = e.{})",
                self.target.id_column
            ));
        }
        if self.target.schema.singular == USER_ROLE {
            for (name, table, column) in ROLE_TEXTS {
                object.push_str(&format!(
                    ", '{name}', (select coalesce(json_agg(t.{column}), '[]') \
                     from {table} t where t.userroleid = e.{})",
                    self.target.id_column
                ));
            }
        }
        if self.target.schema.singular == TRACKED_ENTITY_TYPE {
            object.push_str(&format!(
                ", '{TYPE_ATTRIBUTES}', (select coalesce(json_agg(json_strip_nulls(json_build_object(\
                 'id', a.uid, 'created', to_char(a.created, 'YYYY-MM-DD\"T\"HH24:MI:SS.MS'), \
                 'code', a.code, 'trackedEntityAttribute', json_build_object('id', t.uid), \
                 'displayInList', a.displayinlist, 'mandatory', a.mandatory, \
                 'searchable', a.searchable, 'lastUpdatedBy', a.lastupdatedby)) \
                 order by a.sort_order), '[]') from trackedentitytypeattribute a \
                 join trackedentityattribute t using (trackedentityattributeid) \
                 where a.trackedentitytypeid = e.{})",
                self.target.id_column
            ));
        }
        if self.target.schema.singular == DATA_SET {
            object.push_str(&format!(
                ", '{SET_ELEMENTS}', (select coalesce(json_agg(json_strip_nulls(json_build_object(\
                 'dataSet', json_build_object('id', e.uid), \
                 'dataElement', json_build_object('id', d.uid), \
                 'categoryCombo', (select json_build_object('id', c.uid) from categorycombo c \
                 where c.categorycomboid = s.categorycomboid))) order by d.uid), '[]') \
                 from datasetelement s join dataelement d using (dataelementid) \
                 where s.datasetid = e.{})",
                self.target.id_column
            ));
        }
        if self.target.schema.singular == PROGRAM {
            object.push_str(&format!(
                ", '{PROGRAM_ATTRIBUTES_NAME}', (select coalesce(json_agg(json_strip_nulls(\
                 json_build_object('id', a.uid, \
                 'created', to_char(a.created, 'YYYY-MM-DD\"T\"HH24:MI:SS.MS'), \
                 'code', a.code, 'trackedEntityAttribute', json_build_object('id', t.uid), \
                 'displayInList', a.displayinlist, 'mandatory', a.mandatory, \
                 'allowFutureDate', a.allowfuturedate, \
                 'renderOptionsAsRadio', a.renderoptionsasradio, 'renderType', a.rendertype, \
                 'searchable', a.searchable, 'lastUpdatedBy', a.lastupdatedby)) \
                 order by a.sort_order), '[]') from program_attributes a \
                 join trackedentityattribute t using (trackedentityattributeid) \
                 where a.programid = e.{})",
                self.target.id_column
            ));
        }
        if self.target.schema.singular == PROGRAM_STAGE {
            let flags = STAGE_ELEMENT_FLAGS.map(|(name, column)| format!("'{name}', s.{column}"));
            object.push_str(&format!(
                ", '{STAGE_ELEMENTS}', (select coalesce(json_agg(json_strip_nulls(json_build_object(\
                 'id', s.uid, 'created', to_char(s.created, 'YYYY-MM-DD\"T\"HH24:MI:SS.MS'), \
                 'code', s.code, 'dataElement', json_build_object('id', d.uid), \
                 'compulsory', s.compulsory, 'sortOrder', s.sort_order, \
                 'renderType', s.rendertype, {}, 'lastUpdatedBy', s.lastupdatedby)) \
                 order by s.sort_order, d.uid), '[]') from programstagedataelement s \
                 join dataelement d using (dataelementid) where s.programstageid = e.{})",
                flags.join(", "),
                self.target.id_column
            ));
        }
        let attribute_values = self.target.optional_column("attributeValues");
        if let Some(column) = attribute_values {
            object.push_str(&format!(
                ", 'attributeValues', (select coalesce(json_agg(json_build_object(\
                 'attribute', json_build_object('id', v.key), 'value', v.value -> 'value')), '[]') \
                 from jsonb_each(e.{column}) v)"
            ));
        }
        let sql = format!(
            "select array[json_build_object({object})::text{more}], {} from {} e where e.{} = $1",
            attribute_values.map_or("false".into(), |column| format!("e.{column} is null")),
            self.target.table,
            self.target.id_column
        );
        let (texts, without_attribute_values): (Vec<String>, bool) =
            sqlx::query_as(AssertSqlSafe(sql))
                .bind(persisted.id)
                .fetch_one(&mut *self.tx)
                .await
                .map_err(db)?;
        let mut object = Members(Vec::new());
        for text in texts {
            object.0.append(&mut members(text.as_bytes())?.0);
        }
        Ok((object, without_attribute_values))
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
        self.check_role(None, Some(persisted)).await?;
        let sharing = self.new_sharing(Some(given), None).await?;
        let mut a = Assignments::default();
        a.add(
            self.target.column("sharing")?,
            sharing_json(&sharing).to_string(),
            "::jsonb",
        )?;
        self.store_sharing(persisted, a, sharing).await
    }

    /// `SharingController#postSharing`.
    async fn set_access_control(
        &mut self,
        persisted: &Persisted,
        body: &[u8],
    ) -> Result<(), NotPorted> {
        let given = access_control(body)?;
        self.can_update(persisted)?;
        self.check_role(None, Some(persisted)).await?;
        if persisted.sharing.owner.is_none() {
            return Err(NotPorted("object without owner"));
        }
        // `SystemDefaultMetadataObject#isDefault`
        let sql = format!(
            "select {} = 'default' from {} where {} = $1",
            self.target.column("name")?,
            self.target.table,
            self.target.id_column
        );
        let default: bool = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(persisted.id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;
        if default {
            return Err(NotPorted("default object"));
        }
        let data_shareable = self.target.schema.data_shareable;
        let allowed = |access: Option<String>| match access {
            Some(a) if !data_shareable => Some(format!("{}------", &a[..2])),
            access => access,
        };
        let public = if dhis_acl::can_make_public(self.user, self.target.schema) {
            given.public
        } else {
            persisted.sharing.public.clone()
        };
        if public.as_deref().is_some_and(|a| !dhis_acl::is_valid(a)) {
            return Err(NotPorted("sharing"));
        }
        let users = self.known(USER, given.users).await?;
        let user_groups = self.known(USER_GROUP, given.user_groups).await?;
        let with_allowed = |accesses: BTreeMap<String, Option<String>>| {
            (accesses.into_iter())
                .map(|(id, access)| (id, allowed(access)))
                .collect()
        };
        let sharing = dhis_acl::Sharing {
            owner: persisted.sharing.owner.clone(),
            public: allowed(public),
            users: with_allowed(users),
            user_groups: with_allowed(user_groups),
        };
        let mut a = Assignments::default();
        a.add(
            self.target.column("sharing")?,
            sharing_json(&sharing).to_string(),
            "::jsonb",
        )?;
        self.loaded_groups = (sharing.user_groups.iter())
            .map(|(id, _)| id.clone())
            .collect();
        self.store_sharing(persisted, a, sharing).await
    }

    async fn store_sharing(
        &mut self,
        persisted: &Persisted,
        a: Assignments,
        sharing: dhis_acl::Sharing,
    ) -> Result<(), NotPorted> {
        let shared = sharing.clone();
        self.store(persisted, a, |state| state.sharing = sharing)
            .await?;
        if self.target.schema.singular != PROGRAM {
            return Ok(());
        }
        let (object, _) = self.members(persisted).await?;
        let stored = payload(self.target, &object)?;
        let stages = self.target.members_of(PROGRAM_STAGES, &stored).to_vec();
        let creator = persisted.creator.as_deref();
        self.share_with_stage(&stored.values, &stages, &shared, creator)
            .await
    }

    /// Those of the users or groups that `IdentifiableObjectManager#get` finds: that exist, and
    /// whose sharing lets the current user read them. Users have none, and it asks for no authority.
    async fn known(
        &mut self,
        singular: &str,
        mut given: BTreeMap<String, Option<String>>,
    ) -> Result<BTreeMap<String, Option<String>>, NotPorted> {
        if given.is_empty() {
            return Ok(given);
        }
        let schema = registered::by_singular(singular).ok_or(NotPorted("not registered"))?;
        let sql = match singular {
            USER => "select uid, null::text from userinfo where uid = any($1)",
            _ => "select uid, sharing::text from usergroup where uid = any($1)",
        };
        let uids: Vec<&String> = given.keys().collect();
        let found: Vec<(String, Option<String>)> = sqlx::query_as(sql)
            .bind(uids)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(db)?;
        let mut readable = Vec::new();
        for (uid, sharing) in found {
            let sharing = acl_sharing(sharing.as_deref()).ok_or(NotPorted("sharing"))?;
            if !schema.shareable || dhis_acl::can_read(self.user, schema, &sharing) {
                readable.push(uid);
            }
        }
        given.retain(|uid, _| readable.contains(uid));
        Ok(given)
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

    fn last_updated_by(&self) -> Option<String> {
        (self.target.has("lastUpdatedBy")).then(|| self.user.uid.to_string())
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
        let of_sharing = a
            .columns
            .contains(&self.target.column("sharing").unwrap_or_default());
        a.changed(self.target, user_id, now)?;
        if self.audited {
            let before = self.state_with_attributes(persisted).await?;
            let mut after = before.clone();
            change(&mut after);
            let changed = after.differs(&before);
            after.last_updated = Some(time::format_iso_millis(now));
            after.last_updated_by = self.last_updated_by();
            after.members = None;
            if of_sharing && self.target.schema.singular == VALIDATION_RULE {
                let id = "select periodtypeid from validationrule where validationruleid = $1";
                after.period_type = sqlx::query_scalar(id)
                    .bind(persisted.id)
                    .fetch_one(&mut *self.tx)
                    .await
                    .map_err(db)?;
            }
            if of_sharing && self.target.schema.singular == USER_ROLE && !self.user.superuser {
                // `validateSharingUpdate` has looked at them
                let shown = vec![serde_json::json!({}); after.role_texts[0]];
                after.only_authorities = Some(Value::Array(shown));
            }
            if self.target.schema.singular == DATA_APPROVAL_WORKFLOW {
                after.values.remove("periodType");
            }
            let groups = &self.loaded_groups;
            // nor does it load what the object refers to
            let write_type = self.target.write_type;
            if !write_type.references_loaded {
                (after.values).retain(|name, value| {
                    !matches!(value, Stored::Reference(_))
                        || write_type.audit_attributes.contains(name)
                        || *name == "notificationRecipients"
                            && matches!(value, Stored::Reference(Some(uid)) if groups.contains(uid))
                });
            }
            if changed {
                self.audit(AuditType::Update, after);
            }
        }
        self.execute_update(persisted, a).await
    }
}

/// The data elements and operands in an expression of numbers, `+ - * /` and parentheses. `None` if
/// it has anything else, or if it is not well-formed.
fn arithmetic_items(text: &str) -> Option<Vec<Vec<String>>> {
    let mut items = Vec::new();
    let mut rest = text;
    let mut depth = 0;
    // whether a value has to come next
    let mut value = true;
    loop {
        rest = rest.trim_start_matches([' ', '\t', '\n', '\r']);
        let Some(c) = rest.chars().next() else {
            return (!value && depth == 0).then_some(items);
        };
        match c {
            '(' if value => depth += 1,
            '-' if value => {}
            ')' if !value && depth > 0 => depth -= 1,
            '+' | '-' | '*' | '/' if !value => value = true,
            '#' if value => {
                let (item, after) = rest.strip_prefix("#{")?.split_once('}')?;
                let uids: Vec<String> = item.split('.').map(str::to_string).collect();
                if uids.len() > 2 || !uids.iter().all(|uid| is_valid_uid(uid)) {
                    return None;
                }
                items.push(uids);
                (rest, value) = (after, false);
                continue;
            }
            '0'..='9' if value => {
                let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
                let mut end = digits(rest);
                if let Some(fraction) = rest[end..].strip_prefix('.') {
                    match digits(fraction) {
                        0 => return None,
                        n => end += 1 + n,
                    }
                }
                (rest, value) = (&rest[end..], false);
                continue;
            }
            _ => return None,
        }
        rest = &rest[1..];
    }
}

fn is_event_program(values: &BTreeMap<&'static str, Stored>) -> bool {
    matches!(values.get("programType"), Some(Stored::Text(Some(t))) if t == "WITHOUT_REGISTRATION")
}

fn sharing_json(s: &dhis_acl::Sharing) -> Value {
    let accesses = |v: &[(String, Option<String>)]| -> Value {
        v.iter()
            .map(|(id, a)| {
                let access = match a {
                    Some(a) => serde_json::json!({"id": id, "access": a}),
                    None => serde_json::json!({"id": id}),
                };
                (id.clone(), access)
            })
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
        match target.optional_column("lastUpdatedBy") {
            Some(column) => self.add(column, user_id, ""),
            None => Ok(()),
        }
    }

    /// What a creation and an update have in common.
    fn payload(
        target: &Target,
        user_id: i64,
        now: i64,
        sharing: &dhis_acl::Sharing,
        payload: &Payload,
        references: &BTreeMap<&'static str, i64>,
    ) -> Result<Self, NotPorted> {
        let mut a = Self::default();
        for f in &target.fields {
            match payload.values.get(f.name) {
                Some(Stored::Row(id)) => a.add(f.column, *id, "")?,
                Some(_) if f.kind == Column::PeriodType => {
                    a.add(f.column, references.get(f.name).copied(), "")?;
                }
                Some(Stored::Double(n)) => a.add(f.column, *n, "")?,
                Some(Stored::Int(n)) => a.add(f.column, *n, "")?,
                Some(Stored::Bool(b)) => a.add(f.column, *b, "")?,
                Some(Stored::Text(s)) if f.kind == Column::Geometry => {
                    a.add(f.column, s.clone(), "::geometry")?;
                }
                Some(Stored::Text(s)) if f.kind == Column::SerializedEnum => {
                    let klass = f.property.klass.as_deref();
                    let bytes = (s.as_deref().zip(klass)).map(|(s, k)| serialized_enum(k, s));
                    a.add(f.column, bytes, "")?;
                }
                Some(params) if f.kind == Column::ReportParams => {
                    for (name, column) in REPORT_PARAMS {
                        let flag = match params {
                            Stored::Json(v) => v[name].as_bool(),
                            _ => None,
                        };
                        a.add(column, flag, "")?;
                    }
                }
                Some(Stored::Text(None)) if f.kind == Column::Expression => {
                    a.add(f.column, None::<i64>, "")?;
                }
                Some(Stored::Text(None)) if f.kind == Column::Bool => {
                    a.add(f.column, None::<bool>, "")?;
                }
                Some(Stored::Text(None)) if f.kind == Column::Int => {
                    a.add(f.column, None::<i32>, "")?
                }
                Some(Stored::Text(text)) if f.kind == Column::JsonText => {
                    a.add(f.column, text.clone(), "::jsonb")?;
                }
                Some(Stored::Text(None))
                    if matches!(
                        f.kind,
                        Column::Style | Column::RenderTypes | Column::Criteria(_)
                    ) =>
                {
                    a.add(f.column, None::<String>, "::jsonb")?;
                }
                Some(Stored::Json(v)) => a.add(f.column, v.to_string(), "::jsonb")?,
                Some(Stored::Text(None)) if f.kind == Column::Date => {
                    a.add(f.column, None::<String>, "::date")?;
                }
                Some(Stored::Date(day)) => a.add(f.column, day.clone(), "::date")?,
                Some(Stored::Text(s)) => a.add(f.column, s.clone(), "")?,
                Some(Stored::Reference(_)) => {
                    a.add(f.column, references.get(f.name).copied(), "")?;
                }
                None => return Err(NotPorted("payload: property")),
            }
        }
        if let Some(Stored::Json(periods)) = payload.values.get(RELATIVE_PERIODS_NAME) {
            a.add("relativeperiods", periods.to_string(), "::jsonb")?;
        }
        a.changed(target, user_id, now)?;
        if let Some(column) = target.optional_column("sharing") {
            a.add(column, sharing_json(sharing).to_string(), "::jsonb")?;
        }
        if let Some(column) = target.optional_column("translations") {
            let translations = Value::from(payload.translations.clone());
            a.add(column, translations.to_string(), "::jsonb")?;
        }
        if let Some(column) = target.optional_column("attributeValues") {
            a.add(
                column,
                attribute_values_json(&payload.attribute_values),
                "::jsonb",
            )?;
        }
        Ok(a)
    }
}

/// What `ObjectOutputStream#writeObject` makes of an enum constant.
fn serialized_enum(klass: &str, constant: &str) -> Vec<u8> {
    let text = |out: &mut Vec<u8>, s: &str| {
        // names of classes and constants: short and ASCII
        out.extend((s.len() as u16).to_be_bytes());
        out.extend(s.as_bytes());
    };
    // magic, version; TC_ENUM, TC_CLASSDESC
    let mut out = vec![0xac, 0xed, 0, 5, 0x7e, 0x72];
    text(&mut out, klass);
    // serialVersionUID, SC_ENUM | SC_SERIALIZABLE, no fields; TC_ENDBLOCKDATA, TC_CLASSDESC
    out.extend([0, 0, 0, 0, 0, 0, 0, 0, 0x12, 0, 0, 0x78, 0x72]);
    text(&mut out, "java.lang.Enum");
    // the same; TC_ENDBLOCKDATA, TC_NULL for the superclass, TC_STRING
    out.extend([0, 0, 0, 0, 0, 0, 0, 0, 0x12, 0, 0, 0x78, 0x70, 0x74]);
    text(&mut out, constant);
    out
}

/// `ExternalMapLayerObjectBundleHook#isValidImage`
fn is_map_layer_image(image: &str) -> bool {
    let data = ["png", "jpg", "jpeg", "webp"].iter().find_map(|kind| {
        (image.strip_prefix("data:image/")?.strip_prefix(kind)?).strip_prefix(";base64,")
    });
    data.is_some_and(|data| {
        let text = data.trim_end_matches('=');
        let base64 = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'/';
        !text.is_empty() && data.len() - text.len() <= 2 && text.bytes().all(base64)
    })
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
        for WriteType {
            singular,
            primitives,
            first_position,
            ..
        } in WRITE_TYPES
        {
            let schema = registered::by_singular(singular).unwrap();
            let target = Target::of(schema).unwrap_or_else(|e| panic!("{singular}: {}", e.0));
            let list = target.collections().any(|c| c.index_column.is_some());
            assert_eq!(list, first_position.is_some(), "{singular}: first position");
            for p in *primitives {
                assert!(target.fields.iter().any(|f| f.name == *p && f.primitive));
            }
            for f in ["uid", "created", "lastUpdated"] {
                assert!(target.column(f).is_ok(), "{singular}: {f}");
            }
        }
    }

    #[test]
    fn elements_of_data_sets() {
        let read = |json: &str| SetElement::read(&RawValue::from_string(json.into()).unwrap());
        let element = read(
            r#"{"dataElement":{"id":"Crp0DEl0000"},"categoryCombo":{"id":"Crp0CCmb001"},
                "dataSet":{"id":"Crp0DSet000"}}"#,
        )
        .unwrap();
        assert_eq!(
            element.audit_data(),
            r#"{"categoryCombo":"Crp0CCmb001","dataElement":"Crp0DEl0000","dataSet":"Crp0DSet000"}"#
        );
        let element = read(r#"{"dataElement":{"id":"Crp0DEl0000"},"categoryCombo":null}"#);
        assert_eq!(
            element.unwrap().audit_data(),
            r#"{"dataElement":"Crp0DEl0000"}"#
        );
        assert!(read(r#"{"categoryCombo":{"id":"Crp0CCmb001"}}"#).is_err());
        assert!(read(r#"{"dataElement":{"id":"Crp0DEl0000"},"sortOrder":1}"#).is_err());
    }

    #[test]
    fn legends() {
        let read = |json: &str| Legend::read(&RawValue::from_string(json.into()).unwrap());
        let l =
            read(r#"{"id":"Crp0Lgnd001","name":"a","startValue":1,"endValue":2.5,"access":{}}"#);
        let l = l.ok().unwrap();
        assert_eq!((l.uid.as_str(), l.start, l.end), ("Crp0Lgnd001", 1.0, 2.5));
        assert!(is_valid_uid(
            &read(r#"{"name":"a","startValue":1,"endValue":2}"#)
                .ok()
                .unwrap()
                .uid
        ));
        for bad in [
            r#"{"startValue":1,"endValue":2}"#,
            r#"{"name":"a","startValue":1}"#,
            r#"{"name":"a","startValue":1,"endValue":null}"#,
            r#"{"name":"a","startValue":-3e9,"endValue":1}"#,
            r#"{"name":"a","startValue":1,"endValue":2,"legendSet":{"id":"Crp0LSet001"}}"#,
            r#"{"name":"a","startValue":1,"endValue":2,"id":"x"}"#,
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn option_combos() {
        let o = |id: i64, name: &str| (id, format!("uid{id}"), name.to_string());
        let (a, b) = (vec![o(1, "a"), o(2, "b")], vec![o(3, "x"), o(4, "y")]);
        let names = |c: &[Vec<CategoryOption>], max| {
            combinations(c, max)
                .map(|v| v.into_iter().map(|(name, _)| name).collect::<Vec<_>>())
                .map_err(|e| e.0)
        };
        let both = [a.clone(), b];
        assert_eq!(names(&both, 4).unwrap(), ["a, x", "a, y", "b, x", "b, y"]);
        assert!(names(&both, 3).is_err());
        assert!(names(&[], 4).unwrap().is_empty());
        assert!(names(&[a.clone(), vec![]], 4).is_err());
        assert!(names(&[a.clone(), a], 9).is_err());
        assert!(names(&[vec![o(1, &"x".repeat(256))]], 9).is_err());
    }

    #[test]
    fn images_of_map_layers() {
        for good in ["data:image/png;base64,aGk=", "data:image/jpeg;base64,A+/="] {
            assert!(is_map_layer_image(good), "{good}");
        }
        for bad in [
            "",
            "x",
            "data:image/gif;base64,aGk=",
            "data:image/png;base64,",
            "data:image/png;base64,a===",
            "data:image/png;base64,a=b",
            "data:image/png;base64,aGk=\n",
        ] {
            assert!(!is_map_layer_image(bad), "{bad}");
        }
    }

    #[test]
    fn absent_numbers() {
        let schema = registered::by_singular("organisationUnitLevel").unwrap();
        let target = Target::of(schema).ok().unwrap();
        let read = |json: &str| members(json.as_bytes()).and_then(|m| payload(&target, &m));
        assert!(read(r#"{"name":"a","level":1}"#).is_ok());
        for bad in [r#"{"name":"a"}"#, r#"{"name":"a","level":null}"#] {
            assert_eq!(read(bad).err().unwrap().0, "payload: invalid value");
        }
    }

    #[test]
    fn versions() {
        assert_eq!(next_version(3, 3), Some(4));
        assert_eq!(next_version(3, 0), Some(3));
        assert_eq!(next_version(3, 9), Some(9));
        assert_eq!(next_version(i32::MAX, i32::MAX), None);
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
                r#"{"name":"a","shortName":"b","user":7}"#,
                "payload: reference",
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
        // for a creation: `Writer::insert` asks
        let named = read(r#"{"name":"a","shortName":"b","user":{"id":"x"}}"#).unwrap();
        assert!(named.names_user);
        assert!(!read(r#"{"name":"a","shortName":"b"}"#).unwrap().names_user);
        for (email, plain) in [
            ("a.b@example.org", true),
            ("a@b.example.com", true),
            ("a@b", false),
            ("a..b@example.org", false),
            (".a@example.org", false),
            ("a@example.nosuch", false),
            ("a@-x.org", false),
        ] {
            assert_eq!(is_plain_email(email), plain, "{email}");
        }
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
    fn member_lists() {
        let set = Target::of(registered::by_singular("dataElementGroupSet").unwrap()).unwrap();
        let read = |members_json: &str| {
            let json =
                format!(r#"{{"name":"a","shortName":"b","dataElementGroups":{members_json}}}"#);
            members(json.as_bytes())
                .and_then(|m| payload(&set, &m))
                .map_err(|e| e.0)
        };
        let p = read(r#"[{"id":"Crp0DEGr002","name":"x"},{"id":"Crp0DEGr001"}]"#).unwrap();
        assert_eq!(p.members, ["Crp0DEGr002", "Crp0DEGr001"]);
        assert_eq!(p.values["dataDimension"], Stored::Bool(true));
        assert_eq!(p.values["compulsory"], Stored::Bool(false));
        for bad in [
            "null",
            "{}",
            "[null]",
            r#"["Crp0DEGr001"]"#,
            r#"[{"code":"x"}]"#,
            r#"[{"id":"x"}]"#,
            r#"[{"id":"Crp0DEGr001"},{"id":"Crp0DEGr001"}]"#,
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }

        let patch = |body: &str| {
            let object =
                members(br#"{"dataElementGroups":[{"id":"Crp0DEGr001"},{"id":"Crp0DEGr002"}]}"#);
            patched(&set, object.unwrap(), body.as_bytes())
                .map(|Members(m)| m[0].1.get().to_string())
                .map_err(|e| e.0)
        };
        assert_eq!(
            patch(r#"[{"op":"remove-by-id","path":"/dataElementGroups","id":"Crp0DEGr001"}]"#),
            Ok(r#"[{"id":"Crp0DEGr002"}]"#.into())
        );
        assert_eq!(
            patch(r#"[{"op":"add","path":"/dataElementGroups/-","value":{"id":"Crp0DEGr003"}}]"#),
            Ok(r#"[{"id":"Crp0DEGr001"},{"id":"Crp0DEGr002"},{"id":"Crp0DEGr003"}]"#.into())
        );
        for bad in [
            r#"[{"op":"replace","path":"/dataElementGroups/-","value":{"id":"Crp0DEGr003"}}]"#,
            r#"[{"op":"add","path":"/dataElementGroups/0","value":{"id":"Crp0DEGr003"}}]"#,
            r#"[{"op":"remove-by-id","path":"/name","id":"Crp0DEGr003"}]"#,
        ] {
            assert!(patch(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn attribute_values_of_a_payload() {
        let read = |values: &str| {
            let raw = RawValue::from_string(values.into()).unwrap();
            attribute_values(&raw).map(|v| attribute_values_json(&v))
        };
        let given = r#"[{"value":"b \"","attribute":{"id":"Crp0Attr002","name":"x"}},
            {"attribute":{"id":"Crp0Attr001"},"value":"7"}]"#;
        let stored = r#"{"Crp0Attr001":{"value":"7"},"Crp0Attr002":{"value":"b \""}}"#;
        assert_eq!(read(given).ok().as_deref(), Some(stored));
        for bad in [
            r#"{}"#,
            r#"[{"attribute":{"id":"Crp0Attr001"}}]"#,
            r#"[{"attribute":{"id":"Crp0Attr001"},"value":""}]"#,
            r#"[{"attribute":{"id":"Crp0Attr001"},"value":7}]"#,
            r#"[{"attribute":{"code":"x"},"value":"7"}]"#,
            r#"[{"attribute":{"id":"Crp0Attr001"},"value":"1"},
                {"attribute":{"id":"Crp0Attr001"},"value":"1"}]"#,
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn collection_items() {
        let uid = |n: u8| format!("Crp0Item00{n}");
        let of = |items: &[u8]| items.iter().map(|n| uid(*n)).collect::<Vec<_>>();
        let merge = |additions: &[u8], deletions: &[u8]| ItemChange::Merge {
            additions: of(additions),
            deletions: of(deletions),
        };
        let stats = |updated, deleted, ignored| ItemStats {
            updated,
            deleted,
            ignored,
        };
        let apply = |c: ItemChange, list| c.apply(of(&[1, 2]), list).ok();
        assert_eq!(
            apply(merge(&[3], &[1]), true),
            Some((of(&[2, 3]), stats(1, 1, 0)))
        );
        assert_eq!(
            apply(merge(&[1], &[3]), true),
            Some((of(&[1, 2]), stats(0, 0, 2)))
        );
        // deleted first, then added at the end
        assert_eq!(
            apply(merge(&[1], &[1]), true),
            Some((of(&[2, 1]), stats(1, 1, 0)))
        );
        assert_eq!(apply(merge(&[3, 4], &[]), true), None);
        assert_eq!(
            apply(merge(&[3, 4], &[]), false),
            Some((of(&[1, 2, 3, 4]), stats(2, 0, 0)))
        );
        let replace = |items: &[u8]| ItemChange::Replace(of(items));
        assert_eq!(
            apply(replace(&[2, 1]), true),
            Some((of(&[1, 2]), stats(0, 0, 0)))
        );
        assert_eq!(
            apply(replace(&[3, 2]), true),
            Some((of(&[2, 3]), stats(1, 1, 0)))
        );

        let body = br#"{"additions":[{"id":"Crp0Item001"}],"deletions":[{"id":"Crp0Item002"}]}"#;
        assert_eq!(merged_items(body).ok(), Some(merge(&[1], &[2])));
        assert_eq!(replaced_items(body).ok(), Some(replace(&[1])));
        assert_eq!(deleted_items(body).ok(), Some(merge(&[], &[1])));
        for bad in [
            r#"{"additions":[],"identifiableObjects":[]}"#,
            r#"{"additions":null}"#,
            r#"{"indicators":[]}"#,
            "[]",
        ] {
            assert!(items(bad.as_bytes()).is_err(), "{bad}");
        }
    }

    #[test]
    fn styles_and_days() {
        let raw = |text: &str| RawValue::from_string(text.into()).unwrap();
        let read = |text: &str| style(&raw(text)).ok().map(|v| v.to_string());
        let both = r##"{"icon":"star","color":"#fff"}"##;
        assert_eq!(
            read(both).as_deref(),
            Some(r##"{"color":"#fff","icon":"star"}"##)
        );
        let one = r#"{"icon":"star","color":null}"#;
        assert_eq!(read(one).as_deref(), Some(r#"{"icon":"star"}"#));
        for bad in [
            "{}",
            r#"{"icon":""}"#,
            r#"{"icon":1}"#,
            r#"{"colour":"x"}"#,
            r#""x""#,
        ] {
            assert_eq!(read(bad), None, "{bad}");
        }
        let read = |text: &str| day(&raw(&format!("\"{text}\""))).ok();
        assert_eq!(read("2020-02-29").as_deref(), Some("2020-02-29"));
        assert_eq!(
            read("2020-02-29T00:00:00.000").as_deref(),
            Some("2020-02-29")
        );
        for bad in [
            "2021-02-29",
            "2020-02-29T10:00:00.000",
            "2020-2-9",
            "2020",
            "",
        ] {
            assert_eq!(read(bad), None, "{bad}");
        }
    }

    #[test]
    fn write_paths() {
        for (path, yes) in [
            ("/api/constants/Crp0Cnst001/sharing", true),
            ("/api/indicatorGroups/Crp0InGr001/indicators", true),
            (
                "/api/indicatorGroups/Crp0InGr001/indicators/Crp0Ind0001",
                true,
            ),
            ("/api/indicatorGroups/Crp0InGr001/gist", false),
            ("/api/indicatorGroups/Crp0InGr001/indicators/gist", false),
            ("/api/indicatorGroups/Crp0InGr001", false),
        ] {
            assert_eq!(is_write_path(path), yes, "{path}");
        }
    }

    #[test]
    fn attribute_value_types() {
        for (value_type, yes, no) in [
            ("TEXT", "a", None),
            ("INTEGER", "-5", Some("05")),
            ("INTEGER", "0", Some("-0")),
            ("INTEGER_POSITIVE", "5", Some("0")),
            ("INTEGER_NEGATIVE", "-5", Some("5")),
            ("INTEGER_ZERO_OR_POSITIVE", "0", Some("+1")),
            ("INTEGER", "2147483647", Some("2147483648")),
            ("BOOLEAN", "false", Some("False")),
            ("TRUE_ONLY", "true", Some("false")),
            ("DATE", "2024-02-29", Some("2023-02-29")),
            ("DATE", "2020-12-31", Some("2020-1-1")),
            ("DATE", "2020-01-01", Some("2020-01-01T00:00:00.000")),
        ] {
            assert!(
                is_valid_attribute_value(value_type, yes),
                "{value_type} {yes}"
            );
            if let Some(no) = no {
                assert!(
                    !is_valid_attribute_value(value_type, no),
                    "{value_type} {no}"
                );
            }
        }
        assert!(!is_valid_attribute_value("GEOJSON", "{}"));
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

    #[test]
    fn access_control_as_java_reads_it() {
        let read = |body: &str| access_control(body.as_bytes());
        assert_eq!(read("{}").unwrap(), AccessControl::default());
        let twice = r#"{"meta": {"allowPublicAccess": true}, "more": 1, "object": {"publicAccess":
            "r-------", "userAccesses": [{"id": "M5zQapPyTZI", "access": "r-------"},
            {"id": "M5zQapPyTZI", "access": "rw------", "name": "x"}],
            "userGroupAccesses": [{"id": "Crp0Grp0001"}]}}"#;
        let read_twice = read(twice).unwrap();
        assert_eq!(read_twice.public.as_deref(), Some("r-------"));
        assert_eq!(
            read_twice.users,
            BTreeMap::from([("M5zQapPyTZI".to_string(), Some("rw------".to_string()))])
        );
        assert_eq!(read_twice.user_groups["Crp0Grp0001"], None);
        for bad in [
            "null",
            r#"{"object": null}"#,
            r#"{"object": {"publicAccess": "xx"}}"#,
            r#"{"object": {"userAccesses": null}}"#,
            r#"{"object": {"userAccesses": [{"access": "rw------"}]}}"#,
            r#"{"object": {"userAccesses": [{"id": "M5zQapPyTZI", "access": ""}]}}"#,
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn flags_of_reports() {
        let raw = |s: &str| RawValue::from_string(s.to_string()).unwrap();
        let periods = raw(r#"{"last3Months": true, "thisYear": true, "lastYear": false}"#);
        assert_eq!(
            relative_periods(&periods).unwrap(),
            serde_json::json!(["THIS_YEAR", "LAST_3_MONTHS"])
        );
        assert!(relative_periods(&raw(r#"{"nosuch": true}"#)).is_err());
        assert!(relative_periods(&raw(r#"{"thisYear": null}"#)).is_err());
        let params = report_params(&raw(r#"{"organisationUnit": true}"#)).unwrap();
        assert_eq!(params["organisationUnit"], true);
        assert_eq!(params["reportingPeriod"], false);
        assert!(report_params(&raw(r#"{"parentOrganisationUnit": true}"#)).is_err());
    }

    #[test]
    fn boundaries_of_the_same_time_are_one() {
        let read = |s: &str| Boundary::read_all(&RawValue::from_string(s.to_string()).unwrap());
        let two = read(
            r#"[{"id": "CrpWrBouZ01", "boundaryTarget": "EVENT_DATE"},
                {"id": "CrpWrBouZ02", "boundaryTarget": "EVENT_DATE", "offsetPeriods": 0},
                {"boundaryTarget": "EVENT_DATE", "offsetPeriods": 1, "offsetPeriodType": "Monthly"}]"#,
        )
        .unwrap();
        assert_eq!(two.len(), 2);
        assert_eq!(two[0].uid, "CrpWrBouZ01");
        assert!(is_valid_uid(&two[1].uid));
        assert!(read(r#"[{"analyticsPeriodBoundaryType": "BEFORE_LUNCH"}]"#).is_err());
        assert!(read(r#"[{"offsetPeriods": "2"}]"#).is_err());
        assert!(read(r#"[{"name": "x"}]"#).is_err());
        assert!(read("null").is_err());
    }

    #[test]
    fn items_of_arithmetic() {
        let count = |s| arithmetic_items(s).map(|items| items.len());
        assert_eq!(count("1"), Some(0));
        assert_eq!(count(" -(1.5 + #{Crp0DEl0000}) / 2\n"), Some(1));
        assert_eq!(count("#{Crp0DEl0000.Crp0COCm001}*#{Crp0DEl0001}"), Some(2));
        for not in [
            "",
            " ",
            "1 +",
            "(1",
            "1)",
            "()",
            "1 2",
            "1.",
            ".5",
            "1e3",
            "#{x}",
            "#{Crp0DEl0000",
            "#{Crp0DEl0000.*}",
            "C{Crp0Const01}",
            "1 > 2",
            "avg(1)",
            "* 2",
            "é",
        ] {
            assert_eq!(count(not), None, "{not}");
        }
    }

    #[test]
    fn expressions_have_defaults() {
        let read = |s: &str| expression(&RawValue::from_string(s.to_string()).unwrap());
        let e = read(r#"{"expression": "1", "displayDescription": "x"}"#).unwrap();
        assert_eq!(
            e,
            serde_json::json!({
                "expression": "1", "description": null, "slidingWindow": false,
                "missingValueStrategy": "SKIP_IF_ALL_VALUES_MISSING", "translations": [],
            })
        );
        assert_eq!(
            read(r#"{"slidingWindow": null}"#).unwrap()["slidingWindow"],
            Value::Null
        );
        assert!(read(r#"{"missingValueStrategy": null}"#).is_err());
        assert!(read(r#"{"missingValueStrategy": "X"}"#).is_err());
        assert!(read(&format!(r#"{{"description": "{}"}}"#, "x".repeat(256))).is_err());
        assert!(read(r#"{"id": 1}"#).is_err());
    }
}
