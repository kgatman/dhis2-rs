//! Fixed periods of the ISO calendar (`Period`, `I18nFormat#formatPeriod`).

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeriodType {
    Monthly,
    Quarterly,
    SixMonthly,
    Yearly,
}

impl PeriodType {
    /// The column of the analytics tables.
    pub fn column(self) -> &'static str {
        match self {
            Self::Monthly => "monthly",
            Self::Quarterly => "quarterly",
            Self::SixMonthly => "sixmonthly",
            Self::Yearly => "yearly",
        }
    }

    /// `PeriodType#getFrequencyOrder`
    pub fn days(self) -> i32 {
        match self {
            Self::Monthly => 30,
            Self::Quarterly => 91,
            Self::SixMonthly => 182,
            Self::Yearly => 365,
        }
    }
}

/// `getFrequencyOrder` of any stored period type that is not as long as a quarter.
pub fn short_type_days(name: &str) -> Option<i32> {
    match name {
        "Daily" => Some(1),
        "BiWeekly" => Some(14),
        "Monthly" => Some(30),
        weekly if weekly.starts_with("Weekly") => Some(7),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Period {
    pub iso: String,
    pub kind: PeriodType,
    pub year: i32,
    /// From 0.
    first_month: usize,
}

impl Period {
    /// A month, a quarter, a half-year or a year; `None` for any other period.
    pub fn parse(iso: &str) -> Option<Self> {
        if !iso.is_ascii() || iso.len() < 4 {
            return None;
        }
        let (year, rest) = iso.split_at(4);
        // with a sign it would parse, too
        if !year.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let year: i32 = year.parse().ok().filter(|y| (1900..2200).contains(y))?;
        let (kind, first_month) = match rest.as_bytes() {
            [] => (PeriodType::Yearly, 0),
            [b'Q', q @ b'1'..=b'4'] => (PeriodType::Quarterly, usize::from(q - b'1') * 3),
            [b'S', s @ b'1'..=b'2'] => (PeriodType::SixMonthly, usize::from(s - b'1') * 6),
            [b'0'..=b'9', b'0'..=b'9'] => {
                let month: usize = rest.parse().ok()?;
                if !(1..=12).contains(&month) {
                    return None;
                }
                (PeriodType::Monthly, month - 1)
            }
            _ => return None,
        };
        Some(Self {
            iso: iso.to_string(),
            kind,
            year,
            first_month,
        })
    }

    /// The name in English.
    pub fn name(&self) -> String {
        let first = MONTHS[self.first_month];
        match self.kind {
            PeriodType::Monthly => format!("{first} {}", self.year),
            PeriodType::Quarterly => {
                format!("{first} - {} {}", MONTHS[self.first_month + 2], self.year)
            }
            PeriodType::SixMonthly => {
                format!("{first} - {} {}", MONTHS[self.first_month + 5], self.year)
            }
            PeriodType::Yearly => self.year.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let name = |iso| Period::parse(iso).unwrap().name();
        assert_eq!(name("202501"), "January 2025");
        assert_eq!(name("2025Q4"), "October - December 2025");
        assert_eq!(name("2025S2"), "July - December 2025");
        assert_eq!(name("2025"), "2025");
    }

    #[test]
    fn other_periods() {
        for iso in [
            "",
            "202",
            "202513",
            "202500",
            "2025Q5",
            "2025Q0",
            "2025W1",
            "2025April",
            "20250101",
            "+025",
            "LAST_12_MONTHS",
            "2025S3",
            "2025+1",
            "é2025",
        ] {
            assert_eq!(Period::parse(iso), None, "{iso}");
        }
    }
}
