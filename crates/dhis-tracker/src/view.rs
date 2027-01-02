//! The JSON of the exports (`webapi.controller.tracker.view`), filtered while it is written
//! (`FieldsPropertyFilter`).

use dhis_core_model::java::json;

use crate::fields::Fields;

#[derive(Debug, Clone)]
pub enum View {
    /// JSON without fields to choose from.
    Json(String),
    Object(Vec<(&'static str, View)>),
    List(Vec<View>),
}

impl View {
    pub fn text(text: &str) -> View {
        View::Json(json::string_literal(text))
    }

    pub fn flag(flag: bool) -> View {
        View::Json(flag.to_string())
    }

    pub fn to_json(&self, fields: &Fields) -> String {
        let mut out = String::new();
        self.write(fields, &mut out);
        out
    }

    fn write(&self, fields: &Fields, out: &mut String) {
        match self {
            View::Json(json) => out.push_str(json),
            View::Object(members) => {
                out.push('{');
                let written = members.iter().filter(|(name, _)| fields.has(name));
                for (i, (name, value)) in written.enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    json::write_string(out, name);
                    out.push(':');
                    value.write(&fields.of(name), out);
                }
                out.push('}');
            }
            View::List(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write(fields, out);
                }
                out.push(']');
            }
        }
    }
}

/// The members that are there: null ones are not written.
pub fn object<const N: usize>(members: [(&'static str, Option<View>); N]) -> View {
    View::Object(
        members
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_apply_to_the_objects_of_a_list() {
        let item = object([
            ("a", Some(View::text("x\"y"))),
            ("b", None),
            ("c", Some(View::flag(true))),
        ]);
        let view = object([("list", Some(View::List(vec![item.clone(), item])))]);
        let json = |fields| view.to_json(&Fields::parse(fields).unwrap());
        assert_eq!(json("list[c]"), r#"{"list":[{"c":true},{"c":true}]}"#);
        assert_eq!(
            json("*,list[!c]"),
            r#"{"list":[{"a":"x\"y"},{"a":"x\"y"}]}"#
        );
        assert_eq!(json("list[z]"), r#"{"list":[{},{}]}"#);
        assert_eq!(json("z"), "{}");
    }
}
