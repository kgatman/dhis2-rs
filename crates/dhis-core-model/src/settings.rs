//! System and user settings, ported from `org.hisp.dhis.setting.LazySettings` (dhis-api).
//!
//! Definitions (key, typed default, confidential/translatable flags, property names) are
//! generated from the pinned Java build by `tools/gen-settings.sh` into `data/settings.json`.
//! Values are the raw strings stored in the `systemsetting` / `usersetting` tables; typed access
//! follows Java: parse on read, fall back to the default if the raw value does not parse.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use jiff::tz::TimeZone;
use serde::Deserialize;

use crate::java::time::{SYSTEM_TZ, parse_local_date_time};

#[derive(Debug, Clone, Deserialize)]
pub struct SettingDef {
    #[serde(rename = "type")]
    pub ty: String,
    pub default: serde_json::Value,
    #[serde(default, rename = "enumValues")]
    pub enum_values: Vec<String>,
    /// `toString()` of the enum constants.
    #[serde(default, rename = "enumToString")]
    pub enum_to_string: Vec<String>,
    pub confidential: bool,
    pub translatable: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Definitions {
    system: BTreeMap<String, SettingDef>,
    user: BTreeMap<String, SettingDef>,
    key_by_property: BTreeMap<String, String>,
}

static DEFS: LazyLock<Definitions> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../data/settings.json")).expect("generated settings.json")
});

/// Definitions of all system settings with defaults (`SystemSettings.keysWithDefaults()`).
pub fn system_definitions() -> &'static BTreeMap<String, SettingDef> {
    &DEFS.system
}

pub fn user_definitions() -> &'static BTreeMap<String, SettingDef> {
    &DEFS.user
}

/// `LazySettings.isConfidential(key)`: confidential system or user setting (exact key).
pub fn is_confidential(key: &str) -> bool {
    [system_definitions(), user_definitions()]
        .iter()
        .any(|defs| defs.get(key).is_some_and(|d| d.confidential))
}

/// `LazySettings.keyOf(property)`.
pub fn key_of(property: &str) -> Option<&'static str> {
    DEFS.key_by_property.get(property).map(String::as_str)
}

/// A snapshot of stored settings (`SystemSettings.of(map)`).
#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// Only non-empty values are kept, sorted by key (Java uses a sorted array + binary search).
    raw: BTreeMap<String, String>,
}

/// A setting as JSON (`LazySettings#asJson`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingValue {
    Text(String),
    /// A number or a boolean, as it is written.
    Other(String),
}

impl SettingValue {
    pub fn json(&self) -> String {
        match self {
            // org.hisp.dhis.jsontree escapes the line separators too, which Jackson does not
            Self::Text(text) => crate::java::json::string_literal(text)
                .replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029"),
            Self::Other(json) => json.clone(),
        }
    }

    /// `JsonValueUtils#toJavaString`
    pub fn text(self) -> String {
        match self {
            Self::Text(text) | Self::Other(text) => text,
        }
    }
}

impl Settings {
    /// `LazySettings#asJson`, the type given by the default, or else by the value. `None` for a
    /// confidential setting with a value, which is encrypted, and where Java fails.
    pub fn value(&self, defs: &BTreeMap<String, SettingDef>, key: &str) -> Option<SettingValue> {
        use SettingValue::{Other, Text};
        if key.is_empty() || !key.starts_with(|c: char| c.is_ascii()) {
            return None;
        }
        if self.stored(key).is_some_and(|(k, _)| is_confidential(k)) {
            return None;
        }
        let Some(def) = defs.get(key) else {
            return guessed(self.raw(key).unwrap_or_default());
        };
        Some(match &*def.ty {
            "String" => Text(self.as_string(key, def.default.as_str()?)),
            "Boolean" => Other(self.as_bool(key, def.default.as_bool()?).to_string()),
            "Integer" => {
                Other((self.as_int(key, def.default.as_i64()?.try_into().ok()?)).to_string())
            }
            "Double" => {
                let value = match self.raw(key) {
                    None => def.default.as_f64()?,
                    Some(raw) if is_decimal(raw) => raw.parse().ok()?,
                    Some(_) => return None,
                };
                Other(crate::java::json::double_to_string(value))
            }
            "Date" => Text(crate::java::time::format_iso_millis(
                self.as_date(key, def.default.as_i64()?),
            )),
            "Locale" => Text(self.as_locale(key, def.default.as_str()?)),
            "Enum" => {
                let name = self.as_enum(key, def.default.as_str()?, &def.enum_values);
                let position = def.enum_values.iter().position(|v| *v == name)?;
                Text(def.enum_to_string.get(position).cloned().unwrap_or(name))
            }
            _ => return None,
        })
    }

