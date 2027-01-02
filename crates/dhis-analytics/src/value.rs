//! Values as analytics responses show them.

use dhis_core_model::java::json::double_to_string;

/// `MathUtils#getRounded`: two decimals, half up, of the number as it is written.
fn rounded(value: f64) -> f64 {
    let written = format!("{}", value.abs());
    let Some((whole, decimals)) = written.split_once('.').filter(|(_, d)| d.len() > 2) else {
        return value;
    };
    // at most 17 digits before this, as there are decimals
    let Ok(mut hundredths) = format!("{whole}{}", &decimals[..2]).parse::<u128>() else {
        return value;
    };
    if decimals.as_bytes()[2] >= b'5' {
        hundredths += 1;
    }
    let rounded: f64 = format!("{}.{:02}", hundredths / 100, hundredths % 100)
        .parse()
        .unwrap_or(value.abs());
    rounded.copysign(value)
}

/// `AnalyticsUtils#getRoundedValueObject`, written by `JacksonRowDataSerializer`.
pub fn rounded_text(value: f64) -> String {
    let rounded = rounded(value);
    if (rounded * 10.0) % 10.0 == 0.0 {
        return (rounded as i64).to_string();
    }
    // OutputFormatter#formatDouble
    if rounded >= 10_000_000.0 {
        let plain = format!("{rounded}");
        return match plain.contains('.') {
            true => plain,
            false => plain + ".0",
        };
    }
    double_to_string(rounded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_of_values() {
        for (value, text) in [
            (44.25, "44.25"),
            (34.125, "34.13"),
            (-34.125, "-34.13"),
            (1.005, "1.01"),
            (0.1 + 0.2, "0.3"),
            (0.994_999, "0.99"),
            (0.995, "1"),
            (-0.001, "0"),
            (12.0, "12"),
            (12.5, "12.5"),
            (12_345_678.9, "12345678.9"),
            (-12_345_678.9, "-1.23456789E7"),
            (1e15, "1000000000000000"),
            (1e22, "10000000000000000000000.0"),
            (0.0, "0"),
        ] {
            assert_eq!(rounded_text(value), text, "{value}");
        }
    }
}
