//! `FieldFilterService#applyTransformers`: the field transformers of the `fields=` language
//! (`~rename(x)`, `~size`, `~isEmpty`, `~isNotEmpty`, `~pluck(x)`, `~keyBy(x)`), applied to the
//! filtered JSON tree.
//!
//! Observable rules kept from Java:
//! - every transformer of a field gets the field's original value, not the previous one's result,
//!   and `rename` runs last;
//! - `rename` moves the member to the end (or into the place of a member that has the new name);
//! - fields are visited in the order of a `HashMap<PropertyPath, _>` of all included paths. That
//!   decides the order of renamed members, and whether a field beneath a renamed one is found.

use serde_json::Value;

use super::{Node, Unsupported};
use crate::fields::FieldPathTransformer;
use crate::property_path::PropertyPath;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Transformer {
    Size,
    IsEmpty,
    IsNotEmpty,
    Pluck(String),
    KeyBy(String),
    Rename(String),
}

impl Transformer {
    /// `None` for a name Java does not know (ignored).
    fn of(t: &FieldPathTransformer) -> Result<Option<Self>, Unsupported> {
        let field = || t.parameters.first().cloned().unwrap_or_else(|| "id".into());
        Ok(Some(match t.name.to_ascii_lowercase().as_str() {
            "size" => Self::Size,
            "isempty" => Self::IsEmpty,
            "isnotempty" => Self::IsNotEmpty,
            "pluck" => Self::Pluck(field()),
            "keyby" => Self::KeyBy(field()),
            // without a name: IndexOutOfBoundsException if the field is present
            "rename" => Self::Rename(
                t.parameters
                    .first()
                    .cloned()
                    .ok_or(Unsupported::Transformers)?,
            ),
            _ => return Ok(None),
        }))
    }
}

/// The transformers of a field selection, in the order Java visits the fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Transforms(Vec<(Vec<String>, Vec<Transformer>)>);

/// `Text#hashCode` (json-tree): of at most 9 characters, evenly spaced.
fn text_hash(s: &str) -> i32 {
    let units: Vec<u16> = s.encode_utf16().collect();
    let add = |h: i32, c: u16| h.wrapping_mul(31).wrapping_add(i32::from(c));
    match units.len() {
        0 => 0,
        1..=9 => units.iter().fold(1, |h, c| add(h, *c)),
        n => (0..9).fold(1, |h, i| add(h, units[(i * (n - 1)) >> 3])),
    }
}

/// `PropertyPath#hashCode`.
fn path_hash(path: &PropertyPath) -> i32 {
    path.segments()
        .iter()
        .fold(1i32, |h, s| h.wrapping_mul(31).wrapping_add(text_hash(s)))
}

impl Transforms {
    /// `getTransformers`, for all `count` included paths, of which `fields` have transformers.
    pub(super) fn new<'a>(
        count: usize,
        fields: impl Iterator<Item = (&'a PropertyPath, &'a [FieldPathTransformer])>,
    ) -> Result<Self, Unsupported> {
        // `new HashMap<>()` after `count` puts
        let mut capacity = 16usize;
        while count > capacity * 3 / 4 {
            capacity *= 2;
        }
        let mut out: Vec<(u32, Vec<String>, Vec<Transformer>)> = Vec::new();
        for (path, transformers) in fields {
            let mut ts = Vec::new();
            for t in transformers {
                ts.extend(Transformer::of(t)?);
            }
            if ts.is_empty() {
                continue;
            }
            ts.sort_by_key(|t| matches!(t, Transformer::Rename(_)));
            let h = path_hash(path) as u32;
            let bucket = (h ^ (h >> 16)) & (capacity - 1) as u32;
            out.push((bucket, path.segments().to_vec(), ts));
        }
        out.sort_by_key(|(b, _, _)| *b);
        // Within a bucket the order is that of the insertions, which come from another HashMap
        if out.windows(2).any(|w| w[0].0 == w[1].0) {
            return Err(Unsupported::Transformers);
        }
        Ok(Self(out.into_iter().map(|(_, p, t)| (p, t)).collect()))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Applies the transformers to one object.
    pub fn apply(&self, root: &mut Node) {
        for (path, transformers) in &self.0 {
            apply_at(root, path, transformers);
        }
    }
}