    pub fn of<I, K, V>(rows: I) -> Self
    where
        I: IntoIterator<Item = (K, Option<V>)>,
        K: Into<String>,
        V: Into<String>,
    {
        let raw = rows
            .into_iter()
            .filter_map(|(k, v)| {
                let v: String = v?.into();
                (!v.is_empty()).then(|| (k.into(), v))
            })
            .collect();
        Self { raw }
    }

    /// `LazySettings#indexOf`: exact key, or for names without the `key` prefix the prefixed form
    /// (`analysisDisplayProperty` → `keyAnalysisDisplayProperty`).
    fn raw(&self, key: &str) -> Option<&str> {
        self.stored(key).map(|(_, value)| value)
    }

    /// The stored setting, with its own name.
    fn stored(&self, key: &str) -> Option<(&str, &str)> {
        if let Some((k, v)) = self.raw.get_key_value(key) {
            return Some((k, v));
        }
        if key.starts_with("key") {
            return None;
        }
        let mut chars = key.chars();
        let first = chars.next()?;
        let prefixed = format!("key{}{}", first.to_uppercase(), chars.as_str());
        (self.raw.get_key_value(&prefixed)).map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.raw.keys().map(String::as_str)
    }

    /// `asString(key, default)`.
    pub fn as_string(&self, key: &str, default: &str) -> String {
        self.raw(key).unwrap_or(default).to_string()
    }

    /// `asBoolean(key, default)`: `Boolean.valueOf(raw)`.
    pub fn as_bool(&self, key: &str, default: bool) -> bool {
        self.raw(key)
            .map(|r| r.eq_ignore_ascii_case("true"))
            .unwrap_or(default)
    }

    /// `asInt(key, default)`: `Integer.valueOf(raw)`, default if it does not parse.
    pub fn as_int(&self, key: &str, default: i32) -> i32 {
        self.raw(key)
            .and_then(|r| crate::java::number::integer_value_of(r).ok())
            .unwrap_or(default)
    }

    /// `asDate(key, default)` as epoch millis: digits are epoch millis, anything else
    /// `LocalDateTime.parse` in the server zone; default if unparseable.
    pub fn as_date(&self, key: &str, default_millis: i64) -> i64 {
        self.as_date_in(key, default_millis, &SYSTEM_TZ)
    }

    pub fn as_date_in(&self, key: &str, default_millis: i64, tz: &TimeZone) -> i64 {
        match self.raw(key) {
            None => default_millis,
            Some(r) if r.bytes().all(|b| b.is_ascii_digit()) => r.parse().unwrap_or(default_millis),
            Some(r) => parse_local_date_time(r, tz).unwrap_or(default_millis),
        }
    }

    /// `asEnum(key, default)`: `Enum.valueOf(raw)`, then the upper-cased raw value, else the
    /// default. `values` are the enum constant names.
    pub fn as_enum(&self, key: &str, default: &str, values: &[String]) -> String {
        match self.raw(key) {
            Some(r) if values.iter().any(|v| v == r) => r.to_string(),
            Some(r) if values.iter().any(|v| *v == r.to_uppercase()) => r.to_uppercase(),
            _ => default.to_string(),
        }
    }

    /// `asLocale(key, default)` rendered with `toString()`: `org.hisp.dhis.common.Locale.of(raw)`,
    /// the default if the raw value is not a valid locale.
    pub fn as_locale(&self, key: &str, default: &str) -> String {
        self.raw(key)
            .and_then(|r| crate::locale::Locale::parse(r).ok())
            .map_or_else(|| default.to_string(), |l| l.to_string())
    }

    /// Typed access using the generated default of a system setting.
    pub fn system_string(&self, key: &str) -> String {
        let default = system_definitions()
            .get(key)
            .and_then(|d| d.default.as_str())
            .unwrap_or("");
        self.as_string(key, default)
    }

    pub fn system_bool(&self, key: &str) -> bool {
        let default = system_definitions()
            .get(key)
            .and_then(|d| d.default.as_bool())
            .unwrap_or(false);
        self.as_bool(key, default)
    }

    pub fn system_date(&self, key: &str) -> i64 {
        let default = system_definitions()
            .get(key)
            .and_then(|d| d.default.as_i64())
            .unwrap_or(0);
        self.as_date(key, default)
    }
}

