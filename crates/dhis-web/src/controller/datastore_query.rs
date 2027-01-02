//! Queries with `fields` on the two data stores: `DatastoreQuery` (the language),
//! `DatastoreQueryBuilder` (the SQL) and `JsonWriter` (the answer). What Java refuses is Java's.

use sqlx::{AssertSqlSafe, PgConnection, Row};

use super::metadata_object::NotPorted;
use crate::params::Params;

const INVALID: NotPorted = NotPorted("data store query");

#[derive(Debug, PartialEq)]
struct Field {
    path: String,
    alias: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Shape {
    Null,
    Empty,
    In,
    Compare(&'static str),
    /// `like`, with any text before and after.
    Like(bool, bool),
}

#[derive(Debug, PartialEq)]
struct Filter {
    path: String,
    shape: Shape,
    negated: bool,
    ignore_case: bool,
    value: String,
}

/// A parameter of the statement.
#[derive(Debug, PartialEq)]
enum Arg {
    Text(String),
    Texts(Vec<String>),
    Int(i32),
    Double(f64),
    Bool(bool),
}

#[derive(Debug)]
pub(super) struct DatastoreQuery {
    fields: Vec<Field>,
    filters: Vec<Filter>,
    include_all: bool,
    headless: bool,
    any_filter: bool,
    paging: bool,
    page: i32,
    page_size: i32,
    order_path: String,
    descending: bool,
    numeric: bool,
}

/// Several parameters of one name become one text, as Spring does it.
fn joined(params: &Params, name: &str) -> Option<String> {
    let all = params.all(name);
    (!all.is_empty()).then(|| all.join(","))
}

/// Spring's `StringToBooleanConverter`; of several values, the first counts.
fn flag(params: &Params, name: &str, default: bool) -> Result<bool, NotPorted> {
    let value = match params.all(name)[..] {
        [] => return Ok(default),
        // a request parameter without a text has its default, a member of `DatastoreParams` fails
        [""] if name == "includeAll" => return Ok(default),
        [value, ..] => value.trim().to_ascii_lowercase(),
    };
    match &*value {
        "true" | "on" | "yes" | "1" => Ok(true),
        "false" | "off" | "no" | "0" => Ok(false),
        _ => Err(INVALID),
    }
}

fn number(params: &Params, name: &str, default: i32) -> Result<i32, NotPorted> {
    match params.all(name)[..] {
        [] => Ok(default),
        [n, ..] => n.parse().map_err(|_| INVALID),
    }
}

/// `split("(::|:|~|@)")`, which drops empty texts at the end.
fn parts(expression: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = expression;
    while let Some(at) = rest.find([':', '~', '@']) {
        parts.push(&rest[..at]);
        let length = if rest[at..].starts_with("::") { 2 } else { 1 };
        rest = &rest[at + length..];
    }
    parts.push(rest);
    while parts.len() > 1 && parts.last().is_some_and(|p| p.is_empty()) {
        parts.pop();
    }
    parts
}

/// `normalisePath`: up to six names, which end up in the SQL.
fn normalised(path: &str) -> Result<String, NotPorted> {
    if path == "." {
        return Ok(path.into());
    }
    let mut out = String::new();
    let mut rest = path;
    while let Some(at) = rest.find('[') {
        let (before, from) = rest.split_at(at);
        let (index, after) = from[1..].split_once(']').ok_or(INVALID)?;
        if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
            return Err(INVALID);
        }
        out.push_str(before);
        out.push('.');
        out.push_str(index);
        rest = after;
    }
    out.push_str(rest);
    let name = |n: &str| {
        (1..=32).contains(&n.len())
            && (n.bytes()).all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    if out.split('.').count() > 6 || !out.split('.').all(name) {
        return Err(INVALID);
    }
    Ok(out)
}

/// `parseFields`: `a,b[c,d[e]],f~hoist(alias)`.
fn fields(text: &str) -> Result<Vec<Field>, NotPorted> {
    if !text.is_ascii() {
        return Err(INVALID);
    }
    let mut found = Vec::new();
    let mut parent = String::new();
    let mut add = |parent: &str, field: &str| {
        if field.is_empty() {
            return Ok(());
        }
        let (name, alias) = match field.find("~hoist(") {
            Some(at) if at > 0 => (&field[..at], Some(&field[at + 7..field.len() - 1])),
            _ => (field, None),
        };
        let given = format!("{parent}{name}");
        let alias = match alias {
            Some(alias) => alias.to_string(),
            None if given == "." => "value".into(),
            None => given.clone(),
        };
        let path = normalised(&given)?;
        found.push(Field { path, alias });
        Ok(())
    };
    let bytes = text.as_bytes();
    let mut start = 0;
    while start < text.len() {
        let mut end = start;
        while bytes
            .get(end)
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'.')
        {
            end += 1;
        }
        if bytes.get(end) == Some(&b'~') {
            end += text[end..].find(')').ok_or(INVALID)? + 1;
        }
        let field = &text[start..end];
        start = end + 1;
        match bytes.get(end) {
            None | Some(b',') => add(&parent, field)?,
            Some(b'[' | b'(') => {
                parent.push_str(field);
                parent.push('.');
            }
            Some(b']' | b')') => {
                add(&parent, field)?;
                let outer = parent.strip_suffix('.').unwrap_or("");
                parent.truncate(outer.rfind('.').map_or(0, |at| at + 1));
            }
            Some(_) => return Err(INVALID),
        }
    }
    Ok(found)
}

/// At the commas that are not between brackets or parentheses: `,(?![^\[\]]*\]|[^()]*\))`.
fn split_filters(text: &str) -> Vec<&str> {
    let closes = |rest: &str, pair: [char; 2]| {
        rest.find(pair)
            .is_some_and(|at| rest[at..].starts_with(pair[1]))
    };
    let mut found = Vec::new();
    let mut start = 0;
    for (at, _) in text.match_indices(',') {
        let rest = &text[at + 1..];
        if !closes(rest, ['[', ']']) && !closes(rest, ['(', ')']) {
            found.push(&text[start..at]);
            start = at + 1;
        }
    }
    found.push(&text[start..]);
    while found.len() > 1 && found.last().is_some_and(|p| p.is_empty()) {
        found.pop();
    }
    found
}

fn filter(expression: &str) -> Result<Filter, NotPorted> {
    let parts = parts(expression);
    let [path, operator, value @ ..] = &parts[..] else {
        return Err(INVALID);
    };
    let value = value.join(":");
    let operator = operator.to_ascii_lowercase();
    let (negated, name) = match operator.strip_prefix('!') {
        Some(name) => (true, name),
        None => (matches!(&*operator, "neq" | "ne"), &*operator),
    };
    let (shape, ignore_case) = match name {
        "null" => (Shape::Null, false),
        "empty" => (Shape::Empty, false),
        "in" => (Shape::In, false),
        "eq" => (Shape::Compare(if negated { "!=" } else { "=" }), false),
        "neq" | "ne" if operator == name => (Shape::Compare("!="), false),
        "lt" if !negated => (Shape::Compare("<"), false),
        "lte" | "le" if !negated => (Shape::Compare("<="), false),
        "gt" if !negated => (Shape::Compare(">"), false),
        "gte" | "ge" if !negated => (Shape::Compare(">="), false),
        "ieq" if !negated => (Shape::Compare("="), true),
        "like" => (Shape::Like(true, true), false),
        "$like" => (Shape::Like(false, true), false),
        "like$" => (Shape::Like(true, false), false),
        "ilike" => (Shape::Like(true, true), true),
        "$ilike" | "startswith" => (Shape::Like(false, true), true),
        "ilike$" | "endswith" => (Shape::Like(true, false), true),
        _ => return Err(INVALID),
    };
    let unary = matches!(shape, Shape::Null | Shape::Empty);
    // `DatastoreQueryValidator`
    if unary == !value.trim().is_empty()
        || unary && *path == "_"
        || value.contains('\0')
        || value == "'"
    {
        return Err(INVALID);
    }
    Ok(Filter {
        path: normalised(path)?,
        shape,
        negated,
        ignore_case,
        value,
    })
}

/// The columns of a data store's table.
pub(super) struct Table {
    pub(super) key: &'static str,
    pub(super) value: &'static str,
}

impl Table {
    fn at(&self, path: &str) -> String {
        match path {
            "." => self.value.into(),
            "_" => self.key.into(),
            _ => format!("jsonb_extract_path({}, {})", self.value, names(path)),
        }
    }

