//! The metadata query engine (`QueryService`) for list requests that the `GistBridge` does not
//! hand to Gist: `DefaultQueryParser` (filters), `Order.parse`, `DefaultQueryPlanner` (database or
//! in-memory) and `JpaCriteriaQueryEngine` (the SQL).
//!
//! Filters run where Java runs them: in the database (persisted properties of the object and of
//! the objects it references, sizes and ids of collections, `identifiable`, `query`) or in
//! memory ([`memory`]: display names, attribute values, properties of collection items).
//! Orders the planner would leave to the in-memory engine, and every request Java answers with
//! an error, are [`Unsupported`] (the caller hands them to Java).

pub mod memory;

use dhis_core_model::java::time::{SYSTEM_TZ, parse_local_date_time};
use dhis_schema::hibernate::{self, Entity, MappedProperty};
use dhis_schema::registered::{self, RegisteredSchema};
use dhis_schema::{Property, resolve_translation_base_property_name};

use self::memory::{LeafKind, MemoryPlan, Test};
use crate::attribute_flags::{flag_sql, object_type};
use crate::gist::plan::{Join, SqlParam, collection_join, foreign_key_sql};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unsupported(pub &'static str);

type Result<T> = std::result::Result<T, Unsupported>;

/// Enums whose `toString()` is their `name()` (read from their source): the schema's `constants`
/// are then the names `Enums.getIfPresent` accepts and `EnumType.STRING` stores.
pub const CHECKED_ENUMS: &[&str] = &[
    "org.hisp.dhis.analytics.AggregationType",
    "org.hisp.dhis.common.DataDimensionType",
    "org.hisp.dhis.common.ValueType",
    "org.hisp.dhis.dataelement.DataElementDomain",
];

/// `AclService.LIKE_READ_METADATA`.
const LIKE_READ_METADATA: &str = "r%";

/// What a list query needs besides the request's filters and orders.
#[derive(Debug, Clone)]
pub struct ListQuery<'a> {
    pub schema: &'static RegisteredSchema,
    pub entity: &'static Entity,
    /// `GetObjectListParams#getFilters()` (already split).
    pub filters: &'a [String],
    /// `query` (`Filters.query`), when not empty.
    pub query: Option<&'a str>,
    /// The `order` values (already split).
    pub orders: &'a [String],
    /// `rootJunction=OR`.
    pub any: bool,
    /// The user's database locale (`UserSettings#getUserDbLocale`), as `Locale#toString`.
    pub db_locale: &'a str,
    /// The sharing check's user (uid, group uids); `None` for superusers.
    pub sharing_user: Option<(&'a str, &'a [String])>,
}

/// The `where` and `order by` clauses (on alias `e`) with their bound values (`$1`...).
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Inner joins of the objects referenced by filters (dropping rows without them, whatever
    /// the other filters say, as Hibernate's implicit joins do).
    pub join_sql: String,
    pub where_sql: String,
    pub order_sql: String,
    pub params: Vec<SqlParam>,
    /// Filters to test on the selected rows, before paging.
    pub memory: Option<MemoryPlan>,
}

/// `GetObjectListParams.splitFilters`: the comma-joined `filter` values split into filters.
pub fn split_filters(filters: &str) -> Vec<String> {
    if filters.is_empty() {
        return Vec::new();
    }
    if !filters.contains(',') {
        return vec![filters.to_string()];
    }
    // FILTER_PARTS: (?<property>[a-zA-Z0-9.]+):(?<op>[!$a-zA-Z]{2,10})(?::(?<value>\[[^]]*]|[^,\n\r]+))?
    let b = filters.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    while start < b.len() {
        match match_filter_at(b, start) {
            Some(end) => {
                out.push(filters[start..end].to_string());
                start = end.max(start + 1);
            }
            None => start += 1,
        }
    }
    out
}

/// The end of a `FILTER_PARTS` match starting at `i` (greedy, with Java's backtracking where it
/// matters: the property and operator runs are followed by fixed characters).
fn match_filter_at(b: &[u8], i: usize) -> Option<usize> {
    let prop = |c: u8| c.is_ascii_alphanumeric() || c == b'.';
    let op = |c: u8| c.is_ascii_alphabetic() || c == b'!' || c == b'$';
    let mut j = i;
    while j < b.len() && prop(b[j]) {
        j += 1;
    }
    // the property run cannot give back characters usefully: ':' is no property character
    if j == i || j >= b.len() || b[j] != b':' {
        return None;
    }
    j += 1;
    let op_start = j;
    while j < b.len() && op(b[j]) && j - op_start < 10 {
        j += 1;
    }
    let op_len = j - op_start;
    if op_len < 2 {
        return None;
    }
    // optional value: ':' then '[...]' or a run without ',', '\n', '\r'
    if j < b.len() && b[j] == b':' {
        let v = j + 1;
        if v < b.len()
            && b[v] == b'['
            && let Some(close) = b[v + 1..].iter().position(|&c| c == b']')
        {
            return Some(v + 1 + close + 1);
        }
        let mut k = v;
        while k < b.len() && !matches!(b[k], b',' | b'\n' | b'\r') {
            k += 1;
        }
        if k > v {
            return Some(k);
        }
    }
    // an operator run longer than 10 would have been cut: the regex then needs the next
    // character to be ':' or the end of a match, which it is not when more operator characters
    // follow; the greedy run ends there anyway (a match ends without a value)
    Some(j)
}

/// The `order` parameter values (`List<String>` binding): one value is split at commas and each
/// part trimmed (`StringToCollectionConverter`); several values are taken as they are.
pub fn split_orders(values: &[&str]) -> Vec<String> {
    match values {
        [] => Vec::new(),
        [single] => {
            if single.is_empty() {
                return Vec::new();
            }
            single
                .split(',')
                .map(|p| java_trim(p).to_string())
                .collect()
        }
        many => many.iter().map(|v| v.to_string()).collect(),
    }
}

/// `String#trim`: strips characters up to U+0020 at both ends.
fn java_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c <= ' ')
}

/// `String#split(regex)` for a one-character literal: trailing empty strings removed (an empty
/// input gives `[""]`).
fn java_split(s: &str, sep: char) -> Vec<&str> {
    if s.is_empty() {
        return vec![""];
    }
    let mut parts: Vec<&str> = s.split(sep).collect();
    while parts.len() > 1 && parts.last() == Some(&"") {
        parts.pop();
    }
    if parts.len() == 1 && parts[0].is_empty() {
        // "::" splits into nothing at all
        return Vec::new();
    }
    parts
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValueType {
    Text,
    Int,
    Double,
    Bool,
    Enum,
    /// `date`: the column has no time (Hibernate binds the day only).
    Date {
        day: bool,
    },
}

/// A parsed filter argument (`QueryUtils.parseValue`).
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    Text(String),
    Int(i32),
    Double(f64),
    Bool(bool),
    /// `yyyy-MM-ddTHH:mm:ss.SSS` in the server's time zone.
    Date(String),
}

/// The filter operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Eq,
    Ne,
    Gt,
    Lt,
    Ge,
    Le,
    Like {
        case_sensitive: bool,
        mode: Like,
        not: bool,
    },
    Token {
        not: bool,
    },
    In,
    NotIn,
    Null,
    NotNull,
    Empty,
    NotEmpty,
}