fn is_decimal(raw: &str) -> bool {
    let digits = raw.strip_prefix(['-', '+']).unwrap_or(raw);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
    [whole, fraction]
        .iter()
        .all(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

/// A setting that has no default: what its value looks like.
fn guessed(value: &str) -> Option<SettingValue> {
    use SettingValue::{Other, Text};
    let digits = value.strip_prefix(['-', '+']).unwrap_or(value);
    let all_digits = |d: &str| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit());
    Some(match digits.split_once('.') {
        _ if value == "true" || value == "false" => Other(value.into()),
        None if all_digits(digits) => Other(value.parse::<i64>().ok()?.to_string()),
        Some((whole, fraction))
            if all_digits(fraction)
                && (whole.is_empty() || whole.len() == 1 && all_digits(whole)) =>
        {
            Other(crate::java::json::double_to_string(value.parse().ok()?))
        }
        _ => Text(value.into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_as_json() {
        let s = Settings::of([
            ("keyAnalysisDisplayProperty", Some("shortName")),
            ("keyEmailPassword", Some("encrypted")),
            ("factorDeviation", Some("3")),
            ("a", Some("-07")),
            ("b", Some(".5")),
            ("c", Some("12.5")),
            ("d", Some("99999999999999999999")),
        ]);
        let json = |key| s.value(system_definitions(), key).map(|v| v.json());
        assert_eq!(json("applicationTitle").as_deref(), Some("\"DHIS 2\""));
        assert_eq!(json("keyEmailPort").as_deref(), Some("587"));
        assert_eq!(json("factorDeviation").as_deref(), Some("3.0"));
        assert_eq!(json("a").as_deref(), Some("-7"));
        assert_eq!(json("b").as_deref(), Some("0.5"));
        assert_eq!(json("c").as_deref(), Some("\"12.5\""));
        assert_eq!(json("d"), None);
        assert_eq!(json("nope").as_deref(), Some("\"\""));
        for encrypted in ["keyEmailPassword", "emailPassword"] {
            assert_eq!(json(encrypted), None);
        }
        let lines = SettingValue::Text("a\u{2028}\u{2029}\n".into());
        assert_eq!(lines.json(), r#""a\u2028\u2029\n""#);
        let user = s.value(user_definitions(), "keyAnalysisDisplayProperty");
        assert_eq!(user, Some(SettingValue::Text("shortName".into())));
    }

    #[test]
    fn definitions_are_complete() {
        assert_eq!(system_definitions().len(), 159);
        let title = &system_definitions()["applicationTitle"];
        assert_eq!(title.default, "DHIS 2");
        assert!(title.translatable);
        assert!(system_definitions()["keyEmailPassword"].confidential);
        assert!(is_confidential("keyEmailPassword"));
        assert!(!is_confidential("keyUiLocale"));
        assert_eq!(key_of("uiLocale"), Some("keyUiLocale"));
    }

    #[test]
    fn typed_access_like_java() {
        let tz = TimeZone::get("Africa/Maseru").unwrap();
        let s = Settings::of([
            ("applicationTitle", Some("Test")),
            (
                "keyLastSuccessfulAnalyticsTablesUpdate",
                Some("2026-01-02T03:04:05.006"),
            ),
            ("keyLastMonitoringRun", Some("1700000000000")),
            ("keyVersionEnabled", Some("TRUE")),
            ("keyCacheStrategy", Some("cache_6am_tomorrow")),
            ("keyEmpty", Some("")),
            ("keyBadDate", Some("not a date")),
        ]);
        assert_eq!(s.system_string("applicationTitle"), "Test");
        assert_eq!(s.system_string("keyApplicationFooter"), "");
        assert!(s.system_bool("keyVersionEnabled"));
        assert_eq!(
            crate::java::time::format_iso_millis_in(
                s.as_date_in("keyLastSuccessfulAnalyticsTablesUpdate", 0, &tz),
                &tz
            ),
            "2026-01-02T03:04:05.006"
        );
        assert_eq!(s.as_date("keyLastMonitoringRun", 0), 1_700_000_000_000);
        assert_eq!(s.as_date("keyBadDate", 7), 7);
        // Name without "key" prefix resolves to the prefixed key.
        assert_eq!(s.as_string("versionEnabled", ""), "TRUE");
        let values = vec!["CACHE_6AM_TOMORROW".to_string(), "NO_CACHE".to_string()];
        assert_eq!(
            s.as_enum("keyCacheStrategy", "NO_CACHE", &values),
            "CACHE_6AM_TOMORROW"
        );
        assert_eq!(s.keys().count(), 6, "empty values are dropped");
    }
}
