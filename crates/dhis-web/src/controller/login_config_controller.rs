//! Ported from `org.hisp.dhis.webapi.controller.security.LoginConfigController`:
//! `GET /api/loginConfig`, what the login page shows.
//!
//! The path is outside Java's security filter chain (`web.ignoring()`): nobody has to be logged
//! in, credentials are not looked at, and the security headers are missing. That holds for the
//! exact path alone, see [`is_public`].
//!
//! Java's: a site key for reCAPTCHA of one's own, which is encrypted. The version and the login
//! providers, which Java reads from its build and from `dhis.conf` when it starts, are those of its
//! own answer, asked for once.
//!
//! Measured against Java at the pinned ref (ci/e2e/compare-settings.py).

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::response::Response;
use axum::routing::get;
use dhis_core_model::java::json;
use dhis_core_model::locale::Locale;
use dhis_core_model::settings::{Settings, key_of, system_definitions};
use http::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::me_controller::json_only;
use super::metadata_object::NotPorted;
use super::settings_controller::{in_locale, system_settings, translations};
use crate::AppState;
use crate::http::{fallback, json_response};
use crate::params::Params;

const PATH: &str = "/api/loginConfig";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route(PATH, get(get_config))
}

/// Whether Java answers this path without looking at who asks. With an extension or a slash at the
/// end it wants a login.
pub fn is_public(normalized_path: &str, original_path: &str) -> bool {
    normalized_path == PATH && original_path.ends_with("/loginConfig")
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LoginConfigResponse {
    api_version: String,
    application_title: String,
    application_description: String,
    application_notification: String,
    application_left_side_footer: String,
    application_right_side_footer: String,
    country_flag: String,
    ui_locale: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    login_page_logo: Option<&'static str>,
    login_popup: String,
    login_page_layout: String,
    login_page_template: String,
    recaptcha_site: String,
    min_password_length: String,
    max_password_length: String,
    email_configured: bool,
    self_registration_enabled: bool,
    self_registration_no_recaptcha: bool,
    allow_account_recovery: bool,
    use_custom_logo_front: bool,
    oidc_providers: Box<RawValue>,
}

async fn get_config(State(state): State<Arc<AppState>>, params: Params, req: Request) -> Response {
    if !json_only(&req) {
        return fallback("content negotiation");
    }
    drop(req);
    match config(&state, &params).await {
        Ok(config) => json_response(json::to_string(&config)),
        Err(NotPorted(reason)) => fallback(reason),
    }
}

async fn config(state: &AppState, params: &Params) -> Result<LoginConfigResponse, NotPorted> {
    let OfJava {
        api_version,
        oidc_providers,
    } = of_java(state).await?;
    let settings = system_settings(state).await?;
    let translations = translations(state).await?;
    let locale = match params.all("locale").join(",") {
        none if none.is_empty() => "en".to_string(),
        locale => locale,
    };
    let text = |key: &str| {
        Ok(match in_locale(&translations, key, &locale)? {
            Some(translation) => translation,
            None => settings.as_string(key, ""),
        })
    };
    let pool = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let registration: Vec<bool> = sqlx::query_scalar(
        "select selfregistrationrole is not null and selfregistrationorgunit is not null \
         from configuration limit 2",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| {
        tracing::error!("reading the configuration: {e}");
        NotPorted("database error")
    })?;
    let self_registration_enabled = match registration[..] {
        [] => false,
        [enabled] => enabled,
        _ => return Err(NotPorted("several configurations")),
    };
    let ui_locale = Locale::parse(&written(&settings, "uiLocale")?)
        .map_err(|_| NotPorted("locale of the system"))?;
    let use_custom_logo_front = flag(&settings, "useCustomLogoFront")?;
    Ok(LoginConfigResponse {
        api_version,
        application_title: text("applicationTitle")?,
        application_description: text("keyApplicationIntro")?,
        application_notification: text("keyApplicationNotification")?,
        application_left_side_footer: text("keyApplicationFooter")?,
        application_right_side_footer: text("keyApplicationRightFooter")?,
        country_flag: written(&settings, "flag")?,
        ui_locale: ui_locale.language,
        login_page_logo: use_custom_logo_front.then_some("/api/staticContent/logo_front.png"),
        login_popup: text("loginPopup")?,
        login_page_layout: written(&settings, "loginPageLayout")?,
        login_page_template: written(&settings, "loginPageTemplate")?,
        recaptcha_site: written(&settings, "recaptchaSite")?,
        min_password_length: written(&settings, "minPasswordLength")?,
        max_password_length: written(&settings, "maxPasswordLength")?,
        email_configured: ["emailHostName", "emailUsername"]
            .into_iter()
            .map(|property| written(&settings, property))
            .collect::<Result<Vec<_>, _>>()?
            .iter()
            .all(|value| !value.trim().is_empty()),
        self_registration_enabled,
        self_registration_no_recaptcha: flag(&settings, "selfRegistrationNoRecaptcha")?,
        allow_account_recovery: flag(&settings, "accountRecoveryEnabled")?,
        use_custom_logo_front,
        oidc_providers,
    })
}

/// The system setting of a property of `SystemSettings`.
fn written(settings: &Settings, property: &str) -> Result<String, NotPorted> {
    let key = key_of(property).ok_or(NotPorted("unknown setting"))?;
    settings
        .value(system_definitions(), key)
        .map(|value| value.text())
        .ok_or(NotPorted("setting value"))
}

fn flag(settings: &Settings, property: &str) -> Result<bool, NotPorted> {
    Ok(written(settings, property)? == "true")
}

/// What Java knows since it has started, and tells here without a login.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfJava {
    api_version: String,
    /// As Java has written them.
    oidc_providers: Box<RawValue>,
}

async fn of_java(state: &AppState) -> Result<OfJava, NotPorted> {
    (state.system_info.login_config)
        .get_or_try_init(|| async {
            let java = state.java.as_ref().ok_or(())?;
            java.fetch_json(PATH, &HeaderMap::new()).await.ok_or(())
        })
        .await
        .cloned()
        .map_err(|()| NotPorted("version unavailable"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_without_extension_or_slash() {
        assert!(is_public(PATH, "/api/loginConfig"));
        assert!(is_public(PATH, "/api/42/loginConfig"));
        assert!(!is_public(PATH, "/api/loginConfig.json"));
        assert!(!is_public(PATH, "/api/loginConfig/"));
        assert!(!is_public("/api/me", "/api/me"));
    }

    /// The members of a provider stay in the order of Java.
    #[test]
    fn json_keeps_its_order() {
        let text = r#"[{"id":"x","icon":null,"a":1}]"#;
        let answer = format!(r#"{{"apiVersion":"2.44","oidcProviders":{text},"uiLocale":"en"}}"#);
        let of_java: OfJava = serde_json::from_slice(answer.as_bytes()).unwrap();
        assert_eq!(json::to_string(&of_java.oidc_providers), text);
    }

    #[test]
    fn properties_have_settings() {
        for property in [
            "uiLocale",
            "flag",
            "useCustomLogoFront",
            "loginPageLayout",
            "loginPageTemplate",
            "recaptchaSite",
            "minPasswordLength",
            "maxPasswordLength",
            "emailHostName",
            "emailUsername",
            "selfRegistrationNoRecaptcha",
            "accountRecoveryEnabled",
        ] {
            assert!(
                written(&Settings::default(), property).is_ok(),
                "{property}"
            );
        }
    }
}
