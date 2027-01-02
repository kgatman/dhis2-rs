//! Which values a value type allows (`ValidationUtils#valueIsValid`), and how Java changes them
//! before it stores them (`DefaultDataEntryService#normalizeValue`).

use dhis_core_model::uid::is_valid_uid;

pub const MAX_LENGTH: usize = 50_000;

/// Java's `String#length`.
pub fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

fn is_integer_type(value_type: &str) -> bool {
    matches!(
        value_type,
        "INTEGER" | "INTEGER_POSITIVE" | "INTEGER_NEGATIVE" | "INTEGER_ZERO_OR_POSITIVE"
    )
}

pub fn normalized(value: &str, value_type: &str) -> String {
    if is_integer_type(value_type) {
        return value.strip_suffix(".0").unwrap_or(value).to_string();
    }
    if matches!(value_type, "BOOLEAN" | "TRUE_ONLY") {
        match &*value.to_ascii_lowercase() {
            "f" | "n" | "0" | "no" | "false" => return "false".into(),
            "t" | "y" | "1" | "yes" | "true" => return "true".into(),
            _ => {}
        }
    }
    value.to_string()
}

/// `-?0|-?[1-9]\d*`, with a fraction if that is allowed.
fn is_number(value: &str, fraction: bool) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (whole, rest) = match value.split_once('.') {
        Some((whole, rest)) => (whole, Some(rest)),
        None => (value, None),
    };
    let whole = whole.strip_prefix('-').unwrap_or(whole);
    digits(whole)
        && (whole == "0" || !whole.starts_with('0'))
        && rest.is_none_or(|rest| fraction && digits(rest))
}

/// Whether Java certainly takes the value. Not so for what other rules decide on (addresses,
/// coordinates, times of a day), and for dates written otherwise than `2024-01-31`.
pub fn is_valid(value: &str, value_type: &str) -> bool {
    if value.chars().all(|c| c <= ' ') {
        return true;
    }
    if length(value) > MAX_LENGTH {
        return false;
    }
    let number = || (is_number(value, true) && value.len() < 250).then(|| value.parse::<f64>());
    let between = |max: f64| matches!(number(), Some(Ok(n)) if (0.0..=max).contains(&n));
    let integer = || {
        (is_number(value, false) && value != "-0")
            .then(|| value.parse::<i32>().ok())
            .flatten()
    };
    match value_type {
        "TEXT" | "LONG_TEXT" | "MULTI_TEXT" | "REFERENCE" | "GEOJSON" => true,
        "LETTER" => value.len() == 1 && value.as_bytes()[0].is_ascii_alphabetic(),
        "NUMBER" => number().is_some(),
        "UNIT_INTERVAL" => between(1.0),
        "PERCENTAGE" => between(100.0),
        "INTEGER" => integer().is_some(),
        "INTEGER_POSITIVE" => integer().is_some_and(|n| n > 0),
        "INTEGER_NEGATIVE" => integer().is_some_and(|n| n < 0),
        "INTEGER_ZERO_OR_POSITIVE" => integer().is_some_and(|n| n >= 0),
        "BOOLEAN" => matches!(value, "true" | "false"),
        "TRUE_ONLY" => value == "true",
        "DATE" | "AGE" => {
            value.len() == 10
                && ("1900".."2100").contains(&value.get(..4).unwrap_or(""))
                && value.parse::<jiff::civil::Date>().is_ok()
        }
        "FILE_RESOURCE" | "IMAGE" | "ORGANISATION_UNIT" => is_valid_uid(value),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values() {
        for (value_type, yes, no) in [
            (
                "NUMBER",
                &["0", "-0", "1.50", "-12.0", " "][..],
                &["01", "1.", ".5", "1e3", "+1", "1,5", "x"][..],
            ),
            (
                "INTEGER",
                &["0", "-7", "2147483647"],
                &["-0", "1.5", "2147483648", "07"],
            ),
            ("INTEGER_POSITIVE", &["1"], &["0", "-1"]),
            ("INTEGER_NEGATIVE", &["-1"], &["0", "1"]),
            ("INTEGER_ZERO_OR_POSITIVE", &["0", "1"], &["-1"]),
            ("UNIT_INTERVAL", &["0", "0.5", "1"], &["1.1", "-0.1"]),
            ("PERCENTAGE", &["100"], &["100.1"]),
            ("BOOLEAN", &["true", "false"], &["yes", "2"]),
            ("TRUE_ONLY", &["true"], &["false"]),
            ("DATE", &["2024-02-29"], &["2024-02-30", "20240229"]),
            ("LETTER", &["a"], &["ab", "1"]),
            ("FILE_RESOURCE", &["Crp0DEl0000"], &["x"]),
            ("EMAIL", &[], &["a@b.org"]),
        ] {
            for v in yes {
                assert!(is_valid(v, value_type), "{value_type} {v}");
            }
            for v in no {
                assert!(!is_valid(v, value_type), "{value_type} {v}");
            }
        }
    }

    #[test]
    fn as_stored() {
        assert_eq!(normalized("5.0", "INTEGER"), "5");
        assert_eq!(normalized("5.0", "NUMBER"), "5.0");
        assert_eq!(normalized("Yes", "BOOLEAN"), "true");
        assert_eq!(normalized("0", "TRUE_ONLY"), "false");
        assert_eq!(normalized("nope", "BOOLEAN"), "nope");
        assert_eq!(normalized("1", "TEXT"), "1");
    }
}
