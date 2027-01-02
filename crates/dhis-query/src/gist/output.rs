//! `GistOutput`/`JsonStreamOutput` JSON as json-tree's `JsonBuilder` (1.15.0) writes it, and the
//! pager links of `DefaultGistService#pager`.
//!
//! json-tree differs from Jackson: it escapes only control characters, `"`, `\` and U+2028/9
//! (`\uXXXX` upper-case unless a short form exists), and leaves null members out. Doubles are
//! written with `Double.toString`.

use dhis_core_model::java::json::double_to_string;

use dhis_core_model::java::time::{SYSTEM_TZ, parse_local_date_time, zone_offset};

use super::plan::{ColumnType, JsonKind, ListPlan, OutputType, Slot};
use super::{Result, Unsupported};

/// A value of a fetched row.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Null,
    Text(String),
    Double(f64),
    Int(i64),
    Bool(bool),
    Map(Vec<(String, String)>),
    Array(Vec<Option<String>>),
    /// Pre-rendered JSON.
    Raw(String),
}

/// `GistPager`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pager {
    pub page: i32,
    pub page_size: i32,
    pub total: Option<i32>,
    pub prev_page: Option<String>,
    pub next_page: Option<String>,
}

impl Pager {
    /// `GistPager.getPageCount`: `ceil(total / (double) pageSize)`.
    pub fn page_count(&self) -> Option<i32> {
        self.total
            .map(|t| (f64::from(t) / f64::from(self.page_size)).ceil() as i32)
    }
}

/// How the list is wrapped (`GistObjectList.Output`).
#[derive(Debug, Clone)]
pub struct ListOutput<'a> {
    pub collection_name: &'a str,
    pub headless: bool,
    pub unwrap: bool,
}

/// `JsonAppender#appendEscaped`.
pub fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Fills the computed slots (`GistBuilder#transform`).
fn transform(plan: &ListPlan, row: &mut [Cell]) {
    for i in 0..plan.slots.len() {
        match &plan.slots[i] {
            Slot::Href {
                id_slot,
                prefix,
                suffix,
            } => {
                row[i] = match (id_slot, prefix) {
                    (Some(id), Some(prefix)) => match &row[*id] {
                        Cell::Text(id) => Cell::Text(format!("{prefix}{id}{suffix}")),
                        _ => Cell::Null,
                    },
                    _ => Cell::Null,
                };
            }
            Slot::Refs { entries } if !entries.is_empty() => {
                let map = entries
                    .iter()
                    .map(|e| {
                        // Java concatenates the id object (`null` prints as "null")
                        let id = match &row[e.id_slot] {
                            Cell::Text(t) => t.clone(),
                            _ => "null".to_string(),
                        };
                        (e.key.clone(), format!("{}{id}{}", e.prefix, e.suffix))
                    })
                    .collect();
                row[i] = Cell::Map(map);
            }
            _ => {}
        }
    }
}

/// Appends one value as the property adders do; `false` for a null (left out).
fn write_value(out: &mut String, ty: OutputType, cell: &Cell) -> Result<bool> {
    match (ty, cell) {
        (_, Cell::Null) => return Ok(false),
        (OutputType::String | OutputType::Date, Cell::Text(s)) => write_string(out, s),
        (OutputType::Double, Cell::Double(d)) => {
            let text = double_to_string(*d);
            // JsonBuilder.requiresString: NaN and infinities become JSON strings
            if d.is_finite() {
                out.push_str(&text);
            } else {
                out.push('"');
                out.push_str(&text);
                out.push('"');
            }
        }
        (OutputType::Integer, Cell::Int(i)) => out.push_str(&i.to_string()),
        (OutputType::Boolean, Cell::Bool(b)) => out.push_str(if *b { "true" } else { "false" }),
        (OutputType::StringArray, Cell::Array(items)) => {
            out.push('[');
            for (i, s) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                match s {
                    Some(s) => write_string(out, s),
                    None => out.push_str("null"),
                }
            }
            out.push(']');
        }
        (OutputType::RawArray, Cell::Array(items)) => {
            out.push('[');
            for (i, s) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(s.as_deref().ok_or(Unsupported("null array item"))?);
            }
            out.push(']');
        }
        // toIdObjects: an empty array is null (left out)
        (OutputType::IdObjects, Cell::Array(items)) if items.is_empty() => return Ok(false),
        (OutputType::IdObjects, Cell::Array(items)) => {
            out.push('[');
            for (i, s) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str("{\"id\":");
                write_string(out, s.as_deref().ok_or(Unsupported("null array item"))?);
                out.push('}');
            }
            out.push(']');
        }
        (OutputType::Raw, Cell::Raw(json)) => out.push_str(json),
        (OutputType::StringMap, Cell::Map(m)) => {
            out.push('{');
            for (i, (k, v)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('"');
                out.push_str(k);
                out.push_str("\":");
                write_string(out, v);
            }
            out.push('}');
        }
        _ => return Err(Unsupported("value of unexpected type")),
    }
    Ok(true)
}