impl Op {
    fn parse(op: &str) -> Option<Op> {
        let like = |case_sensitive, mode, not| Op::Like {
            case_sensitive,
            mode,
            not,
        };
        Some(match op {
            "eq" => Op::Eq,
            "!eq" | "neq" | "ne" => Op::Ne,
            "gt" => Op::Gt,
            "lt" => Op::Lt,
            "gte" | "ge" => Op::Ge,
            "lte" | "le" => Op::Le,
            "ieq" => like(false, Like::Exact, false),
            "like" => like(true, Like::Anywhere, false),
            "!like" => like(true, Like::Anywhere, true),
            "$like" => like(true, Like::Start, false),
            "!$like" => like(true, Like::Start, true),
            "like$" => like(true, Like::End, false),
            "!like$" => like(true, Like::End, true),
            "ilike" => like(false, Like::Anywhere, false),
            "!ilike" => like(false, Like::Anywhere, true),
            "startsWith" | "$ilike" => like(false, Like::Start, false),
            "!$ilike" => like(false, Like::Start, true),
            "endsWith" | "ilike$" => like(false, Like::End, false),
            "!ilike$" => like(false, Like::End, true),
            "token" => Op::Token { not: false },
            "!token" => Op::Token { not: true },
            "in" => Op::In,
            "!in" => Op::NotIn,
            "null" => Op::Null,
            "!null" => Op::NotNull,
            "empty" => Op::Empty,
            "!empty" => Op::NotEmpty,
            _ => return None,
        })
    }

    fn sql(self) -> &'static str {
        match self {
            Op::Eq => "=",
            Op::Ne => "<>",
            Op::Gt => ">",
            Op::Lt => "<",
            Op::Ge => ">=",
            _ => "<=",
        }
    }
}

struct Column<'a> {
    sql: String,
    ty: ValueType,
    property: &'a Property,
}

/// The plain column of a property (persisted, simple, not a collection) of the row `alias`.
fn column<'p>(entity: &Entity, alias: &str, p: &'p Property) -> Result<Column<'p>> {
    if !p.persisted || !p.simple || p.collection || p.embedded_object {
        return Err(Unsupported("property without a plain column"));
    }
    let field = p.field_name.as_deref().ok_or(Unsupported("no field"))?;
    let m = entity
        .properties
        .get(field)
        .ok_or(Unsupported("property not mapped"))?;
    if m.kind != "property" || m.formula || m.column_table.is_some() {
        return Err(Unsupported("mapping kind"));
    }
    let col = m.column.as_deref().ok_or(Unsupported("no column"))?;
    let ty = if p.property_type.name() == "CONSTANT" {
        let checked = p
            .klass
            .as_deref()
            .is_some_and(|k| CHECKED_ENUMS.contains(&k));
        if !checked || m.hibernate_type.as_deref() != Some("enum-string") {
            return Err(Unsupported("enum mapping"));
        }
        ValueType::Enum
    } else {
        let (ty, ok) = match p.klass.as_deref() {
            Some("java.lang.String") => (ValueType::Text, ["text", "string"]),
            Some("java.lang.Integer") => (ValueType::Int, ["integer", "integer"]),
            Some("java.lang.Double") => (ValueType::Double, ["double", "double"]),
            Some("java.lang.Boolean") => (ValueType::Bool, ["boolean", "boolean"]),
            Some("java.util.Date") => match m.hibernate_type.as_deref() {
                Some("timestamp") => (ValueType::Date { day: false }, ["timestamp", "timestamp"]),
                Some("date") => (ValueType::Date { day: true }, ["date", "date"]),
                None if matches!(field, "created" | "lastUpdated") => {
                    (ValueType::Date { day: false }, ["timestamp", "timestamp"])
                }
                _ => return Err(Unsupported("date mapping")),
            },
            // primitives have no parser (400)
            _ => return Err(Unsupported("property type")),
        };
        if !m.hibernate_type.as_deref().is_none_or(|t| ok.contains(&t)) {
            return Err(Unsupported("hibernate type"));
        }
        ty
    };
    Ok(Column {
        sql: format!("{alias}.{col}"),
        ty,
        property: p,
    })
}

/// `DateUtils.parseDate` as `yyyy-MM-ddTHH:mm:ss.SSS`. The forms with a zone or another number of
/// digits are not reproduced.
fn parse_date(v: &str) -> Option<String> {
    let shape: String = v
        .chars()
        .map(|c| if c.is_ascii_digit() { '9' } else { c })
        .collect();
    let full = match shape.as_str() {
        "9999" => format!("{v}-01-01T00:00:00.000"),
        "99999999" => format!("{}-{}-{}T00:00:00.000", &v[..4], &v[4..6], &v[6..]),
        "9999-99" => format!("{v}-01T00:00:00.000"),
        "9999-99-99" => format!("{v}T00:00:00.000"),
        "9999-99-99T99" => format!("{v}:00:00.000"),
        "9999-99-99T99:99" => format!("{v}:00.000"),
        "9999-99-99T99:99:99" => format!("{v}.000"),
        "9999-99-99T99:99:99.999" => v.to_string(),
        _ => return None,
    };
    parse_local_date_time(&full, &SYSTEM_TZ)?;
    Some(full)
}

/// `QueryUtils.parseValue(klass, value)` for the supported types; `None` where Java fails.
fn parse_value(ty: ValueType, constants: Option<&[String]>, v: &str) -> Option<Arg> {
    Some(match ty {
        ValueType::Text => Arg::Text(v.to_string()),
        // Integer.valueOf: optional sign, decimal digits (ASCII only here)
        ValueType::Int => {
            let digits = v.strip_prefix(['+', '-']).unwrap_or(v);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Arg::Int(v.parse().ok()?)
        }
        // Double.valueOf accepts more (hex, suffixes, whitespace, NaN): only plain decimals here
        ValueType::Double => {
            let s = v.strip_prefix(['+', '-']).unwrap_or(v);
            let (mantissa, exp) = match s.find(['e', 'E']) {
                Some(i) => (&s[..i], Some(&s[i + 1..])),
                None => (s, None),
            };
            let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
            let digits_ok = |d: &str| d.bytes().all(|b| b.is_ascii_digit());
            let exp_ok = exp.is_none_or(|e| {
                let e = e.strip_prefix(['+', '-']).unwrap_or(e);
                !e.is_empty() && digits_ok(e)
            });
            if (int.is_empty() && frac.is_empty()) || !digits_ok(int) || !digits_ok(frac) || !exp_ok
            {
                return None;
            }
            let d: f64 = v.parse().ok()?;
            if !d.is_finite() {
                return None;
            }
            Arg::Double(d)
        }
        // Boolean.valueOf: "true" in any case, anything else false
        ValueType::Bool => Arg::Bool(v.eq_ignore_ascii_case("true")),
        ValueType::Enum => {
            if !constants?.iter().any(|n| n == v) {
                return None;
            }
            Arg::Text(v.to_string())
        }
        ValueType::Date { .. } => Arg::Date(parse_date(v)?),
    })
}

/// The arguments of an operator for a property of type `ty`, as `DefaultQueryParser` parses and
/// the operator's constructor accepts them (anything else is a 400).
fn parse_args(
    op: Op,
    ty: ValueType,
    constants: Option<&[String]>,
    arg: Option<&str>,
) -> Result<Vec<Arg>> {
    if matches!(op, Op::Null | Op::NotNull | Op::Empty | Op::NotEmpty) {
        return Ok(Vec::new());
    }
    let arg = arg.ok_or(Unsupported("filter without value"))?;
    let parse = |v: &str| parse_value(ty, constants, v).ok_or(Unsupported("filter value"));
    match op {
        Op::In | Op::NotIn => {
            let inner = arg
                .strip_prefix('[')
                .and_then(|r| r.strip_suffix(']'))
                .ok_or(Unsupported("in without brackets"))?;
            let items = java_split(inner, ',')
                .into_iter()
                .map(parse)
                .collect::<Result<Vec<_>>>()?;
            if items.is_empty() {
                return Err(Unsupported("empty in"));
            }
            Ok(items)
        }
        Op::Like { .. } | Op::Token { .. } if ty != ValueType::Text => {
            Err(Unsupported("text operator on non-text"))
        }
        Op::Gt | Op::Lt | Op::Ge | Op::Le if ty == ValueType::Enum => {
            Err(Unsupported("enum comparison"))
        }
        _ => Ok(vec![parse(arg)?]),
    }
}