    fn text_at(&self, path: &str) -> String {
        match path {
            "." => format!("trim(both '\"' from cast({} as text))", self.value),
            "_" => self.key.into(),
            _ => format!("jsonb_extract_path_text({}, {})", self.value, names(path)),
        }
    }
}

fn names(path: &str) -> String {
    let names: Vec<String> = path.split('.').map(|n| format!("'{n}'")).collect();
    names.join(", ")
}

impl Filter {
    /// `deriveNodeType` and `toTypedFilterArgument`.
    fn argument(&self) -> (&'static str, Arg) {
        let value = &self.value;
        let between = |open, close| value.starts_with(open) && value.ends_with(close);
        let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        let is_number = match value.split_once('.') {
            Some((whole, part)) => !whole.is_empty() && digits(whole) && digits(part),
            None => digits(value),
        };
        match &**value {
            "true" | "false" => ("boolean", Arg::Bool(value == "true")),
            _ if value.len() > 1 && between('{', '}') => ("object", Arg::Text(value.clone())),
            _ if value.len() > 1 && between('[', ']') => {
                let arg = if self.shape == Shape::In {
                    let mut all: Vec<String> = (value[1..value.len() - 1].split(','))
                        .map(str::to_string)
                        .collect();
                    while all.len() > 1 && all.last().is_some_and(|v| v.is_empty()) {
                        all.pop();
                    }
                    Arg::Texts(all)
                } else {
                    Arg::Text(value.clone())
                };
                ("array", arg)
            }
            _ if is_number => {
                let n: f64 = value.parse().unwrap_or(f64::INFINITY);
                // `(int)` of a number that is too large is the largest int, in Rust as in Java
                let arg = match n % 1.0 == 0.0 {
                    true => Arg::Int(n as i32),
                    false => Arg::Double(n),
                };
                ("number", arg)
            }
            _ => ("string", Arg::Text(self.pattern())),
        }
    }

