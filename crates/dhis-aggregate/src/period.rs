//! Fixed periods of the ISO calendar with their dates (`Period#of`, `DateUnitPeriodTypeParser`).
//!
//! Of 23 types these four are missing: two weeks, and those that begin in November, which Java
//! names after another year than the one they begin in.

use jiff::civil::{Date, Weekday};
use jiff::{Span, ToSpan};

/// How long the periods of a type are, and when they begin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Length {
    Day,
    /// From this day on.
    Week(Weekday),
    /// So many months, the first of them in this month.
    Months(i32, i32),
}

/// `PeriodTypeEnum#getName`, and what its periods have after the year.
#[derive(Debug, PartialEq, Eq)]
pub struct PeriodType {
    pub name: &'static str,
    infix: &'static str,
    length: Length,
}

const fn of(name: &'static str, infix: &'static str, length: Length) -> PeriodType {
    PeriodType {
        name,
        infix,
        length,
    }
}

static TYPES: [PeriodType; 19] = [
    of("Daily", "", Length::Day),
    of("Weekly", "W", Length::Week(Weekday::Monday)),
    of("WeeklyWednesday", "WedW", Length::Week(Weekday::Wednesday)),
    of("WeeklyThursday", "ThuW", Length::Week(Weekday::Thursday)),
    of("WeeklyFriday", "FriW", Length::Week(Weekday::Friday)),
    of("WeeklySaturday", "SatW", Length::Week(Weekday::Saturday)),
    of("WeeklySunday", "SunW", Length::Week(Weekday::Sunday)),
    of("Monthly", "", Length::Months(1, 1)),
    of("BiMonthly", "B", Length::Months(2, 1)),
    of("Quarterly", "Q", Length::Months(3, 1)),
    of("SixMonthly", "S", Length::Months(6, 1)),
    of("SixMonthlyApril", "AprilS", Length::Months(6, 4)),
    of("Yearly", "", Length::Months(12, 1)),
    of("FinancialFeb", "Feb", Length::Months(12, 2)),
    of("FinancialApril", "April", Length::Months(12, 4)),
    of("FinancialJuly", "July", Length::Months(12, 7)),
    of("FinancialAug", "Aug", Length::Months(12, 8)),
    of("FinancialSep", "Sep", Length::Months(12, 9)),
    of("FinancialOct", "Oct", Length::Months(12, 10)),
];

fn named(name: &str) -> &'static PeriodType {
    (TYPES.iter().find(|t| t.name == name)).expect("one of the types above")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Period {
    pub kind: &'static PeriodType,
    /// As Java stores it, however it was written.
    pub iso: String,
    pub start: Date,
    /// The last day.
    pub end: Date,
}

/// The first day of the week with January 4.
fn first_week(year: i16, from: Weekday) -> Option<Date> {
    let fourth = Date::new(year, 1, 4).ok()?;
    let days = fourth.weekday().since(from);
    fourth.checked_sub(i32::from(days).days()).ok()
}

fn number(digits: &str) -> Option<i32> {
    let all = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    all.then(|| digits.parse().ok())?
}

