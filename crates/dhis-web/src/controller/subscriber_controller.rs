//! `AbstractCrudController#subscribe` and `#unsubscribe`, for the types whose objects cannot be
//! subscribed to (`Schema#isSubscribable`): that is all Java says, whether the object exists or
//! not, to every user. The charts, reports and maps that can be are Java's.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Request};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use http::StatusCode;

use super::metadata_controller::json_requested;
use crate::http::fallback;
use crate::http::web_message::WebMessage;
use crate::{AppState, Authenticated};

const TYPES: &[&str] = &[
    "aggregateDataExchanges",
    "analyticsTableHooks",
    "apiToken",
    "apiTokens",
    "attributes",
    "categories",
    "categoryCombos",
    "categoryOptionCombos",
    "categoryOptionGroupSets",
    "categoryOptionGroups",
    "categoryOptions",
    "constants",
    "dashboardItems",
    "dashboards",
    "dataApprovalLevels",
    "dataApprovalWorkflows",
    "dataElementGroupSets",
    "dataElementGroups",
    "dataElements",
    "dataEntryForms",
    "dataSetNotificationTemplates",
    "dataSets",
    "dimensions",
    "documents",
    "eventFilters",
    "eventHooks",
    "expressionDimensionItems",
    "externalMapLayers",
    "identifiableObjects",
    "indicatorGroupSets",
    "indicatorGroups",
    "indicatorTypes",
    "indicators",
    "interpretations",
    "jobConfigurations",
    "legendSets",
    "messageConversations",
    "messages",
    "optionGroupSets",
    "optionGroups",
    "optionSets",
    "options",
    "organisationUnitGroupSets",
    "organisationUnitGroups",
    "organisationUnitLevels",
    "organisationUnits",
    "predictorGroups",
    "predictors",
    "programIndicatorGroups",
    "programIndicators",
    "programNotificationTemplates",
    "programRuleActions",
    "programRuleVariables",
    "programRules",
    "programSections",
    "programStageSections",
    "programStageWorkingLists",
    "programStages",
    "programs",
    "relationshipTypes",
    "reports",
    "routes",
    "sections",
    "sms/inbound",
    "sms/outbound",
    "smsCommands",
    "sqlViews",
    "trackedEntityAttributes",
    "trackedEntityInstanceFilters",
    "trackedEntityTypes",
    "userGroups",
    "userRoles",
    "users",
    "validationNotificationTemplates",
    "validationRuleGroups",
    "validationRules",
];

pub fn routes() -> Router<Arc<AppState>> {
    TYPES.iter().fold(Router::new(), |r, t| {
        r.route(
            &format!("/api/{t}/{{uid}}/subscriber"),
            post(refused).delete(refused),
        )
    })
}

async fn refused(_: Authenticated, Path(uid): Path<String>, req: Request) -> Response {
    if !json_requested(&req) {
        return fallback("content negotiation");
    }
    if !dhis_core_model::uid::is_valid_uid(&uid) {
        return fallback("not an object id");
    }
    let mut message = WebMessage::error(
        StatusCode::CONFLICT,
        "Objects of this class cannot be subscribed to",
    );
    message.error_code = Some("E1004");
    message.into_response()
}