/// `JsonStreamOutput`'s layout tree: members in order of first appearance, nested paths
/// grouped under their parent object (`a.x, b, a.y` writes `a` with `x` and `y`, then `b`).
enum Layout {
    Leaf {
        name: String,
        index: usize,
    },
    Object {
        name: String,
        members: Vec<Layout>,
    },
    /// `ArrayOfObjectsLayoutNode`: the array values of the members, transposed into objects.
    Array {
        name: String,
        members: Vec<(String, usize)>,
    },
}

fn layout(plan: &ListPlan) -> Result<Vec<Layout>> {
    let mut root: Vec<Layout> = Vec::new();
    for (index, prop) in plan.output.iter().enumerate() {
        let segs: Vec<&str> = prop.path.split('.').collect();
        if prop.aggregate && segs.len() > 1 {
            // `[parent].name`: kept apart from an object member of the same name
            let [parent, leaf] = segs[..] else {
                return Err(Unsupported("deeply nested collection field"));
            };
            let found = root.iter_mut().find_map(|m| match m {
                Layout::Array { name, members } if name == parent => Some(members),
                _ => None,
            });
            match found {
                Some(members) => members.push((leaf.to_string(), index)),
                None => root.push(Layout::Array {
                    name: parent.to_string(),
                    members: vec![(leaf.to_string(), index)],
                }),
            }
            continue;
        }
        let mut level = &mut root;
        for seg in &segs[..segs.len() - 1] {
            let pos = level.iter().position(|m| match m {
                Layout::Object { name, .. } | Layout::Leaf { name, .. } => name == seg,
                Layout::Array { .. } => false,
            });
            let pos = match pos {
                Some(p) => p,
                None => {
                    level.push(Layout::Object {
                        name: seg.to_string(),
                        members: Vec::new(),
                    });
                    level.len() - 1
                }
            };
            level = match &mut level[pos] {
                Layout::Object { members, .. } => members,
                // a property node cannot get members (IllegalArgumentException in Java)
                Layout::Leaf { .. } | Layout::Array { .. } => {
                    return Err(Unsupported("field and nested field clash"));
                }
            };
        }
        level.push(Layout::Leaf {
            name: segs[segs.len() - 1].to_string(),
            index,
        });
    }
    Ok(root)
}

fn write_object(out: &mut String, members: &[Layout], plan: &ListPlan, row: &[Cell]) -> Result<()> {
    out.push('{');
    let mut first = true;
    for m in members {
        let mut member = String::new();
        let written = match m {
            Layout::Leaf { name, index } => {
                member.push('"');
                member.push_str(name);
                member.push_str("\":");
                write_value(&mut member, plan.output[*index].ty, &row[*index])?
            }
            Layout::Object { name, members } => {
                member.push('"');
                member.push_str(name);
                member.push_str("\":");
                write_object(&mut member, members, plan, row)?;
                true
            }
            Layout::Array { name, members } => {
                member.push('"');
                member.push_str(name);
                member.push_str("\":");
                write_transposed(&mut member, members, plan, row)?;
                true
            }
        };
        if written {
            if !first {
                out.push(',');
            }
            first = false;
            out.push_str(&member);
        }
    }
    out.push('}');
    Ok(())
}