    /// `toTextPatternArgument`
    fn pattern(&self) -> String {
        let quoted = (self.value.strip_prefix('\'')).and_then(|v| v.strip_suffix('\''));
        let mut text = quoted.unwrap_or(&self.value).to_string();
        if self.ignore_case {
            text = text.to_lowercase();
        }
        if let Shape::Like(before, after) = self.shape {
            text = format!(
                "{}{text}{}",
                if before { "%" } else { "" },
                if after { "%" } else { "" }
            )
            .replace('*', "%");
        }
        text
    }

    /// The condition, in parentheses only where Java has them: a filter can have several parts, and
    /// then `and` binds them to those of its neighbours.
    fn sql(&self, table: &Table, args: &mut Vec<Arg>, first: usize) -> Result<String, NotPorted> {
        let (at, text) = (table.at(&self.path), table.text_at(&self.path));
        let not = if self.negated { "!=" } else { "=" };
        let compare = match self.shape {
            Shape::Compare(operator) => operator,
            Shape::Like(..) if self.negated => "not like",
            Shape::Like(..) => "like",
            _ => not,
        };
        match self.shape {
            Shape::Null => return Ok(format!("jsonb_typeof({at}) {not} 'null'")),
            Shape::Empty => {
                return Ok(format!(
                    "(jsonb_typeof({at}) = 'string' and {text} {not} '') \
                     or (jsonb_typeof({at}) = 'array' and jsonb_array_length({at}) {not} 0) \
                     or (jsonb_typeof({at}) = 'object' and {at} {not} '{{}}'::jsonb)"
                ));
            }
            Shape::In if self.value == "null" => return Err(INVALID),
            _ if self.value == "null" => {
                return Ok(format!("jsonb_typeof({at}) {compare} 'null'"));
            }
            _ => {}
        }
        let (kind, arg) = self.argument();
        let is_text = matches!(arg, Arg::Text(_) | Arg::Texts(_));
        let is_key = self.path == "_";
        if !is_text && (is_key || matches!(self.shape, Shape::In | Shape::Like(..))) {
            // PostgreSQL does not compare the two
            return Err(INVALID);
        }
        let mut place = format!("${}", first + args.len());
        place.push_str(match arg {
            Arg::Text(_) => "::text",
            Arg::Texts(_) => "::text[]",
            Arg::Int(_) => "::int",
            Arg::Double(_) => "::float8",
            Arg::Bool(_) => "::boolean",
        });
        let sql = match self.shape {
            Shape::In => {
                let list = match arg {
                    Arg::Texts(_) => place,
                    _ => format!("array[{place}]"),
                };
                let test = match self.negated {
                    true => format!("{text} <> all ({list})"),
                    false => format!("{text} = any ({list})"),
                };
                match is_key {
                    true => test,
                    false => format!("(jsonb_typeof({at}) = 'string') and {test}"),
                }
            }
            _ if is_key || kind == "string" => {
                let text = match self.ignore_case {
                    true => format!("lower({text})"),
                    false => text,
                };
                // for `like`, a backslash in the value escapes what follows
                let test = format!("{text} {compare} {place}");
                match is_key {
                    true => test,
                    false => format!("(jsonb_typeof({at}) = 'string' and {test})"),
                }
            }
            _ => format!("(jsonb_typeof({at}) = '{kind}' and {at} {compare} to_jsonb({place}))"),
        };
        args.push(arg);
        Ok(sql)
    }
}

impl DatastoreQuery {
    pub(super) fn parse(params: &Params) -> Result<Self, NotPorted> {
        let filters = joined(params, "filter").filter(|f| !f.is_empty());
        let filters = filters.as_deref().map(split_filters).unwrap_or_default();
        let order = joined(params, "order").unwrap_or("_".into());
        let (order_path, direction) = match parts(&order)[..] {
            [_] => (&*order, "asc".to_string()),
            [path, direction] => (path, direction.to_ascii_lowercase()),
            _ => return Err(INVALID),
        };
        let (numeric, descending) = match &*direction {
            "asc" => (false, false),
            "desc" => (false, true),
            "nasc" => (true, false),
            "ndesc" => (true, true),
            _ => return Err(INVALID),
        };
        let any_filter = match params.all("rootJunction")[..] {
            [] => false,
            [j] if j.eq_ignore_ascii_case("and") => false,
            [j] if j.eq_ignore_ascii_case("or") => true,
            _ => return Err(INVALID),
        };
        Ok(Self {
            fields: fields(&joined(params, "fields").ok_or(INVALID)?)?,
            filters: filters.into_iter().map(filter).collect::<Result<_, _>>()?,
            include_all: flag(params, "includeAll", false)?,
            headless: flag(params, "headless", false)?,
            any_filter,
            paging: flag(params, "paging", true)?,
            page: number(params, "page", 1)?.max(1),
            page_size: number(params, "pageSize", 50)?.clamp(1, 1000),
            order_path: normalised(order_path)?,
            descending,
            numeric,
        })
    }

