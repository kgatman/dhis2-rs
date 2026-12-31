//! `InMemoryQueryEngine`: the filters `DefaultQueryPlanner` does not run in the database.
//!
//! Java loads every object the database part returns and tests it with `Operator#test`. Here the
//! compared values are selected instead (one JSON array per filter path) and tested with the
//! same rules, which differ from SQL's: a null fails `eq` but passes `!eq` and `!in`, strings
//! compare by UTF-16 code unit, `%` and `_` are plain characters.

use std::cmp::Ordering;
use std::sync::LazyLock;

use dhis_core_model::jsonb;
use dhis_core_model::locale::Locale;
use regex::Regex;
use serde_json::Value;

use super::{Arg, Like, Op};

/// How the values of a filter path are selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeafKind {
    Text,
    /// A `java.sql.Timestamp`, selected as `yyyy-MM-ddTHH:mm:ss.SSS`.
    Date,
    /// The size of a collection.
    Size,
    Bool,
    /// A referenced object: only whether it is there.
    Object,
    /// `getTranslation(key, base)`: `{"t": translations, "b": base}`.
    Translated(&'static str),
}

/// One in-memory filter; `column` is its path's position in [`MemoryPlan::columns`].
#[derive(Debug, Clone, PartialEq)]
pub enum Test {
    Leaf {
        column: usize,
        kind: LeafKind,
        op: Op,
        args: Vec<Arg>,
    },
    /// `identifiable` and `query`: any of several properties.
    Any(Vec<Test>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct MemoryPlan {
    /// SQL expressions giving, as JSON text, the array of values a path reaches from a row.
    pub columns: Vec<String>,
    pub tests: Vec<Test>,
    pub any: bool,
}

/// A value reached by a filter path, as the operators see it.
#[derive(Debug, Clone, PartialEq)]
enum Val {
    Null,
    Str(String),
    Date(String),
    Size(i64),
    Bool(bool),
    Object,
}

impl MemoryPlan {
    /// Whether a row passes; `None` when a stored value is not reproduced.
    pub fn matches(&self, row: &[Option<String>], locale: &Locale) -> Option<bool> {
        let columns: Vec<Vec<Value>> = row
            .iter()
            .map(|c| serde_json::from_str(c.as_deref()?).ok())
            .collect::<Option<_>>()?;
        for t in &self.tests {
            if t.matches(&columns, locale)? == self.any {
                return Some(self.any);
            }
        }
        Some(!self.any)
    }
}

impl Test {
    fn matches(&self, columns: &[Vec<Value>], locale: &Locale) -> Option<bool> {
        match self {
            Test::Any(tests) => {
                for t in tests {
                    if t.matches(columns, locale)? {
                        return Some(true);
                    }
                }
                Some(false)
            }
            Test::Leaf {
                column,
                kind,
                op,
                args,
            } => {
                for v in columns.get(*column)? {
                    if test(*op, args, &value(*kind, v, locale)?) {
                        return Some(true);
                    }
                }
                Some(false)
            }
        }
    }
}

fn value(kind: LeafKind, v: &Value, locale: &Locale) -> Option<Val> {
    if v.is_null() {
        return Some(Val::Null);
    }
    Some(match kind {
        LeafKind::Text => Val::Str(v.as_str()?.to_string()),
        LeafKind::Date => Val::Date(v.as_str()?.to_string()),
        LeafKind::Size => Val::Size(v.as_i64()?),
        LeafKind::Bool => Val::Bool(v.as_bool()?),
        LeafKind::Object => Val::Object,
        LeafKind::Translated(key) => {
            let part = |k: &str| v.get(k).and_then(Value::as_str);
            match jsonb::translate(part("t"), locale, key, part("b"))? {
                Some(s) => Val::Str(s),
                None => Val::Null,
            }
        }
    })
}

/// `String#compareTo`.
fn compare(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `Operator#test`.
fn test(op: Op, args: &[Arg], v: &Val) -> bool {
    let equal = |a: &Arg| match (v, a) {
        (Val::Str(s), Arg::Text(a)) => s == a,
        (Val::Size(n), Arg::Int(a)) => *n == i64::from(*a),
        (Val::Bool(b), Arg::Bool(a)) => b == a,
        // Timestamp#equals(Date) is false for any java.util.Date
        _ => false,
    };
    let ordered = |accept: fn(Ordering) -> bool, or_equal: bool| {
        let o = match (v, args.first()) {
            (Val::Str(s), Some(Arg::Text(a))) => compare(s, a),
            (Val::Size(n), Some(Arg::Int(a))) => n.cmp(&i64::from(*a)),
            (Val::Date(d), Some(Arg::Date(a))) => {
                // `after`/`before`; the `equals` part is false (see above)
                return accept(d.as_str().cmp(a.as_str()));
            }
            _ => return false,
        };
        accept(o) || (or_equal && o.is_eq())
    };
    match op {
        Op::Eq => args.first().is_some_and(equal),
        Op::Ne => !args.first().is_some_and(equal),
        Op::Gt => ordered(Ordering::is_gt, false),
        Op::Ge => ordered(Ordering::is_gt, true),
        Op::Lt => ordered(Ordering::is_lt, false),
        Op::Le => ordered(Ordering::is_lt, true),
        Op::Like {
            case_sensitive,
            mode,
            not,
        } => {
            let (Val::Str(s), Some(Arg::Text(a))) = (v, args.first()) else {
                // also for the negated forms
                return false;
            };
            let (s, a) = if case_sensitive {
                (s.clone(), a.clone())
            } else {
                (s.to_lowercase(), a.to_lowercase())
            };
            let hit = match mode {
                Like::Exact => s == a,
                Like::Start => s.starts_with(&a),
                Like::End => s.ends_with(&a),
                Like::Anywhere => s.contains(&a),
            };
            hit != not
        }
        Op::Token { not } => {
            let hit = match (v, args.first()) {
                (Val::Str(s), Some(Arg::Text(a))) => {
                    let have = tokens(&s.to_lowercase());
                    tokens(&a.to_lowercase())
                        .iter()
                        .all(|t| have.iter().any(|h| h.starts_with(t.as_str())))
                }
                _ => false,
            };
            hit != not
        }
        Op::In => args.iter().any(equal),
        Op::NotIn => !args.iter().any(equal),
        Op::Null => *v == Val::Null,
        Op::NotNull => *v != Val::Null,
        Op::Empty => match v {
            Val::Size(n) => *n == 0,
            Val::Str(s) => s.is_empty(),
            _ => false,
        },
        Op::NotEmpty => match v {
            Val::Null => true,
            Val::Size(n) => *n != 0,
            Val::Str(s) => !s.is_empty(),
            _ => false,
        },
    }
}

/// `TokenUtils.getTokens`: runs of letters and ASCII digits. As `String#split`: a leading
/// separator gives an empty first token, trailing empty ones are dropped.
pub fn tokens(value: &str) -> Vec<String> {
    static SEPARATORS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[^\p{L}0-9]+").expect("valid"));
    let mut parts: Vec<String> = SEPARATORS.split(value).map(str::to_string).collect();
    if parts.len() == 1 {
        return parts;
    }
    while parts.last().is_some_and(String::is_empty) {
        parts.pop();
    }
    parts
}

/// `TokenUtils.createRegex`.
pub fn token_regex(value: &str) -> String {
    tokens(value).iter().map(|t| format!("(?=.*{t})")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Vec<Arg> {
        vec![Arg::Text(s.into())]
    }

    #[test]
    fn nulls_pass_only_the_negated_operators() {
        let a = text("a");
        for (op, expected) in [
            (Op::Eq, false),
            (Op::Ne, true),
            (Op::In, false),
            (Op::NotIn, true),
            (Op::Token { not: true }, true),
            (Op::Null, true),
            (Op::Empty, false),
            (Op::NotEmpty, true),
            (
                Op::Like {
                    case_sensitive: true,
                    mode: Like::Anywhere,
                    not: true,
                },
                false,
            ),
        ] {
            assert_eq!(test(op, &a, &Val::Null), expected, "{op:?}");
        }
    }

    #[test]
    fn dates_are_timestamps() {
        let d = "2020-01-01T00:00:00.000".to_string();
        let args = vec![Arg::Date(d.clone())];
        let v = Val::Date(d);
        for op in [Op::Eq, Op::Ge, Op::Le, Op::Gt, Op::Lt, Op::In] {
            assert!(!test(op, &args, &v), "{op:?}");
        }
        assert!(test(Op::Ne, &args, &v));
        assert!(test(
            Op::Ge,
            &args,
            &Val::Date("2020-01-01T00:00:00.001".into())
        ));
    }

    #[test]
    fn tokens_like_java() {
        assert_eq!(tokens("Corp 01"), ["Corp", "01"]);
        assert_eq!(tokens("-é_1-"), ["", "é", "1"]);
        assert_eq!(tokens(""), [""]);
        assert!(tokens(" - ").is_empty());
        assert_eq!(token_regex("cor-1"), "(?=.*cor)(?=.*1)");
        let v = Val::Str("Corpus data element 01".into());
        assert!(test(Op::Token { not: false }, &text("EL cor"), &v));
        assert!(!test(Op::Token { not: false }, &text("1"), &v));
    }
}