/// `String#toLowerCase(locale)` where every locale agrees (ASCII without `I`, which Turkish
/// and Azeri lower differently); `None` otherwise.
fn lower_safe(v: &str) -> Option<String> {
    (v.is_ascii() && !v.contains('I')).then(|| v.to_ascii_lowercase())
}

#[derive(Default)]
struct Builder {
    params: Vec<SqlParam>,
    /// The joined references: their path and alias.
    joined: Vec<(String, String)>,
    join_sql: String,
    /// The in-memory columns.
    columns: Vec<String>,
    /// Aliases used in sub-selects.
    aliases: usize,
}

impl Builder {
    fn bind(&mut self, p: SqlParam) -> String {
        self.params.push(p);
        format!("${}", self.params.len())
    }

    fn bind_arg(&mut self, a: &Arg, ty: ValueType) -> String {
        match a {
            Arg::Text(s) => self.bind(SqlParam::Text(s.clone())),
            Arg::Int(i) => self.bind(SqlParam::Int(*i)),
            Arg::Double(d) => self.bind(SqlParam::Double(*d)),
            Arg::Bool(v) => self.bind(SqlParam::Bool(*v)),
            Arg::Date(d) => {
                let p = self.bind(SqlParam::Text(d.replace('T', " ")));
                if ty == (ValueType::Date { day: true }) {
                    format!("cast(cast({p} as timestamp) as date)")
                } else {
                    format!("cast({p} as timestamp)")
                }
            }
        }
    }

    fn alias(&mut self) -> String {
        self.aliases += 1;
        format!("m{}", self.aliases)
    }

    fn memory_column(&mut self, sql: String) -> usize {
        match self.columns.iter().position(|c| *c == sql) {
            Some(i) => i,
            None => {
                self.columns.push(sql);
                self.columns.len() - 1
            }
        }
    }
}

/// Where a text value has to match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Like {
    Exact,
    Start,
    End,
    Anywhere,
}

impl Like {
    fn pattern(self, v: &str) -> String {
        match self {
            Like::Exact => v.to_string(),
            Like::Start => format!("{v}%"),
            Like::End => format!("%{v}"),
            Like::Anywhere => format!("%{v}%"),
        }
    }
}

/// A `filter` as `DefaultQueryParser` reads it.
struct Parsed {
    target: Target,
    op: Op,
    arg: Option<String>,
}

enum Target {
    /// `identifiable`: id, code, name and (if persisted) short name.
    Identifiable,
    /// The value of an attribute.
    Attribute(String),
    /// A property path; all but the last are references or collections.
    Path(Vec<&'static Property>),
}

fn parse_filter(schema: &'static RegisteredSchema, filter: &str) -> Result<Parsed> {
    // rewriteFilter
    let rewritten;
    let filter = if filter.starts_with("attributeValues.attribute.id:eq:") {
        let uid = filter.rsplit(':').next().unwrap_or("");
        rewritten = format!("{uid}:!null");
        rewritten.as_str()
    } else {
        filter
    };
    let parts = java_split(filter, ':');
    if parts.len() < 2 {
        return Err(Unsupported("invalid filter"));
    }
    let path = parts[0];
    let op = Op::parse(parts[1]).ok_or(Unsupported("filter operator"))?;
    let arg = (parts.len() >= 3).then(|| parts[2..].join(":"));
    let target = match path {
        "identifiable" => {
            if matches!(op, Op::In | Op::NotIn) {
                return Err(Unsupported("identifiable in"));
            }
            Target::Identifiable
        }
        "mentions" => return Err(Unsupported("mentions")),
        _ => match resolve(schema, path)? {
            Some(props) => Target::Path(props),
            None => {
                let b = path.as_bytes();
                let uid = b.len() == 11
                    && b[0].is_ascii_alphabetic()
                    && b.iter().all(u8::is_ascii_alphanumeric);
                if !uid || matches!(op, Op::In | Op::NotIn) {
                    return Err(Unsupported("unknown filter property"));
                }
                Target::Attribute(path.to_string())
            }
        },
    };
    Ok(Parsed { target, op, arg })
}

/// `DefaultQueryParser#getProperty`: `None` if a property does not exist.
fn resolve(
    schema: &'static RegisteredSchema,
    path: &str,
) -> Result<Option<Vec<&'static Property>>> {
    let names = java_split(path, '.');
    let mut schema = Some(schema);
    let mut out = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let Some(p) = schema
            .ok_or(Unsupported("path through an unregistered type"))?
            .property(name)
        else {
            return Ok(None);
        };
        if i + 1 < names.len() {
            if p.simple && !p.collection {
                return Err(Unsupported("path through a simple property"));
            }
            let next = if p.collection {
                p.item_klass.as_deref()
            } else {
                p.klass.as_deref()
            };
            schema = next.and_then(registered::by_klass);
        }
        out.push(p);
    }
    Ok((!out.is_empty()).then_some(out))
}

/// `DefaultQueryPlanner#isDbFilter`.
fn is_db_filter(f: &Parsed, any: bool) -> Result<bool> {
    let path = match &f.target {
        Target::Identifiable => return Ok(true),
        Target::Attribute(_) => return Ok(false),
        Target::Path(p) => p,
    };
    if path.iter().any(|p| !p.persisted) {
        return Ok(false);
    }
    // Attribute.ObjectType#isValidType
    if let [p] = path[..]
        && object_type(&p.name).is_some()
    {
        return Ok(false);
    }
    let (Some(last), aliases) = (path.last(), &path[..path.len() - 1]) else {
        return Err(Unsupported("empty path"));
    };
    if aliases.is_empty() {
        return Ok(true);
    }
    if is_collection_id(path) && !any {
        match f.op {
            Op::Eq | Op::In => return Ok(true),
            // the pinned version tests these like `eq` and `in` (the operators are subclasses),
            // later ones in memory
            Op::Ne | Op::NotIn => return Err(Unsupported("negated filter on collection ids")),
            _ => {}
        }
    }
    Ok(!aliases.iter().any(|p| p.collection || p.embedded_object) && last.simple)
}