    /// `createFetchHQL`; the parameters start at `first`.
    fn sql(
        &self,
        table: &Table,
        from: &str,
        first: usize,
    ) -> Result<(String, Vec<Arg>), NotPorted> {
        let mut args = Vec::new();
        let values: Vec<String> = self.fields.iter().map(|f| table.at(&f.path)).collect();
        let selected: String = values.iter().map(|v| format!(", ({v})::text")).collect();
        let some_value = if self.include_all || values.is_empty() {
            "true".into()
        } else {
            let tests: Vec<String> = values.iter().map(|v| format!("{v} is not null")).collect();
            tests.join(" or ")
        };
        let mut tests = Vec::new();
        for filter in &self.filters {
            tests.push(filter.sql(table, &mut args, first)?);
        }
        let tests = match tests.is_empty() {
            true => "true".into(),
            false => tests.join(if self.any_filter { " or " } else { " and " }),
        };
        let at = table.at(&self.order_path);
        let order = match &*self.order_path {
            "_" => at,
            _ if self.numeric => format!("cast(cast({at} as text) as float8)"),
            "." => format!("cast({at} as text)"),
            _ => at,
        };
        let direction = if self.descending {
            "desc nulls last"
        } else {
            "asc"
        };
        let mut sql = format!(
            "select {}{selected} {from} and ({some_value}) and ({tests}) order by {order} {direction}",
            table.key
        );
        if self.paging {
            let offset = (self.page - 1).wrapping_mul(self.page_size).max(0);
            sql += &format!(" limit {} offset {offset}", self.page_size);
        }
        Ok((sql, args))
    }