/// `ArrayOfObjectsLayoutNode#add`: the n-th object has the n-th value of each member; null values
/// are left out. No values at all is an empty array.
fn write_transposed(
    out: &mut String,
    members: &[(String, usize)],
    plan: &ListPlan,
    row: &[Cell],
) -> Result<()> {
    let mut columns: Vec<Option<&[Option<String>]>> = Vec::with_capacity(members.len());
    for (_, index) in members {
        columns.push(match &row[*index] {
            Cell::Null => None,
            // toIdObjects: an empty array is null
            Cell::Array(items) if items.is_empty() => None,
            Cell::Array(items) => Some(items),
            _ => return Err(Unsupported("value of unexpected type")),
        });
    }
    let len = columns.iter().flatten().map(|c| c.len()).max().unwrap_or(0);
    if len > 0 && columns.iter().any(Option::is_none) {
        // Java dereferences the missing array
        return Err(Unsupported("collection fields of different shape"));
    }
    out.push('[');
    for n in 0..len {
        if n > 0 {
            out.push(',');
        }
        out.push('{');
        let mut first = true;
        for ((name, index), column) in members.iter().zip(&columns) {
            let Some(Some(value)) = column.and_then(|c| c.get(n)) else {
                continue;
            };
            if !first {
                out.push(',');
            }
            first = false;
            write_string(out, name);
            out.push(':');
            if plan.output[*index].ty == OutputType::IdObjects {
                out.push_str("{\"id\":");
                write_string(out, value);
                out.push('}');
            } else {
                write_string(out, value);
            }
        }
        out.push('}');
    }
    out.push(']');
    Ok(())
}

/// Renders a single object (`GistOutput.toJson(GistObject.Output)`): `unwrap` writes the value of
/// a single property alone.
pub fn render_object(plan: &ListPlan, mut row: Vec<Cell>, unwrap: bool) -> Result<String> {
    if row.len() != plan.slots.len() {
        return Err(Unsupported("row width"));
    }
    if row.len() == 1 && row[0] == Cell::Null {
        return Err(Unsupported("null single-column row"));
    }
    transform(plan, &mut row);
    let mut out = String::new();
    if unwrap && plan.output.len() == 1 {
        let p = &plan.output[0];
        if p.aggregate && p.path.contains('.') {
            return Err(Unsupported("unwrapped collection field"));
        }
        if !write_value(&mut out, p.ty, &row[0])? {
            return Err(Unsupported("null value of unwrapped object"));
        }
    } else {
        write_object(&mut out, &layout(plan)?, plan, &row)?;
    }
    Ok(out)
}

/// Renders a list response (`GistOutput.toJson(GistObjectList.Output)`).
pub fn render_list(
    plan: &ListPlan,
    mut rows: Vec<Vec<Cell>>,
    pager: &Pager,
    wrap: &ListOutput<'_>,
) -> Result<String> {
    for row in rows.iter_mut() {
        if row.len() != plan.slots.len() {
            return Err(Unsupported("row width"));
        }
        // a query of one column yields the value itself as the row; a null row fails in Java
        if row.len() == 1 && row[0] == Cell::Null {
            return Err(Unsupported("null single-column row"));
        }
        transform(plan, row);
    }
    let unwrap = wrap.unwrap && plan.output.len() == 1;
    if unwrap && plan.output[0].path.contains('.') {
        return Err(Unsupported("unwrapped nested field"));
    }
    let layout = layout(plan)?;
    let mut elements = String::from("[");
    for (n, row) in rows.iter().enumerate() {
        if n > 0 {
            elements.push(',');
        }
        if unwrap {
            // each element is the value itself; a missing (null) member fails in Java
            if !write_value(&mut elements, plan.output[0].ty, &row[0])? {
                return Err(Unsupported("null value in unwrapped list"));
            }
            continue;
        }
        write_object(&mut elements, &layout, plan, row)?;
    }
    elements.push(']');
    if wrap.headless {
        return Ok(elements);
    }
    let mut out = String::from("{\"pager\":{");
    out.push_str(&format!(
        "\"page\":{},\"pageSize\":{}",
        pager.page, pager.page_size
    ));
    if let Some(t) = pager.total {
        out.push_str(&format!(",\"total\":{t}"));
    }
    if let Some(c) = pager.page_count() {
        out.push_str(&format!(",\"pageCount\":{c}"));
    }
    if let Some(p) = &pager.prev_page {
        out.push_str(",\"prevPage\":");
        write_string(&mut out, p);
    }
    if let Some(n) = &pager.next_page {
        out.push_str(",\"nextPage\":");
        write_string(&mut out, n);
    }
    out.push_str("},\"gist\":true,\"");
    out.push_str(wrap.collection_name);
    out.push_str("\":");
    out.push_str(&elements);
    out.push('}');
    Ok(out)
}