/// `isCollectionIdPath`: the id of an object reached through at least one collection.
fn is_collection_id(path: &[&'static Property]) -> bool {
    let aliases = &path[..path.len() - 1];
    path[path.len() - 1].name == "id"
        && !aliases.iter().any(|p| p.embedded_object)
        && aliases.iter().any(|p| p.collection)
        && !aliases.iter().any(|p| p.simple && !p.collection)
}

/// `DefaultQueryPlanner#split`: the conditions run in the database (`None`: no filter at all) and
/// the tests run in memory.
#[allow(clippy::type_complexity)]
fn split_plan(
    q: &ListQuery<'_>,
    b: &mut Builder,
) -> Result<(Option<Vec<String>>, Option<Vec<Test>>)> {
    let parsed = q
        .filters
        .iter()
        .map(|f| parse_filter(q.schema, f))
        .collect::<Result<Vec<_>>>()?;
    let mut db = parsed
        .iter()
        .map(|f| is_db_filter(f, q.any))
        .collect::<Result<Vec<_>>>()?;
    let alias = |f: &Parsed| match &f.target {
        Target::Path(p) if p.len() > 1 => p[0].field_name.clone(),
        _ => None,
    };
    let mut roots: Vec<String> = Vec::new();
    for (f, _) in parsed.iter().zip(&db).filter(|(_, db)| **db) {
        if let Some(a) = alias(f)
            && !roots.contains(&a)
        {
            roots.push(a);
        }
    }
    if roots.len() > 1 {
        // filters through different references are not joined
        for (f, db) in parsed.iter().zip(&mut db) {
            *db = *db && alias(f).is_none();
        }
    }
    let mut query_in_db = true;
    if q.any && db.contains(&false) && (db.contains(&true) || q.query.is_some()) {
        db.fill(false);
        query_in_db = false;
    }

    let mut sql = Vec::new();
    let mut tests = Vec::new();
    for (f, db) in parsed.iter().zip(&db) {
        if *db {
            sql.extend(db_filter(q, f, b)?);
        } else {
            tests.push(memory_filter(q, f, b)?);
        }
    }
    if let Some(v) = q.query {
        if query_in_db {
            sql.push(query_sql(q, v, b)?);
        } else {
            tests.push(memory_query(q, v, b)?);
        }
    }
    let has_db = db.contains(&true) || (q.query.is_some() && query_in_db);
    Ok((has_db.then_some(sql), (!tests.is_empty()).then_some(tests)))
}

/// The mapping of a property.
fn mapped<'m>(entity: &'m Entity, p: &Property) -> Result<&'m MappedProperty> {
    entity
        .properties
        .get(p.field_name.as_deref().ok_or(Unsupported("no field"))?)
        .ok_or(Unsupported("property not mapped"))
}

fn plain_entity(klass: Option<&str>) -> Result<&'static Entity> {
    klass
        .and_then(hibernate::entity)
        .filter(|e| e.is_plain_class())
        .ok_or(Unsupported("mapping shape"))
}

fn table_and_id(entity: &'static Entity) -> Result<(&'static str, &'static str)> {
    let id = entity.id.as_ref().ok_or(Unsupported("no id"))?;
    let table = entity.table.as_deref().ok_or(Unsupported("no table"))?;
    Ok((table, &id.column))
}

/// The foreign key of a reference of the row `alias` and the type it points to.
fn reference(entity: &Entity, alias: &str, p: &Property) -> Result<(String, &'static Entity)> {
    let m = mapped(entity, p)?;
    if m.kind != "many-to-one" {
        return Err(Unsupported("reference mapping"));
    }
    let fk = foreign_key_sql(entity, m, alias).ok_or(Unsupported("no fk column"))?;
    Ok((fk, plain_entity(m.class.as_deref())?))
}

/// The rows of a collection of the row `owner`: a `from` item and its condition, with the item's
/// alias and entity.
fn collection_rows(
    entity: &'static Entity,
    owner: &str,
    p: &'static Property,
    b: &mut Builder,
) -> Result<(String, String, String, &'static Entity)> {
    let (_, owner_id) = table_and_id(entity)?;
    let a = b.alias();
    match collection_join(entity, p).map_err(|e| Unsupported(e.0))? {
        Join::Table {
            table,
            key,
            elem,
            item,
        } => {
            let item = plain_entity(Some(item))?;
            let (t, id) = table_and_id(item)?;
            let j = b.alias();
            Ok((
                format!("{table} {j} join {t} {a} on {a}.{id} = {j}.{elem}"),
                format!("{j}.{key} = {owner}.{owner_id}"),
                a,
                item,
            ))
        }
        Join::Child { table, fk } => {
            let item = plain_entity(p.item_klass.as_deref())?;
            Ok((
                format!("{table} {a}"),
                format!("{a}.{fk} = {owner}.{owner_id}"),
                a,
                item,
            ))
        }
        Join::Elements { .. } => Err(Unsupported("path through values")),
    }
}

/// `size(collection)`.
fn size_sql(entity: &Entity, owner: &str, p: &Property, b: &mut Builder) -> Result<String> {
    let id = &entity.id.as_ref().ok_or(Unsupported("no id"))?.column;
    let a = b.alias();
    let join = collection_join(entity, p).map_err(|e| Unsupported(e.0))?;
    let (table, key) = match &join {
        Join::Table { table, key, .. } | Join::Elements { table, key } => (table, key),
        Join::Child { table, fk } => (table, fk),
    };
    Ok(format!(
        "(select count({a}.{key}) from {table} {a} where {a}.{key} = {owner}.{id})"
    ))
}

/// A filter run in the database; `None` when Java leaves the predicate out.
fn db_filter(q: &ListQuery<'_>, f: &Parsed, b: &mut Builder) -> Result<Option<String>> {
    let path = match &f.target {
        Target::Identifiable => return identifiable_sql(q, f, b).map(Some),
        Target::Attribute(_) => return Err(Unsupported("attribute filter")),
        Target::Path(p) => p,
    };
    if path.len() == 1 {
        return root_filter(q, f, path[0], b);
    }
    if is_collection_id(path) && !q.any {
        return collection_id_sql(q, f, path, b).map(Some);
    }
    let (mut entity, mut alias, mut key) = (q.entity, "e".to_string(), String::new());
    for p in &path[..path.len() - 1] {
        // the engine also names each alias on the root (`root.get(alias)`): an error otherwise
        let field = p.field_name.as_deref().ok_or(Unsupported("no field"))?;
        if !q.entity.properties.contains_key(field) {
            return Err(Unsupported("alias unknown to the object"));
        }
        let (fk, target) = reference(entity, &alias, p)?;
        key = format!("{key}.{field}");
        alias = match b.joined.iter().find(|(k, _)| *k == key) {
            Some((_, a)) => a.clone(),
            None => {
                let (table, id) = table_and_id(target)?;
                let a = b.alias();
                b.join_sql
                    .push_str(&format!(" join {table} {a} on {a}.{id} = {fk}"));
                b.joined.push((key.clone(), a.clone()));
                a
            }
        };
        entity = target;
    }
    let c = column(entity, &alias, path[path.len() - 1])?;
    predicate(q, &c, f.op, f.arg.as_deref(), b)
}

/// A filter on a property of the object itself.
fn root_filter(
    q: &ListQuery<'_>,
    f: &Parsed,
    p: &'static Property,
    b: &mut Builder,
) -> Result<Option<String>> {
    let m = mapped(q.entity, p)?;
    if m.kind == "property" && !(p.simple && !p.collection) {
        // a JSON value
        let json = m
            .hibernate_type
            .as_deref()
            .is_some_and(|t| ["jblTranslations", "jsbAttributeValues"].contains(&t));
        let col = m
            .column
            .as_deref()
            .filter(|_| json && !m.formula && m.column_table.is_none())
            .ok_or(Unsupported("filter on a JSON value"))?;
        if m.hibernate_type.as_deref() == Some("jblTranslations")
            && matches!(f.op, Op::Empty | Op::NotEmpty)
        {
            // Hibernate cannot cast this type to a string: a 400 at the pinned ref (fixed since)
            return Err(Unsupported("emptiness of translations"));
        }
        return emptiness_sql(&format!("e.{col}"), f.op).map(Some);
    }
    if p.collection {
        let args = parse_args(f.op, ValueType::Int, None, f.arg.as_deref())?;
        let op = match f.op {
            Op::Eq | Op::Ne | Op::Gt | Op::Lt | Op::Ge | Op::Le => f.op,
            Op::Empty => Op::Eq,
            Op::NotEmpty => Op::Gt,
            _ => return Err(Unsupported("filter operator on a collection")),
        };
        let size = match args.first() {
            Some(Arg::Int(n)) => *n,
            _ => 0,
        };
        let sql = size_sql(q.entity, "e", p, b)?;
        return Ok(Some(format!("{sql} {} {size}", op.sql())));
    }
    if !p.simple {
        let (fk, _) = reference(q.entity, "e", p)?;
        return match f.op {
            Op::Null => Ok(Some(format!("{fk} is null"))),
            Op::NotNull => Ok(Some(format!("{fk} is not null"))),
            _ => Err(Unsupported("filter operator on a reference")),
        };
    }
    let c = column(q.entity, "e", p)?;
    predicate(q, &c, f.op, f.arg.as_deref(), b)
}