    /// The answer. `from` is the `from` and the first condition, with the owner as its first
    /// parameter, if there is one, and the namespace as the next.
    pub(super) async fn answer(
        &self,
        connection: &mut PgConnection,
        table: &Table,
        from: &str,
        owner: Option<i64>,
        namespace: &str,
    ) -> Result<String, NotPorted> {
        let (sql, args) = self.sql(table, from, if owner.is_some() { 3 } else { 2 })?;
        let mut query = sqlx::query(AssertSqlSafe(sql)).persistent(false);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        query = query.bind(namespace);
        for arg in args {
            query = match arg {
                Arg::Text(v) => query.bind(v),
                Arg::Texts(v) => query.bind(v),
                Arg::Int(v) => query.bind(v),
                Arg::Double(v) => query.bind(v),
                Arg::Bool(v) => query.bind(v),
            };
        }
        let failed = |e: sqlx::Error| {
            // such as a numeric order of texts: Java has the message
            tracing::debug!(error = %e, "data store query failed");
            NotPorted("data store query failed")
        };
        let rows = query.fetch_all(connection).await.map_err(failed)?;
        let aliases: Vec<&str> = self.fields.iter().map(|f| &*f.alias).collect();
        let (opening, closing) = (opening(&aliases), closing(&aliases));
        let mut out = String::new();
        if !self.headless {
            out += &format!(
                r#"{{"pager":{{"page":{},"pageSize":{}}},"entries":"#,
                self.page, self.page_size
            );
        }
        out.push('[');
        for (n, row) in rows.iter().enumerate() {
            if n > 0 {
                out.push(',');
            }
            // as it is: Java does not escape the key either
            out += &format!(
                r#"{{"key":"{}""#,
                row.try_get::<String, _>(0).map_err(failed)?
            );
            for (i, (open, close)) in opening.iter().zip(&closing).enumerate() {
                let value: Option<String> = row.try_get(i + 1).map_err(failed)?;
                out.push(',');
                out += open;
                out += value.as_deref().unwrap_or("null");
                out += close;
            }
            out.push('}');
        }
        out.push(']');
        if !self.headless {
            out.push('}');
        }
        Ok(out)
    }
}

/// `split("\\.")`
fn levels(alias: &str) -> Vec<&str> {
    let mut levels: Vec<&str> = alias.split('.').collect();
    while levels.len() > 1 && levels.last().is_some_and(|l| l.is_empty()) {
        levels.pop();
    }
    levels
}

/// `memberOpening`: what the path of a member has that the one before it did not.
fn opening(aliases: &[&str]) -> Vec<String> {
    let mut last: Vec<&str> = Vec::new();
    let mut openings = Vec::new();
    for alias in aliases {
        let path = levels(alias);
        let mut out = String::new();
        for (i, name) in path.iter().enumerate() {
            if last.get(i) != Some(name) {
                if i > 0 && (i >= last.len() || last[i - 1] != path[i - 1]) {
                    out.push('{');
                }
                out += &format!("\"{name}\":");
            }
        }
        openings.push(out);
        last = path;
    }
    openings
}

/// `memberClosing`
fn closing(aliases: &[&str]) -> Vec<String> {
    (0..aliases.len())
        .map(|n| {
            let path = levels(aliases[n]);
            let count = match aliases.get(n + 1).map(|next| levels(next)) {
                None => path.len() - 1,
                Some(next) => {
                    let same = path.iter().zip(&next).take_while(|(a, b)| a == b).count();
                    path.len().saturating_sub(same + 1)
                }
            };
            "}".repeat(count)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(text: &str) -> Vec<(String, String)> {
        let fields = fields(text).ok().unwrap();
        fields.into_iter().map(|f| (f.path, f.alias)).collect()
    }

    #[test]
    fn nested_fields() {
        let same = |p: &str| (p.to_string(), p.to_string());
        assert_eq!(
            paths("a,b[c,d[e]],f"),
            [same("a"), same("b.c"), same("b.d.e"), same("f")]
        );
        assert_eq!(paths("."), [(".".into(), "value".into())]);
        assert_eq!(paths("n~hoist(x.y)"), [("n".into(), "x.y".into())]);
        assert!(paths(",,").is_empty());
        for bad in ["a b", "a_b", "a..b", "a~hoist(", "a.b.c.d.e.f.g", "é"] {
            assert!(fields(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn nested_members() {
        let all = ["o.a", "o.b.c", "p"];
        assert_eq!(opening(&all), ["\"o\":{\"a\":", "\"b\":{\"c\":", "\"p\":"]);
        assert_eq!(closing(&all), ["", "}}", ""]);
        assert_eq!(opening(&["n", "n"]), ["\"n\":", ""]);
    }

    #[test]
    fn filters_apart() {
        assert_eq!(
            split_filters("a:in:[1,2],b:eq:(x,y),c:null"),
            ["a:in:[1,2]", "b:eq:(x,y)", "c:null"]
        );
        assert_eq!(parts("a::eq~b:c::"), ["a", "eq", "b", "c"]);
        let f = filter("n:EQ:99999999999").ok().unwrap();
        assert_eq!(f.argument(), ("number", Arg::Int(i32::MAX)));
        let f = filter("s:$iLike:A*b").ok().unwrap();
        assert_eq!(f.pattern(), "a%b%");
        for bad in [
            "a", "a:foo:1", "a:eq", "a:null:1", "_:empty", "a:!lt:1", "a:!neq:1",
        ] {
            assert!(filter(bad).is_err(), "{bad}");
        }
    }
}