impl Period {
    /// `None` for what is no period, and for those of the missing types.
    pub fn parse(text: &str) -> Option<Self> {
        if !text.is_ascii() || text.len() < 4 {
            return None;
        }
        let (year, rest) = text.split_at(4);
        let year = i16::try_from(number(year)?).ok()?;
        if !(1000..9000).contains(&year) {
            return None;
        }
        let day = |month: &str, day: &str| {
            let (month, day) = (number(month)?, number(day)?);
            let date = Date::new(year, month.try_into().ok()?, day.try_into().ok()?).ok()?;
            Self::new(named("Daily"), date)
        };
        let part = |name: &str, part: i32| {
            let kind = named(name);
            let Length::Months(months, first) = kind.length else {
                return None;
            };
            (1..=12 / months).contains(&part).then_some(())?;
            let start = Date::new(year, i8::try_from(first).ok()?, 1).ok()?;
            Self::new(
                kind,
                start.checked_add(((part - 1) * months).months()).ok()?,
            )
        };
        match rest.as_bytes() {
            [] => return part("Yearly", 1),
            [b'0'..=b'9', b'0'..=b'9'] => return part("Monthly", number(rest)?),
            [b'-', _, _] => return part("Monthly", number(&rest[1..])?),
            [b'0'..=b'9', b'0'..=b'9', b'B'] => return part("BiMonthly", number(&rest[..2])?),
            [_, _, _, _] if number(rest).is_some() => return day(&rest[..2], &rest[2..]),
            [b'-', _, _, b'-', _, _] => return day(&rest[1..3], &rest[4..]),
            _ => {}
        }
        let digits = rest.bytes().rev().take_while(u8::is_ascii_digit).count();
        let (infix, digits) = rest.split_at(rest.len() - digits);
        let kind = TYPES.iter().find(|t| t.infix == infix && t.infix != "B")?;
        match kind.length {
            Length::Week(from) => {
                let week = number(digits).filter(|_| digits.len() <= 2)?;
                let first = first_week(year, from)?;
                let start = first.checked_add((week - 1).weeks()).ok()?;
                (week >= 1 && start < first_week(year + 1, from)?).then_some(())?;
                Self::new(kind, start)
            }
            Length::Months(12, _) => part(kind.name, 1).filter(|_| digits.is_empty()),
            Length::Months(..) => part(kind.name, number(digits)?).filter(|_| digits.len() == 1),
            Length::Day => None,
        }
    }

    /// The period that begins on this day.
    fn new(kind: &'static PeriodType, start: Date) -> Option<Self> {
        let after: Span = match kind.length {
            Length::Day => 1.day(),
            Length::Week(_) => 1.week(),
            Length::Months(months, _) => months.months(),
        };
        let end = start.checked_add(after).ok()?.yesterday().ok()?;
        let (year, infix) = (start.year(), kind.infix);
        let iso = match kind.length {
            Length::Day => format!("{year}{:02}{:02}", start.month(), start.day()),
            Length::Week(from) => {
                // the week belongs to the year of its fourth day
                let year = start.checked_add(3.days()).ok()?.year();
                let days = start.since(first_week(year, from)?).ok()?.get_days();
                format!("{year}{infix}{}", days / 7 + 1)
            }
            Length::Months(12, _) => format!("{year}{infix}"),
            Length::Months(months, first) => {
                let part = (i32::from(start.month()) - first) / months + 1;
                match infix {
                    "" => format!("{year}{part:02}"),
                    "B" => format!("{year}{part:02}B"),
                    _ => format!("{year}{infix}{part}"),
                }
            }
        };
        Some(Self {
            kind,
            iso,
            start,
            end,
        })
    }

    /// `PeriodType#createPeriod(Date)`: the one with this day.
    fn with(kind: &'static PeriodType, day: Date) -> Option<Self> {
        let start = match kind.length {
            Length::Day => day,
            Length::Week(from) => {
                let days = day.weekday().since(from);
                day.checked_sub(i32::from(days).days()).ok()?
            }
            Length::Months(months, first) => {
                let month = i32::from(day.year()) * 12 + i32::from(day.month()) - first;
                let month = month.div_euclid(months) * months + first - 1;
                let year = i16::try_from(month.div_euclid(12)).ok()?;
                Date::new(year, i8::try_from(month.rem_euclid(12) + 1).ok()?, 1).ok()?
            }
        };
        Self::new(kind, start)
    }
}