/// `EmptyOperator`/`NotEmptyOperator` on a column (and the null operators).
fn emptiness_sql(col: &str, op: Op) -> Result<String> {
    Ok(match op {
        Op::Null => format!("{col} is null"),
        Op::NotNull => format!("{col} is not null"),
        Op::Empty => {
            format!("({col} is null or cast({col} as varchar) in ('null', '[]', '{{}}'))")
        }
        Op::NotEmpty => {
            format!("({col} is not null and cast({col} as varchar) not in ('null', '[]', '{{}}'))")
        }
        _ => return Err(Unsupported("filter operator on a JSON value")),
    })
}

/// `getCollectionIdExistsPredicate`.
fn collection_id_sql(
    q: &ListQuery<'_>,
    f: &Parsed,
    path: &[&'static Property],
    b: &mut Builder,
) -> Result<String> {
    let args = parse_args(f.op, ValueType::Text, None, f.arg.as_deref())?;
    let (mut entity, mut alias) = (q.entity, "e".to_string());
    let (mut tables, mut conditions) = (Vec::new(), Vec::new());
    for p in &path[..path.len() - 1] {
        if p.collection {
            let (from, on, a, item) = collection_rows(entity, &alias, p, b)?;
            tables.push(from);
            conditions.push(on);
            (alias, entity) = (a, item);
        } else {
            let (fk, target) = reference(entity, &alias, p)?;
            let (table, id) = table_and_id(target)?;
            let a = b.alias();
            tables.push(format!("{table} {a}"));
            conditions.push(format!("{a}.{id} = {fk}"));
            (alias, entity) = (a, target);
        }
    }
    let c = column(entity, &alias, path[path.len() - 1])?;
    let values: Vec<String> = args.iter().map(|a| b.bind_arg(a, c.ty)).collect();
    Ok(format!(
        "exists (select 1 from {} where {} and {} in ({}))",
        tables.join(" cross join "),
        conditions.join(" and "),
        c.sql,
        values.join(", ")
    ))
}

/// `Operator#getPredicate` on a plain column; `None` when Java leaves the predicate out.
fn predicate(
    q: &ListQuery<'_>,
    c: &Column<'_>,
    op: Op,
    arg: Option<&str>,
    b: &mut Builder,
) -> Result<Option<String>> {
    let args = parse_args(op, c.ty, c.property.constants.as_deref(), arg)?;
    let text = match args.first() {
        Some(Arg::Text(t)) => t.as_str(),
        _ => "",
    };
    Ok(Some(match op {
        Op::Eq | Op::Ne | Op::Gt | Op::Lt | Op::Ge | Op::Le => {
            format!("{} {} {}", c.sql, op.sql(), b.bind_arg(&args[0], c.ty))
        }
        Op::In | Op::NotIn => {
            let items: Vec<String> = args.iter().map(|a| b.bind_arg(a, c.ty)).collect();
            let in_sql = format!("{} in ({})", c.sql, items.join(", "));
            if op == Op::In {
                in_sql
            } else {
                format!("not ({in_sql})")
            }
        }
        Op::Like {
            case_sensitive,
            mode,
            not,
        } => {
            let a = text.replace('%', "");
            let (lhs, v) = if case_sensitive {
                (c.sql.clone(), a)
            } else {
                (
                    format!("lower({})", c.sql),
                    lower_safe(&a).ok_or(Unsupported("locale-dependent lower case"))?,
                )
            };
            let rhs = b.bind(SqlParam::Text(mode.pattern(&v)));
            match (mode, not) {
                (Like::Exact, false) => format!("{lhs} = {rhs}"),
                (Like::Exact, true) => format!("{lhs} <> {rhs}"),
                (_, false) => format!("{lhs} like {rhs}"),
                (_, true) => format!("{lhs} not like {rhs}"),
            }
        }
        Op::Token { not } => {
            let value = text.to_lowercase();
            if !not
                && c.property.field_name.as_deref() == Some("uid")
                && value.encode_utf16().count() < 4
            {
                return Ok(None);
            }
            let regex = b.bind(SqlParam::Text(memory::token_regex(&value)));
            let found = format!("regexp_search({}, {regex})", c.sql);
            match c.property.translation_key.as_deref() {
                _ if not => format!("{found} = false"),
                Some(key) if c.property.translatable => {
                    // the object's own translations, also for a referenced object's property
                    let tr = plain_column(q.entity, "translations")?;
                    let language = q.db_locale.split('_').next().unwrap_or("");
                    format!(
                        "(jsonb_search_translated_token({tr}, '{{{}}}', '{}', {regex}) = true or {found} = true)",
                        literal_safe(key)?,
                        literal_safe(language)?
                    )
                }
                _ => format!("{found} = true"),
            }
        }
        Op::Null | Op::NotNull => emptiness_sql(&c.sql, op)?,
        Op::Empty | Op::NotEmpty if c.ty == ValueType::Text => emptiness_sql(&c.sql, op)?,
        Op::Empty | Op::NotEmpty => return Err(Unsupported("empty on non-text")),
    }))
}

/// The properties `identifiable` stands for.
fn identifiable_properties(q: &ListQuery<'_>) -> Result<Vec<&'static Property>> {
    let mut out = Vec::new();
    for name in ["id", "code", "name"] {
        out.push(
            q.schema
                .property(name)
                .ok_or(Unsupported("identifiable property"))?,
        );
    }
    out.extend(q.schema.property("shortName").filter(|p| p.persisted));
    Ok(out)
}

/// `buildIdentifiableFilter`.
fn identifiable_sql(q: &ListQuery<'_>, f: &Parsed, b: &mut Builder) -> Result<String> {
    let mut or = Vec::new();
    for p in identifiable_properties(q)? {
        let c = column(q.entity, "e", p)?;
        if c.ty != ValueType::Text {
            return Err(Unsupported("identifiable column"));
        }
        or.extend(predicate(q, &c, f.op, f.arg.as_deref(), b)?);
    }
    Ok(format!("({})", or.join(" or ")))
}

/// A filter tested in memory.
fn memory_filter(q: &ListQuery<'_>, f: &Parsed, b: &mut Builder) -> Result<Test> {
    match &f.target {
        Target::Identifiable => Ok(Test::Any(
            identifiable_properties(q)?
                .into_iter()
                .map(|p| memory_test(q, &[p], f.op, f.arg.as_deref(), b))
                .collect::<Result<_>>()?,
        )),
        Target::Attribute(uid) => {
            let col = q
                .entity
                .properties
                .get("attributeValues")
                .filter(|m| m.hibernate_type.as_deref() == Some("jsbAttributeValues"))
                .and_then(|m| m.column.as_deref())
                .ok_or(Unsupported("no attribute values column"))?;
            let sql = format!(
                "jsonb_build_array(jsonb_extract_path_text(e.{col}, '{}', 'value'))",
                literal_safe(uid)?
            );
            Ok(Test::Leaf {
                column: b.memory_column(sql),
                kind: LeafKind::Text,
                op: f.op,
                args: parse_args(f.op, ValueType::Text, None, f.arg.as_deref())?,
            })
        }
        Target::Path(path) => memory_test(q, path, f.op, f.arg.as_deref(), b),
    }
}

/// `InMemoryQueryEngine#matchesQuery`.
fn memory_query(q: &ListQuery<'_>, value: &str, b: &mut Builder) -> Result<Test> {
    let like = Op::Like {
        case_sensitive: false,
        mode: Like::Anywhere,
        not: false,
    };
    let mut tests = Vec::new();
    for (name, op) in [("id", Op::Eq), ("code", Op::Eq), ("name", like)] {
        let p = q
            .schema
            .property(name)
            .ok_or(Unsupported("query property"))?;
        tests.push(memory_test(q, &[p], op, Some(value), b)?);
    }
    Ok(Test::Any(tests))
}

fn memory_test(
    q: &ListQuery<'_>,
    path: &[&'static Property],
    op: Op,
    arg: Option<&str>,
    b: &mut Builder,
) -> Result<Test> {
    let start = b.aliases;
    let (sql, kind) = values_sql(q.entity, "e", path, b)?;
    let ty = match kind {
        LeafKind::Text | LeafKind::Translated(_) => ValueType::Text,
        LeafKind::Date => ValueType::Date { day: false },
        LeafKind::Size => ValueType::Int,
        LeafKind::Bool => {
            if !matches!(op, Op::Eq | Op::Ne | Op::Null | Op::NotNull) {
                return Err(Unsupported("filter operator on a boolean"));
            }
            ValueType::Bool
        }
        LeafKind::Object => {
            if !matches!(op, Op::Null | Op::NotNull) {
                return Err(Unsupported("filter operator on a reference"));
            }
            ValueType::Text
        }
    };
    if kind == LeafKind::Size && matches!(op, Op::In | Op::NotIn | Op::Null | Op::NotNull) {
        return Err(Unsupported("filter operator on a collection"));
    }
    // the aliases are local to the expression: equal paths give equal columns
    b.aliases = start;
    Ok(Test::Leaf {
        column: b.memory_column(sql),
        kind,
        op,
        args: parse_args(op, ty, None, arg)?,
    })
}

/// The values a path reaches from the row `alias`, as a JSONB array: one per collection item, a
/// single null where a reference is missing, none for an empty collection.
fn values_sql(
    entity: &'static Entity,
    alias: &str,
    path: &[&'static Property],
    b: &mut Builder,
) -> Result<(String, LeafKind)> {
    let (p, rest) = path.split_first().ok_or(Unsupported("empty path"))?;
    if rest.is_empty() {
        let (sql, kind) = leaf_sql(entity, alias, p, b)?;
        return Ok((format!("jsonb_build_array({sql})"), kind));
    }
    if p.embedded_object || !p.persisted {
        return Err(Unsupported("path through a computed property"));
    }
    if p.collection {
        let (from, on, a, item) = collection_rows(entity, alias, p, b)?;
        let (inner, kind) = values_sql(item, &a, rest, b)?;
        let v = b.alias();
        return Ok((
            format!(
                "(select coalesce(jsonb_agg({v}.x), '[]') from {from} \
                 cross join lateral jsonb_array_elements({inner}) {v}(x) where {on})"
            ),
            kind,
        ));
    }
    let (fk, target) = reference(entity, alias, p)?;
    let (table, id) = table_and_id(target)?;
    let a = b.alias();
    let (inner, kind) = values_sql(target, &a, rest, b)?;
    Ok((
        format!(
            "(case when {fk} is null then '[null]'::jsonb \
             else (select {inner} from {table} {a} where {a}.{id} = {fk}) end)"
        ),
        kind,
    ))
}

/// The value a getter returns, for the getters read from the Java source.
fn leaf_sql(
    entity: &'static Entity,
    alias: &str,
    p: &'static Property,
    b: &mut Builder,
) -> Result<(String, LeafKind)> {
    let is_user = ["username", "firstName"]
        .iter()
        .all(|f| entity.properties.contains_key(*f));
    // a plain text column behind a getter that returns the field
    let text = |field: &str| -> Result<String> {
        let checked = match field {
            "uid" | "username" => true,
            // User#getName is derived
            "name" | "code" | "shortName" | "description" => !is_user,
            _ => false,
        };
        entity
            .properties
            .get(field)
            .filter(|m| {
                checked
                    && m.kind == "property"
                    && !m.getter
                    && !m.formula
                    && m.column_table.is_none()
                    && m.hibernate_type
                        .as_deref()
                        .is_none_or(|t| ["text", "string"].contains(&t))
            })
            .and_then(|m| m.column.as_deref())
            .map(|c| format!("{alias}.{c}"))
            .ok_or(Unsupported("getter not reproduced"))
    };
    let translated = match p.name.as_str() {
        "displayName" => Some(("NAME", "name")),
        "displayShortName" => Some(("SHORT_NAME", "shortName")),
        "displayDescription" => Some(("DESCRIPTION", "description")),
        _ => None,
    };
    if let Some((key, base)) = translated {
        let base = text(base)?;
        let tr = entity
            .properties
            .get("translations")
            .filter(|m| m.hibernate_type.as_deref() == Some("jblTranslations"))
            .and_then(|m| m.column.as_deref())
            .ok_or(Unsupported("no translations column"))?;
        return Ok((
            format!("jsonb_build_object('t', {alias}.{tr}::text, 'b', {base})"),
            LeafKind::Translated(key),
        ));
    }
    if !p.persisted || p.embedded_object {
        return Err(Unsupported("computed property"));
    }
    if p.collection {
        return Ok((size_sql(entity, alias, p, b)?, LeafKind::Size));
    }
    if !p.simple {
        let (fk, _) = reference(entity, alias, p)?;
        return Ok((
            format!("case when {fk} is null then null else true end"),
            LeafKind::Object,
        ));
    }
    if let Some(t) = object_type(&p.name) {
        let sql = flag_sql(entity, alias, t).ok_or(Unsupported("object types"))?;
        return Ok((sql, LeafKind::Bool));
    }
    match p.field_name.as_deref() {
        Some("created" | "lastUpdated") => {
            let c = column(entity, alias, p)?;
            Ok((
                format!(
                    "to_char(date_trunc('milliseconds', {}), 'YYYY-MM-DD\"T\"HH24:MI:SS.MS')",
                    c.sql
                ),
                LeafKind::Date,
            ))
        }
        Some(field) => Ok((text(field)?, LeafKind::Text)),
        None => Err(Unsupported("no field")),
    }
}

/// `JpaCriteriaQueryEngine#buildQueryFilter`: uid or code equal, or the name containing the
/// value ignoring case (`%` is not stripped here).
fn query_sql(q: &ListQuery<'_>, value: &str, b: &mut Builder) -> Result<String> {
    let col = |name: &str| -> Result<String> {
        let p = q
            .schema
            .property(name)
            .ok_or(Unsupported("query property"))?;
        let field = p.field_name.as_deref().ok_or(Unsupported("no field"))?;
        let m = q
            .entity
            .properties
            .get(field)
            .filter(|m| m.kind == "property" && !m.formula && m.column_table.is_none())
            .and_then(|m| m.column.as_deref())
            .ok_or(Unsupported("query column"))?;
        Ok(format!("e.{m}"))
    };
    let (uid, code, name) = (col("id")?, col("code")?, col("name")?);
    let lower = lower_safe(value).ok_or(Unsupported("locale-dependent lower case"))?;
    let v = b.bind(SqlParam::Text(value.to_string()));
    let pat = b.bind(SqlParam::Text(format!("%{lower}%")));
    Ok(format!(
        "({uid} = {v} or {code} = {v} or lower({name}) like {pat})"
    ))
}

/// A value embedded in SQL (uids, locales, translation keys): word characters only.
fn literal_safe(s: &str) -> Result<&str> {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        Ok(s)
    } else {
        Err(Unsupported("unusual literal"))
    }
}

/// `InternalHibernateGenericStoreImpl#getSharingPredicates` (`r%`).
fn sharing_sql(entity: &Entity, uid: &str, groups: &[String]) -> Result<String> {
    let col = entity
        .properties
        .get("sharing")
        .filter(|m| m.kind == "property")
        .and_then(|m| m.column.as_deref())
        .ok_or(Unsupported("no sharing column"))?;
    let s = format!("e.{col}");
    let uid = literal_safe(uid)?;
    let public = format!("jsonb_extract_path_text({s}, 'public')");
    let owner = format!("jsonb_extract_path_text({s}, 'owner')");
    let a = LIKE_READ_METADATA;
    let mut sql = format!(
        "({public} like '{a}' or {public} = 'null' or {public} is null or {owner} is null \
         or {owner} = 'null' or {owner} = '{uid}' \
         or (jsonb_has_user_id({s}, '{uid}') = true and jsonb_check_user_access({s}, '{uid}', '{a}') = true)"
    );
    if !groups.is_empty() {
        for g in groups {
            literal_safe(g)?;
        }
        let ids = format!("{{{}}}", groups.join(","));
        sql.push_str(&format!(
            " or (jsonb_has_user_group_ids({s}, '{ids}') = true and jsonb_check_user_groups_access({s}, '{a}', '{ids}') = true)"
        ));
    }
    sql.push(')');
    Ok(sql)
}

/// `Order`: property, ascending, ignore case.
struct Order<'a> {
    property: &'a str,
    asc: bool,
    ignore_case: bool,
}

/// `Order.parse`: `property[:direction]`, the first order of a property wins.
fn parse_orders(orders: &[String]) -> Vec<Order<'_>> {
    let mut seen: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    for o in orders {
        let parts = java_split(o, ':');
        if parts.is_empty() {
            // an all-colon string splits into nothing: skipped
            continue;
        }
        let direction = if parts.len() == 2 {
            parts[1].to_ascii_lowercase()
        } else {
            "asc".to_string()
        };
        let property = parts[0];
        if seen.contains(&property) {
            continue;
        }
        seen.push(property);
        let (asc, ignore_case) = match direction.as_str() {
            "iasc" => (true, true),
            "desc" => (false, false),
            "idesc" => (false, true),
            _ => (true, false),
        };
        out.push(Order {
            property,
            asc,
            ignore_case,
        });
    }
    out
}

fn can_be_translated(p: &Property) -> bool {
    p.translatable && p.translation_key.is_some()
}

/// The plain column of a property, looked up by its name (`root.get(name)`) or field name.
fn plain_column(entity: &Entity, field: &str) -> Result<String> {
    entity
        .properties
        .get(field)
        .filter(|m| m.kind == "property" && !m.formula && m.column_table.is_none())
        .and_then(|m| m.column.as_deref())
        .map(|c| format!("e.{c}"))
        .ok_or(Unsupported("order column"))
}

/// `JpaCriteriaQueryEngine#getOrderPredicate`.
fn order_sql(q: &ListQuery<'_>, o: &Order<'_>) -> Result<String> {
    let schema = q.schema;
    let p = schema
        .property(o.property)
        .ok_or(Unsupported("unknown order property"))?;
    let translated = |bp: &Property| -> Result<String> {
        let key = literal_safe(bp.translation_key.as_deref().unwrap_or(""))?;
        let tr = plain_column(q.entity, "translations")?;
        let base = plain_column(q.entity, &resolve_translation_base_property_name(&bp.name))?;
        let locale = literal_safe(q.db_locale)?;
        let v = format!("coalesce(jsonb_get_translated_value({tr}, '{key}', '{locale}'), {base})");
        Ok(if o.ignore_case {
            format!("lower({v})")
        } else {
            v
        })
    };
    let regular = |rp: &Property| -> Result<String> {
        let field = rp.field_name.as_deref().ok_or(Unsupported("no field"))?;
        let col = plain_column(q.entity, field)?;
        let text = matches!(rp.property_type.name(), "TEXT" | "EMAIL" | "USERNAME");
        Ok(if o.ignore_case && text {
            format!("lower({col})")
        } else {
            col
        })
    };
    let expr = if o.property.starts_with("display") {
        let base = resolve_translation_base_property_name(o.property);
        match schema.property(&base) {
            Some(bp) if can_be_translated(bp) => translated(bp)?,
            Some(bp) => regular(bp)?,
            None => regular(p)?,
        }
    } else if can_be_translated(p) {
        translated(p)?
    } else {
        regular(p)?
    };
    Ok(format!("{expr} {}", if o.asc { "asc" } else { "desc" }))
}

/// The plan of `queryService.query(query)` (and `count`, which uses its `where`).
pub fn plan(q: &ListQuery<'_>) -> Result<Plan> {
    let mut b = Builder::default();
    let (filters, memory) = split_plan(q, &mut b)?;
    let mut clauses = Vec::new();
    if let Some(filters) = filters {
        let junction = if q.any { " or " } else { " and " };
        clauses.push(if filters.is_empty() {
            // every predicate was skipped: an empty junction
            if q.any { "0=1" } else { "1=1" }.to_string()
        } else {
            format!("({})", filters.join(junction))
        });
    }
    if let Some((uid, groups)) = q.sharing_user
        && q.schema.shareable
    {
        clauses.push(sharing_sql(q.entity, uid, groups)?);
    }
    let where_sql = if clauses.is_empty() {
        "1=1".to_string()
    } else {
        clauses.join(" and ")
    };

    // Query#setDefaultOrder + DefaultQueryPlanner#autoFill: name (ignore case), then id
    let parsed = parse_orders(q.orders);
    let orders = if parsed.is_empty() {
        let mut d = Vec::new();
        if q.schema.property("name").is_some_and(|p| p.persisted) {
            d.push(Order {
                property: "name",
                asc: true,
                ignore_case: true,
            });
        }
        if q.schema.property("id").is_some_and(|p| p.persisted) {
            d.push(Order {
                property: "id",
                asc: true,
                ignore_case: false,
            });
        }
        d
    } else {
        parsed
    };
    // DefaultQueryPlanner#split: database ordering only if every property is simple and
    // persisted (or a display property)
    for o in &orders {
        let ok = q
            .schema
            .property(o.property)
            .is_some_and(|p| (p.persisted || p.name.starts_with("display")) && p.simple);
        if !ok {
            return Err(Unsupported("in-memory order"));
        }
    }
    let order_sql = orders
        .iter()
        .map(|o| order_sql(q, o))
        .collect::<Result<Vec<_>>>()?
        .join(", ");
    Ok(Plan {
        join_sql: b.join_sql,
        where_sql,
        order_sql,
        params: b.params,
        memory: memory.map(|tests| MemoryPlan {
            columns: b.columns,
            tests,
            any: q.any,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dhis_schema::{hibernate, registered};

    #[test]
    fn filters_split_like_java() {
        assert_eq!(split_filters("name:eq:a"), ["name:eq:a"]);
        assert_eq!(
            split_filters("name:eq:a,id:in:[x,y],code:!null"),
            ["name:eq:a", "id:in:[x,y]", "code:!null"]
        );
        assert_eq!(split_filters("name:like:a b,x"), ["name:like:a b"]);
        // measured with the pattern in jshell (JDK 17)
        assert_eq!(split_filters("a:in:[x,y,b:eq:1"), ["a:in:[x", "b:eq:1"]);
        assert_eq!(
            split_filters("id:abcdefghijklm:x,b:eq:2"),
            ["id:abcdefghij", "b:eq:2"]
        );
        assert_eq!(split_filters("x:eq:,y:ne:3"), ["x:eq", "y:ne:3"]);
        assert_eq!(split_filters(":eq:a,b.c:eq:[a]]"), ["b.c:eq:[a]"]);
        assert!(split_filters("").is_empty());
    }

    #[test]
    fn java_split_drops_trailing_empties() {
        assert_eq!(java_split("a:b::", ':'), ["a", "b"]);
        assert_eq!(java_split("a::b", ':'), ["a", "", "b"]);
        assert_eq!(java_split("", ','), [""]);
        assert!(java_split("::", ':').is_empty());
    }

    fn query<'a>(
        singular: &str,
        filters: &'a [String],
        orders: &'a [String],
        q: Option<&'a str>,
    ) -> ListQuery<'a> {
        let schema = registered::by_singular(singular).unwrap();
        ListQuery {
            schema,
            entity: hibernate::entity(&schema.klass).unwrap(),
            filters,
            query: q,
            orders,
            any: false,
            db_locale: "fr",
            sharing_user: None,
        }
    }

    #[test]
    fn plans_like_the_jpa_engine() {
        let f = vec!["value:gt:1.5".to_string(), "name:ilike:Corp".to_string()];
        let p = plan(&query("constant", &f, &[], Some("x"))).unwrap();
        assert_eq!(
            p.where_sql,
            "(e.value > $1 and lower(e.name) like $2 and (e.uid = $3 or e.code = $3 or lower(e.name) like $4))"
        );
        assert_eq!(
            p.order_sql,
            "lower(coalesce(jsonb_get_translated_value(e.translations, 'NAME', 'fr'), e.name)) asc, e.uid asc"
        );
        assert_eq!(
            p.params,
            [
                SqlParam::Double(1.5),
                SqlParam::Text("%corp%".into()),
                SqlParam::Text("x".into()),
                SqlParam::Text("%x%".into())
            ]
        );
        let o = vec!["code:idesc".to_string(), "code:asc".to_string()];
        let p = plan(&query("constant", &[], &o, None)).unwrap();
        // `code` is an IDENTIFIER: ignoring case only applies to TEXT, EMAIL and USERNAME
        assert_eq!(p.order_sql, "e.code desc");
        let o = vec![
            "shortName:idesc".to_string(),
            "displayDescription".to_string(),
        ];
        let p = plan(&query("constant", &[], &o, None)).unwrap();
        assert_eq!(
            p.order_sql,
            "lower(coalesce(jsonb_get_translated_value(e.translations, 'SHORT_NAME', 'fr'), e.shortname)) desc, \
             coalesce(jsonb_get_translated_value(e.translations, 'DESCRIPTION', 'fr'), e.description) asc"
        );
        let f = vec!["valueType:in:[NUMBER,TEXT]".to_string()];
        let p = plan(&query("dataElement", &f, &[], None)).unwrap();
        assert_eq!(p.where_sql, "(e.valuetype in ($1, $2))");
        for bad in ["valueType:eq:number", "value:like:1", "name:eq"] {
            let f = vec![bad.to_string()];
            assert!(plan(&query("dataElement", &f, &[], None)).is_err(), "{bad}");
        }
    }

    fn planned(singular: &str, filters: &[&str], any: bool) -> Result<Plan> {
        let f: Vec<String> = filters.iter().map(ToString::to_string).collect();
        let mut q = query(singular, &f, &[], None);
        q.any = any;
        plan(&q)
    }

    #[test]
    fn references_join_and_dates_cast() {
        let p = planned("dataElement", &["categoryCombo.name:like:x"], false).unwrap();
        assert_eq!(
            p.join_sql,
            " join categorycombo m1 on m1.categorycomboid = e.categorycomboid"
        );
        assert_eq!(p.where_sql, "(m1.name like $1)");
        assert!(p.memory.is_none());
        let p = planned(
            "dataElement",
            &["optionSet:null", "created:gt:2020-01"],
            false,
        )
        .unwrap();
        assert_eq!(
            p.where_sql,
            "(e.optionsetid is null and e.created > cast($1 as timestamp))"
        );
        assert_eq!(p.params, [SqlParam::Text("2020-01-01 00:00:00.000".into())]);
        for bad in [
            "created:gt:now",
            "created:gt:2020-02-30",
            "created:like:2020",
        ] {
            assert!(planned("constant", &[bad], false).is_err(), "{bad}");
        }
    }

    #[test]
    fn emptiness_of_json_values() {
        for (filter, ok) in [
            ("attributeValues:empty", true),
            ("attributeValues:!empty", true),
            ("translations:null", true),
            ("translations:empty", false),
            ("translations:!empty", false),
        ] {
            let planned = planned("dataElement", &[filter], false);
            assert_eq!(planned.is_ok(), ok, "{filter}");
        }
    }

    #[test]
    fn collections_by_size_and_id() {
        let p = planned("dataElement", &["legendSets:empty"], false).unwrap();
        assert!(p.where_sql.ends_with(" = 0)"), "{}", p.where_sql);
        let id = "legendSets.id:in:[a,b]";
        let p = planned("dataElement", &[id], false).unwrap();
        assert!(
            p.where_sql.contains("exists (select 1 from "),
            "{}",
            p.where_sql
        );
        assert!(p.memory.is_none());
        // no EXISTS with rootJunction=OR
        assert!(
            planned("dataElement", &[id], true)
                .unwrap()
                .memory
                .is_some()
        );
        assert!(planned("dataElement", &["legendSets.id:!in:[a]"], false).is_err());
    }

    #[test]
    fn splits_like_the_planner() {
        // AND: the database part stays there
        let f = ["displayName:like:x", "name:like:y"];
        let p = planned("constant", &f, false).unwrap();
        assert_eq!(p.where_sql, "(e.name like $1)");
        assert_eq!(p.memory.unwrap().tests.len(), 1);
        // OR: everything moves to memory
        let p = planned("constant", &f, true).unwrap();
        assert_eq!((p.where_sql.as_str(), p.params.len()), ("1=1", 0));
        assert_eq!(p.memory.unwrap().tests.len(), 2);
        // filters through different references are not joined
        let f = ["optionSet.name:!eq:x", "categoryCombo.name:!eq:x"];
        let p = planned("dataElement", &f, false).unwrap();
        assert_eq!(p.join_sql, "");
        assert_eq!(p.memory.unwrap().columns.len(), 2);
    }

    #[test]
    fn short_uid_tokens_are_skipped() {
        let p = planned("constant", &["id:token:abc"], false).unwrap();
        assert_eq!(p.where_sql, "1=1");
        let p = planned("constant", &["id:token:abc"], true).unwrap();
        assert_eq!(p.where_sql, "0=1");
        let p = planned("constant", &["identifiable:token:ab"], false).unwrap();
        assert!(
            p.where_sql.starts_with("((regexp_search(e.code, "),
            "{}",
            p.where_sql
        );
        assert!(p.where_sql.contains("'{NAME}', 'fr', "), "{}", p.where_sql);
    }

    #[test]
    fn in_memory_values() {
        use dhis_core_model::locale::Locale;
        let f = ["displayName:ilike:CORP", "Crp0Attr001:!eq:v"];
        let m = planned("dataElement", &f, false).unwrap().memory.unwrap();
        let fr = Locale::parse("fr").unwrap();
        let row = |name: &str, attribute: &str| {
            vec![
                Some(format!("[{{\"t\": null, \"b\": {name}}}]")),
                Some(format!("[{attribute}]")),
            ]
        };
        assert_eq!(m.matches(&row("\"A corpus\"", "null"), &fr), Some(true));
        assert_eq!(m.matches(&row("\"A corpus\"", "\"v\""), &fr), Some(false));
        assert_eq!(m.matches(&row("null", "null"), &fr), Some(false));
    }
}