/// Renders rows as CSV (`GistOutput.toCsv`, `CsvBuilder`).
pub fn render_csv(plan: &ListPlan, mut rows: Vec<Vec<Cell>>, headless: bool) -> Result<String> {
    let mut out = String::new();
    if !headless {
        for (i, p) in plan.output.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            csv_text(&mut out, &p.path, i == 0);
        }
        out.push('\n');
    }
    for row in rows.iter_mut() {
        if row.len() != plan.slots.len() {
            return Err(Unsupported("row width"));
        }
        if row.len() == 1 && row[0] == Cell::Null {
            return Err(Unsupported("null single-column row"));
        }
        transform(plan, row);
        for (i, p) in plan.output.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            csv_value(&mut out, p.ty, &plan.slots[i], &row[i], i == 0)?;
        }
        out.push('\n');
    }
    Ok(out)
}

/// `CsvBuilder#writeCharSequence`: trimmed, quoted only when it has to be; an empty first column
/// is written as `""`.
fn csv_text(out: &mut String, s: &str, first: bool) {
    let s = s.trim_matches(|c| c <= ' ');
    if s.is_empty() {
        if first {
            out.push_str("\"\"");
        }
    } else if s.contains([',', '"', '\r', '\n']) {
        out.push('"');
        out.push_str(&s.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(s);
    }
}

/// `CsvBuilder#writeField`: of arrays and collections with several items only their number.
fn csv_value(
    out: &mut String,
    ty: OutputType,
    slot: &Slot,
    cell: &Cell,
    first: bool,
) -> Result<()> {
    let text = match (ty, cell) {
        (_, Cell::Null) => String::new(),
        (_, Cell::Array(items)) if items.is_empty() => String::new(),
        (_, Cell::Array(items)) if items.len() > 1 => format!("({} elements)", items.len()),
        (OutputType::StringArray, Cell::Array(items)) => items[0].clone().unwrap_or_default(),
        // `IdObject` prints its identity hash
        (_, Cell::Array(_)) => return Err(Unsupported("CSV of an object")),
        // toIso8601: with the offset of the server's zone
        (OutputType::Date, Cell::Text(s)) => parse_local_date_time(s, &SYSTEM_TZ)
            .and_then(|at| zone_offset(at, &SYSTEM_TZ))
            .map(|offset| format!("{s}{offset}"))
            .ok_or(Unsupported("date"))?,
        (OutputType::String, Cell::Text(s)) => s.clone(),
        (OutputType::Double, Cell::Double(d)) => double_to_string(*d),
        (OutputType::Integer, Cell::Int(i)) => i.to_string(),
        (OutputType::Boolean, Cell::Bool(b)) => b.to_string(),
        // Map#toString
        (OutputType::StringMap, Cell::Map(m)) => {
            let entries: Vec<String> = m.iter().map(|(k, v)| format!("{k}={v}")).collect();
            format!("{{{}}}", entries.join(", "))
        }
        (OutputType::Raw, Cell::Raw(json)) => csv_object(slot, json)?,
        _ => return Err(Unsupported("value of unexpected type")),
    };
    csv_text(out, &text, first);
    Ok(())
}

/// The members of an object of strings, in their order.
struct AttributeTexts(Vec<(String, String)>);

impl<'de> serde::Deserialize<'de> for AttributeTexts {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = AttributeTexts;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object of strings")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<AttributeTexts, A::Error> {
                let mut out = Vec::new();
                while let Some(member) = map.next_entry()? {
                    out.push(member);
                }
                Ok(AttributeTexts(out))
            }
        }
        d.deserialize_map(Visitor)
    }
}