impl PeriodType {
    /// The end of `getFuturePeriod`: with no open periods, that of the one before the current.
    pub fn end_of_open_periods(&'static self, today: Date, open: i32) -> Option<Date> {
        let mut period = Period::with(self, today)?;
        if open < 0 {
            return None;
        }
        if open == 0 {
            return period.start.yesterday().ok();
        }
        for _ in 1..open {
            period = Period::with(self, period.end.tomorrow().ok()?)?;
        }
        Some(period.end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> Option<(&'static str, String, String)> {
        let p = Period::parse(text)?;
        Some((p.kind.name, p.iso, format!("{}/{}", p.start, p.end)))
    }

    #[test]
    fn periods() {
        for (text, kind, iso, dates) in [
            ("2024", "Yearly", "2024", "2024-01-01/2024-12-31"),
            ("202402", "Monthly", "202402", "2024-02-01/2024-02-29"),
            ("2024-02", "Monthly", "202402", "2024-02-01/2024-02-29"),
            ("20240229", "Daily", "20240229", "2024-02-29/2024-02-29"),
            ("2024-02-29", "Daily", "20240229", "2024-02-29/2024-02-29"),
            ("202406B", "BiMonthly", "202406B", "2024-11-01/2024-12-31"),
            ("2024Q3", "Quarterly", "2024Q3", "2024-07-01/2024-09-30"),
            ("2024S2", "SixMonthly", "2024S2", "2024-07-01/2024-12-31"),
            (
                "2024AprilS2",
                "SixMonthlyApril",
                "2024AprilS2",
                "2024-10-01/2025-03-31",
            ),
            (
                "2024April",
                "FinancialApril",
                "2024April",
                "2024-04-01/2025-03-31",
            ),
            (
                "2024Feb",
                "FinancialFeb",
                "2024Feb",
                "2024-02-01/2025-01-31",
            ),
            ("2024W1", "Weekly", "2024W1", "2024-01-01/2024-01-07"),
            ("2024W01", "Weekly", "2024W1", "2024-01-01/2024-01-07"),
            ("2020W53", "Weekly", "2020W53", "2020-12-28/2021-01-03"),
            (
                "2024WedW1",
                "WeeklyWednesday",
                "2024WedW1",
                "2024-01-03/2024-01-09",
            ),
            (
                "2024SunW1",
                "WeeklySunday",
                "2024SunW1",
                "2023-12-31/2024-01-06",
            ),
        ] {
            assert_eq!(parsed(text), Some((kind, iso.into(), dates.into())));
        }
        for none in [
            "",
            "202",
            "202413",
            "202400",
            "20240230",
            "2024Q5",
            "2024Q",
            "2024Q01",
            "2024S3",
            "2024W0",
            "2024W53",
            "2024W",
            "2024W001",
            "202407B",
            "2024B",
            "202B",
            "2024Nov",
            "2024NovQ1",
            "2024NovS1",
            "2024BiW1",
            "2024April1",
            "2024-1",
            "2024-",
            "2024x",
            "LAST_MONTH",
            "+024",
            "é024",
        ] {
            assert_eq!(parsed(none), None, "{none}");
        }
    }

    #[test]
    fn open_periods() {
        let end = |name, today: &str, open| {
            let end = named(name).end_of_open_periods(today.parse().unwrap(), open);
            end.map(|e| e.to_string())
        };
        assert_eq!(
            end("Monthly", "2027-01-02", 0).as_deref(),
            Some("2026-12-31")
        );
        assert_eq!(
            end("Monthly", "2027-01-31", 1).as_deref(),
            Some("2027-01-31")
        );
        assert_eq!(
            end("Monthly", "2027-01-31", 2).as_deref(),
            Some("2027-02-28")
        );
        assert_eq!(
            end("FinancialApril", "2027-01-31", 1).as_deref(),
            Some("2027-03-31")
        );
        assert_eq!(
            end("SixMonthlyApril", "2027-01-31", 0).as_deref(),
            Some("2026-09-30")
        );
        assert_eq!(
            end("WeeklySunday", "2027-01-02", 1).as_deref(),
            Some("2027-01-02")
        );
        assert_eq!(end("Daily", "2027-01-02", 3).as_deref(), Some("2027-01-04"));
        assert_eq!(end("Yearly", "2027-01-02", -1), None);
    }
}