fn members(node: &mut Node) -> Option<&mut Vec<(String, Node)>> {
    match node {
        Node::Bean { props, .. } | Node::Map(props) => Some(props),
        _ => None,
    }
}

fn get<'n>(node: &'n Node, name: &str) -> Option<&'n Node> {
    match node {
        Node::Bean { props, .. } | Node::Map(props) => {
            props.iter().find(|(k, _)| k == name).map(|(_, v)| v)
        }
        _ => None,
    }
}

/// `ObjectNode#set`: a member that exists keeps its place.
fn set(props: &mut Vec<(String, Node)>, name: &str, value: Node) {
    match props.iter_mut().find(|(k, _)| k == name) {
        Some((_, v)) => *v = value,
        None => props.push((name.to_string(), value)),
    }
}

fn apply_at(parent: &mut Node, path: &[String], transformers: &[Transformer]) {
    let Some((name, rest)) = path.split_first() else {
        return;
    };
    let Some(props) = members(parent) else { return };
    let Some((_, target)) = props.iter_mut().find(|(k, _)| k == name) else {
        return;
    };
    if !rest.is_empty() {
        match target {
            Node::Array(items) => items
                .iter_mut()
                .for_each(|i| apply_at(i, rest, transformers)),
            other => apply_at(other, rest, transformers),
        }
        return;
    }
    if matches!(target, Node::Scalar(Value::Null)) {
        return;
    }
    let value = target.clone();
    for t in transformers {
        if let Transformer::Rename(to) = t {
            // a second rename finds nothing to remove and writes null
            let old = props
                .iter()
                .position(|(k, _)| k == name)
                .map_or(Node::Scalar(Value::Null), |i| props.remove(i).1);
            set(props, to, old);
        } else if let Some(new) = transformed(t, &value) {
            set(props, name, new);
        }
    }
}

/// The new value, `None` when the transformer leaves this type of value alone.
fn transformed(t: &Transformer, value: &Node) -> Option<Node> {
    if let (Transformer::Size, Node::Scalar(Value::String(s))) = (t, value) {
        return Some(Node::Scalar(s.encode_utf16().count().into()));
    }
    let Node::Array(items) = value else {
        return None;
    };
    Some(match t {
        Transformer::Size => Node::Scalar(items.len().into()),
        Transformer::IsEmpty => Node::Scalar(items.is_empty().into()),
        Transformer::IsNotEmpty => Node::Scalar((!items.is_empty()).into()),
        Transformer::Pluck(field) => Node::Array(
            items
                .iter()
                .map(|i| get(i, field).unwrap_or(i).clone())
                .collect(),
        ),
        Transformer::KeyBy(field) => Node::Map(key_by(items, field)),
        Transformer::Rename(_) => return None,
    })
}

/// Items without the field, or with a blank value, are left out; items with the same value are
/// collected in an array.
fn key_by(items: &[Node], field: &str) -> Vec<(String, Node)> {
    let mut out: Vec<(String, Node)> = Vec::new();
    for item in items {
        let Some(key) = get(item, field).map(as_text) else {
            continue;
        };
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some((_, Node::Array(same))) => same.push(item.clone()),
            Some((_, first)) => *first = Node::Array(vec![first.clone(), item.clone()]),
            None if key.chars().all(char::is_whitespace) => {}
            None => out.push((key, item.clone())),
        }
    }
    out
}