/// What `toString` of a value gives that JSON writes as an object or array.
fn csv_object(slot: &Slot, json: &str) -> Result<String> {
    let unsupported = Unsupported("CSV of an object");
    match slot {
        // LazyAttributeValues#toObjectJson: `{"<id>":{"value":"<text>"}}`
        Slot::Sql(ColumnType::Json(JsonKind::AttributeValues)) => {
            let values: AttributeTexts = serde_json::from_str(json).map_err(|_| unsupported)?;
            let mut out = String::from("{");
            for (i, (id, text)) in values.0.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(&mut out, id);
                out.push_str(":{\"value\":");
                write_string(&mut out, text);
                out.push('}');
            }
            out.push('}');
            Ok(out)
        }
        Slot::Sql(ColumnType::Json(
            JsonKind::StringList | JsonKind::StringSet | JsonKind::Environments,
        )) => {
            let mut items: Vec<String> = serde_json::from_str(json).map_err(|_| unsupported)?;
            Ok(match items.len() {
                0 => String::new(),
                1 => items.remove(0),
                n => format!("({n} elements)"),
            })
        }
        Slot::Access { .. } => {
            let access: serde_json::Value = serde_json::from_str(json).map_err(|_| unsupported)?;
            if access.get("data").is_some() {
                return Err(unsupported);
            }
            let flag = |name: &str| access[name].as_bool().ok_or(unsupported);
            Ok(format!(
                "Access{{manage={}, write={}, read={}, update={}, delete={}, data=null}}",
                flag("manage")?,
                flag("write")?,
                flag("read")?,
                flag("update")?,
                flag("delete")?
            ))
        }
        _ => Err(unsupported),
    }
}

/// The request URL as `ContextUtils#getRequestURL` builds it (Tomcat's scheme, server name and
/// port, raw request URI and query), already split.
#[derive(Debug, Clone)]
pub struct RequestUrl<'a> {
    pub scheme: &'a str,
    pub host: &'a str,
    /// Omitted when it is the scheme's default.
    pub port: Option<u16>,
    pub path: &'a str,
    pub query: Option<&'a str>,
}

fn is_java_uri_host(host: &str) -> bool {
    // java.net.URI#parseServer: an IPv4 address or a hostname whose top label starts with a
    // letter; anything else makes the authority registry-based (no host), not reproduced here.
    let ipv4 = host.split('.').count() == 4
        && host.split('.').all(|p| {
            !p.is_empty()
                && p.len() <= 3
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u16>().is_ok_and(|n| n <= 255)
        });
    if ipv4 {
        return true;
    }
    let h = host.strip_suffix('.').unwrap_or(host);
    let labels: Vec<&str> = h.split('.').collect();
    let label_ok = |l: &str| {
        let b = l.as_bytes();
        !b.is_empty()
            && b[0].is_ascii_alphanumeric()
            && b[b.len() - 1].is_ascii_alphanumeric()
            && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
    };
    labels.iter().all(|l| label_ok(l))
        && labels
            .last()
            .is_some_and(|l| l.as_bytes()[0].is_ascii_alphabetic())
}

/// Characters `java.net.URI` accepts unescaped in a path (`extra` adds the query-only ones).
fn is_java_uri_text(s: &str, extra: &[u8]) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'%' {
            if i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() {
                i += 3;
                continue;
            }
            return false;
        }
        let ok = c.is_ascii_alphanumeric()
            || b"-_.!~*'()".contains(&c)
            || b";:@&=+$,/".contains(&c)
            || extra.contains(&c);
        if !ok {
            return false;
        }
        i += 1;
    }
    true
}

