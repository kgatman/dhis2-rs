//! The `fields` parameter of the tracker exports (`export.fieldfiltering.FieldsParser`, `Fields`),
//! which has other rules than that of metadata: exclusion wins whatever the order, unknown names
//! are ignored, and a list may be given in parentheses too.

use std::collections::{HashMap, HashSet};

/// Which fields of an object are written, and which of their objects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fields {
    /// All fields but the named ones, or only these.
    all_but: bool,
    names: HashSet<String>,
    children: HashMap<String, Fields>,
}

#[derive(Default)]
struct Accumulator {
    includes: HashSet<String>,
    excludes: HashSet<String>,
    children: HashMap<String, Accumulator>,
}

const ALL: &str = "*";
const PRESET_ALL: &str = ":all";
const PRESET_SIMPLE: &str = ":simple";

impl Fields {
    pub fn all() -> Self {
        Self {
            all_but: true,
            ..Self::default()
        }
    }

    /// `None` for what is not ported: transformers, `:simple`, and what Java refuses.
    pub fn parse(input: &str) -> Option<Self> {
        let root = accumulate(input)?;
        let all = root.includes.contains(ALL);
        Some(root.into_fields(all))
    }

    /// Whether the field is written (`test`).
    pub fn has(&self, field: &str) -> bool {
        self.names.contains(field) != self.all_but
    }

    /// `getChildren`, of a field that is written.
    pub fn of(&self, field: &str) -> Fields {
        self.children
            .get(field)
            .cloned()
            .unwrap_or_else(Fields::all)
    }
}

impl Accumulator {
    fn at(&mut self, path: &[String]) -> &mut Accumulator {
        path.iter()
            .fold(self, |a, name| a.children.entry(name.clone()).or_default())
    }

    fn add(&mut self, field: String, excluded: bool) {
        let field = match field.as_str() {
            PRESET_ALL => ALL.to_string(),
            _ => field,
        };
        // neither a preset nor everything can be excluded
        match excluded && field != ALL {
            true => self.excludes.insert(field),
            false => self.includes.insert(field),
        };
    }

    fn into_fields(mut self, all_but: bool) -> Fields {
        let children = std::mem::take(&mut self.children)
            .into_iter()
            .filter(|(name, _)| {
                !self.excludes.contains(name) && (all_but || self.includes.contains(name))
            })
            .map(|(name, child)| {
                let all = child.includes.is_empty() || child.includes.contains(ALL);
                (name, child.into_fields(all))
            })
            .collect();
        let names = match all_but {
            true => self.excludes,
            false => &self.includes - &self.excludes,
        };
        Fields {
            all_but,
            names,
            children,
        }
    }
}

/// `parseFields`. A name is what is between the punctuation, without white space.
fn accumulate(input: &str) -> Option<Accumulator> {
    if ["~", "|", "::", PRESET_SIMPLE]
        .iter()
        .any(|t| input.contains(t))
    {
        return None;
    }
    let mut root = Accumulator::default();
    let mut path: Vec<String> = Vec::new();
    let mut field: Option<String> = None;
    let mut excluded = false;
    let mut rest = input;
    while let Some(c) = rest.chars().next() {
        let end = rest.find([',', '[', ']', '(', ')', ';', '!']);
        if end != Some(0) {
            let (name, after) = rest.split_at(end.unwrap_or(rest.len()));
            // two names in a row, as in `a!b`: the `!` is that of the first
            consume(&mut root, &path, &mut field, &mut excluded);
            field = Some(name.chars().filter(|c| !c.is_whitespace()).collect());
            rest = after;
            continue;
        }
        rest = &rest[c.len_utf8()..];
        match c {
            '!' => excluded = true,
            ',' => consume(&mut root, &path, &mut field, &mut excluded),
            '[' | '(' => {
                let name = field.clone()?;
                consume(&mut root, &path, &mut field, &mut excluded);
                path.push(name);
                root.at(&path);
            }
            ']' | ')' => {
                if path.is_empty() {
                    return None;
                }
                consume(&mut root, &path, &mut field, &mut excluded);
                path.pop();
            }
            _ => {}
        }
    }
    consume(&mut root, &path, &mut field, &mut excluded);
    Some(root)
}

/// `consumeCurrentField`, where there is one.
fn consume(
    root: &mut Accumulator,
    path: &[String],
    field: &mut Option<String>,
    excluded: &mut bool,
) {
    let Some(name) = field.take() else {
        return;
    };
    if !name.is_empty() {
        root.at(path).add(name, *excluded);
    }
    *excluded = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(fields: &Fields) -> String {
        ["a", "b", "c"]
            .into_iter()
            .filter(|f| fields.has(f))
            .collect()
    }

    #[test]
    fn exclusion_wins_whatever_the_order() {
        for (input, expected) in [
            ("*", "abc"),
            (":all,!b", "ac"),
            ("!b,*", "ac"),
            ("a, b,x", "ab"),
            ("a,!a", ""),
            ("!a", ""),
            ("", ""),
            ("!*", "abc"),
            ("a!b", "b"),
            ("b;c", "bc"),
        ] {
            assert_eq!(written(&Fields::parse(input).unwrap()), expected, "{input}");
        }
    }

    #[test]
    fn fields_of_a_field() {
        let of = |input: &str, field: &str| written(&Fields::parse(input).unwrap().of(field));
        assert_eq!(of("a[b,c],b", "a"), "bc");
        assert_eq!(of("a(b)", "a"), "b");
        assert_eq!(of("a[!b]", "a"), "ac");
        assert_eq!(of("*,a[b]", "a"), "b");
        assert_eq!(of("*,a[b]", "b"), "abc");
        assert_eq!(of("a[]", "a"), "abc");
        assert_eq!(of("a[b", "a"), "b");
        assert_eq!(written(&Fields::parse("a[b],c").unwrap()), "ac");
    }

    #[test]
    fn left_to_java() {
        for input in ["a~size", "a::size", "a|size", ":simple", "a]", "[a]", "(a)"] {
            assert_eq!(Fields::parse(input), None, "{input}");
        }
    }
}