/// `JsonNode#asText`: empty for objects and arrays.
fn as_text(node: &Node) -> String {
    match node {
        Node::Scalar(Value::String(s)) => s.clone(),
        Node::Scalar(v) => dhis_core_model::java::json::to_string(v),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn node(v: &Value) -> Node {
        match v {
            Value::Object(m) => Node::Map(m.iter().map(|(k, v)| (k.clone(), node(v))).collect()),
            Value::Array(a) => Node::Array(a.iter().map(node).collect()),
            v => Node::Scalar(v.clone()),
        }
    }

    fn run(fields: &str, v: &Value) -> String {
        let paths = crate::fields::parse(fields).unwrap();
        let t = Transforms::new(
            paths.len(),
            paths.iter().map(|p| (&p.path, p.transformers.as_slice())),
        )
        .unwrap();
        let mut n = node(v);
        t.apply(&mut n);
        n.to_json_string()
    }

    #[test]
    fn hashes_as_java() {
        // jshell with json-tree 1.9.5: Text.of(s).hashCode()
        for (text, hash) in [
            ("a", 128),
            ("abcdefghi", 198_666_628),
            ("abcdefghijklmnop", 1_146_323_336),
            ("teiSearchOrganisationUnits", -332_445_352),
        ] {
            assert_eq!(text_hash(text), hash, "{text}");
        }
        // jshell: PropertyPath.of(s).hashCode()
        for (path, hash) in [
            ("id", 4347),
            ("name", 4_297_259),
            ("legendSets", 2_016_877_138),
            ("legendSets.name", -1_897_020_934),
            ("a.b.c", 156_928),
            ("userRoles.displayName", -196_655_737),
        ] {
            let mut p: Option<PropertyPath> = None;
            for s in path.split('.') {
                p = Some(PropertyPath::concat_opt(p.as_ref(), s).unwrap());
            }
            assert_eq!(path_hash(&p.unwrap()), hash, "{path}");
        }
    }

    #[test]
    fn values() {
        let v = json!({"a": [{"id": "x", "n": 1}, {"id": "y"}, {"id": "x"}]});
        assert_eq!(run("a~size", &v), r#"{"a":3}"#);
        assert_eq!(run("a~SIZE", &v), r#"{"a":3}"#);
        assert_eq!(run("a~isEmpty", &v), r#"{"a":false}"#);
        assert_eq!(run("a~isNotEmpty", &v), r#"{"a":true}"#);
        assert_eq!(run("a~pluck", &v), r#"{"a":["x","y","x"]}"#);
        assert_eq!(run("a~pluck(n)", &v), r#"{"a":[1,{"id":"y"},{"id":"x"}]}"#);
        assert_eq!(
            run("a~keyBy", &v),
            r#"{"a":{"x":[{"id":"x","n":1},{"id":"x"}],"y":{"id":"y"}}}"#
        );
        assert_eq!(run("a~keyBy(n)", &v), r#"{"a":{"1":{"id":"x","n":1}}}"#);
        assert_eq!(run("a~nope", &v), v.to_string());
        assert_eq!(run("s~size", &json!({"s": "a😀"})), r#"{"s":3}"#);
    }

    #[test]
    fn raw_values_are_only_renamed() {
        let paths = crate::fields::parse("a~size~rename(b)").unwrap();
        let t = Transforms::new(
            1,
            std::iter::once((&paths[0].path, &*paths[0].transformers)),
        );
        let mut n = Node::Map(vec![("a".into(), Node::Raw("[1]".into()))]);
        t.unwrap().apply(&mut n);
        assert_eq!(n.to_json_string(), r#"{"b":[1]}"#);
    }

    #[test]
    fn chains_and_renames() {
        let v = json!({"a": [1, 2], "b": "x"});
        // each gets the original value; rename runs last
        assert_eq!(
            run("a~rename(c)~size~isEmpty", &v),
            r#"{"b":"x","c":false}"#
        );
        assert_eq!(run("a~rename(b)", &v), r#"{"b":[1,2]}"#);
        assert_eq!(
            run("a~rename(c)~rename(d)", &v),
            r#"{"b":"x","c":[1,2],"d":null}"#
        );
    }
}