/// `UriComponentsBuilder.fromUri(URI.create(requestURL)).replaceQueryParam("page", page)
/// .build().toString()`.
pub fn page_link(url: &RequestUrl<'_>, page: i32) -> Result<String> {
    if !is_java_uri_host(url.host) {
        return Err(Unsupported("request host"));
    }
    if !is_java_uri_text(url.path, b"") {
        return Err(Unsupported("request path characters"));
    }
    if let Some(q) = url.query
        && !is_java_uri_text(q, b"?[]")
    {
        return Err(Unsupported("request query characters"));
    }
    let mut out = format!("{}://{}", url.scheme, url.host);
    if let Some(p) = url.port {
        out.push_str(&format!(":{p}"));
    }
    // FullPathComponentBuilder: "//" collapses to "/"
    let mut path = url.path.to_string();
    while let Some(i) = path.find("//") {
        path.remove(i);
    }
    out.push_str(&path);
    // QUERY_PARAM_PATTERN "([^&=]+)(=?)([^&]+)?" into a LinkedMultiValueMap (grouped by name in
    // first-seen order); `page` is then replaced by one value at the end.
    let mut params: Vec<(String, Vec<Option<String>>)> = Vec::new();
    if let Some(q) = url.query.filter(|q| !q.is_empty()) {
        let b = q.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'&' || b[i] == b'=' {
                i += 1;
                continue;
            }
            let start = i;
            while i < b.len() && b[i] != b'&' && b[i] != b'=' {
                i += 1;
            }
            let name = &q[start..i];
            let mut eq = false;
            if i < b.len() && b[i] == b'=' {
                eq = true;
                i += 1;
            }
            let vstart = i;
            while i < b.len() && b[i] != b'&' {
                i += 1;
            }
            let value = if i > vstart {
                Some(q[vstart..i].to_string())
            } else if eq {
                Some(String::new())
            } else {
                None
            };
            match params.iter_mut().find(|(n, _)| n == name) {
                Some((_, vs)) => vs.push(value),
                None => params.push((name.to_string(), vec![value])),
            }
        }
    }
    params.retain(|(n, _)| n != "page");
    params.push(("page".into(), vec![Some(page.to_string())]));
    let mut query = String::new();
    for (name, values) in &params {
        for v in values {
            if !query.is_empty() {
                query.push('&');
            }
            query.push_str(name);
            if let Some(v) = v {
                query.push('=');
                query.push_str(v);
            }
        }
    }
    out.push('?');
    out.push_str(&query);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_tree_escaping() {
        let mut s = String::new();
        write_string(&mut s, "a\"b\\c\n\u{1}\u{7f}<&>é\u{2028}/");
        assert_eq!(s, "\"a\\\"b\\\\c\\n\\u0001\u{7f}<&>é\\u2028/\"");
    }

    /// json-tree's own output (`tools/gen-json-tree-fixtures.sh`, server image): bits, the
    /// `TextBuilder` form, the streamed form.
    #[test]
    fn doubles_like_json_tree() {
        let fixtures = include_str!("../../tests/fixtures/json-tree-doubles.tsv");
        let mut n = 0;
        for line in fixtures.lines() {
            let mut cols = line.split('\t');
            let bits: i64 = cols.next().unwrap().parse().unwrap();
            let v = f64::from_bits(bits as u64);
            let (tb, streamed) = (cols.next().unwrap(), cols.next().unwrap());
            // NaN/Infinity are quoted by json-tree; Gist never sees them from PostgreSQL doubles
            // without them being stored, and both forms agree on the text.
            let tb = tb.trim_matches('"');
            let streamed = streamed.trim_matches('"');
            assert_eq!(tb, streamed, "both forms {v:e}");
            assert_eq!(double_to_string(v), streamed, "streamed {v:e}");
            n += 1;
        }
        assert_eq!(n, 441);
    }

    #[test]
    fn page_links_like_spring() {
        let u = |q: &'static str| RequestUrl {
            scheme: "http",
            host: "localhost",
            port: Some(8081),
            path: "/api/constants/gist",
            query: Some(q),
        };
        assert_eq!(
            page_link(&u("pageSize=2&page=2&fields=id&x=a%20b&page=7"), 3).unwrap(),
            "http://localhost:8081/api/constants/gist?pageSize=2&fields=id&x=a%20b&page=3"
        );
        assert_eq!(
            page_link(&u("pageSize=1&fields=id&x=&&y=1&x=2"), 2).unwrap(),
            "http://localhost:8081/api/constants/gist?pageSize=1&fields=id&x=&x=2&y=1&page=2"
        );
        assert_eq!(
            page_link(&u("fields=id&x"), 2).unwrap(),
            "http://localhost:8081/api/constants/gist?fields=id&x&page=2"
        );
        assert_eq!(
            page_link(&u("filter=id:in:[a,b]"), 2).unwrap(),
            "http://localhost:8081/api/constants/gist?filter=id:in:[a,b]&page=2"
        );
        assert!(page_link(&u("x=a|b"), 2).is_err());
        assert!(page_link(&u("x=%zz"), 2).is_err());
        let no_query = RequestUrl {
            scheme: "http",
            host: "foo",
            port: None,
            path: "/api/constants",
            query: None,
        };
        assert_eq!(
            page_link(&no_query, 2).unwrap(),
            "http://foo/api/constants?page=2"
        );
        assert!(
            page_link(
                &RequestUrl {
                    host: "my_host",
                    ..no_query.clone()
                },
                2
            )
            .is_err()
        );
    }
}
