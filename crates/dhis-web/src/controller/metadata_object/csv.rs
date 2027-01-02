//! `AbstractFullReadOnlyController#getObjectListCsv`: lists as the Jackson CSV mapper writes them.
//! Only simple properties and collections of objects become columns, other fields are left out.

use dhis_schema::PropertyType;
use dhis_schema::registered::RegisteredSchema;
use serde_json::value::RawValue;

use super::NotPorted;

/// The parameters of the handler.
pub(crate) struct Format {
    pub separator: char,
    pub array_separator: String,
    pub skip_header: bool,
}

struct Column {
    /// The member of the rendered object.
    key: String,
    header: String,
    references: bool,
}

pub(crate) struct Csv {
    format: Format,
    columns: Vec<Column>,
}

impl Csv {
    /// `setupSchemaAndProperties`.
    pub(crate) fn plan(
        schema: &RegisteredSchema,
        fields: &str,
        format: Format,
    ) -> Result<Csv, NotPorted> {
        // NotFoundException
        if !schema.metadata {
            return Err(NotPorted("not a metadata type"));
        }
        let mut columns: Vec<Column> = Vec::new();
        for field in top_level(fields)? {
            // nested fields have no column
            if field.contains(['[', '.', '(']) {
                if field.contains(['~', '|', ':', '!', '*']) || field.contains("[]") {
                    return Err(NotPorted("CSV fields"));
                }
                continue;
            }
            if field.is_empty() || !field.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return Err(NotPorted("CSV fields"));
            }
            let Some(p) = schema.property(field) else {
                // the value of an attribute
                if field.len() == 11 {
                    return Err(NotPorted("attribute in CSV"));
                }
                continue;
            };
            // the getter gives another value than JSON has
            if !p.readable || p.name == "evaluationTime" {
                return Err(NotPorted("CSV of this property"));
            }
            let references = p.collection && p.item_property_type == Some(PropertyType::Reference);
            if !references && !p.simple {
                continue;
            }
            if p.collection && !references {
                return Err(NotPorted("collection of values in CSV"));
            }
            if columns.iter().any(|c| c.key == p.key()) {
                return Err(NotPorted("repeated CSV column"));
            }
            columns.push(Column {
                key: p.key().to_string(),
                header: if references { p.key() } else { &p.name }.to_string(),
                references,
            });
        }
        if columns.is_empty() {
            return Err(NotPorted("no CSV columns"));
        }
        Ok(Csv { format, columns })
    }

    /// The fields to render, for [`Csv::write`].
    pub(crate) fn fields(&self) -> String {
        let fields: Vec<String> = self
            .columns
            .iter()
            .map(|c| format!("{}{}", c.key, if c.references { "[id]" } else { "" }))
            .collect();
        fields.join(",")
    }

    /// The rows from the JSON of the objects.
    pub(crate) fn write(&self, objects: &[String]) -> Result<String, NotPorted> {
        let bad = |_| NotPorted("CSV value");
        let separator = self.format.separator;
        let mut out = String::new();
        // the mapper writes the header with the first row
        if !self.format.skip_header && !objects.is_empty() {
            for (i, c) in self.columns.iter().enumerate() {
                if i > 0 {
                    out.push(separator);
                }
                self.text(&mut out, &c.header);
            }
            out.push('\n');
        }
        for object in objects {
            let members: std::collections::HashMap<String, &RawValue> =
                serde_json::from_str(object).map_err(bad)?;
            for (i, c) in self.columns.iter().enumerate() {
                if i > 0 {
                    out.push(separator);
                }
                // the links are only set for JSON
                let Some(value) = members.get(&c.key).filter(|_| c.key != "href") else {
                    continue;
                };
                let value = value.get();
                // only determined for JSON
                if c.key == "trigramIndexed" {
                    out.push_str("false");
                    continue;
                }
                if c.references {
                    #[derive(serde::Deserialize)]
                    struct Reference {
                        id: String,
                    }
                    let items: Vec<Reference> = serde_json::from_str(value).map_err(bad)?;
                    let ids: Vec<String> = items.into_iter().map(|r| r.id).collect();
                    self.text(&mut out, &ids.join(&self.format.array_separator));
                } else if value.starts_with('"') {
                    let value: String = serde_json::from_str(value).map_err(bad)?;
                    self.text(&mut out, &value);
                } else if value.starts_with(['{', '[']) {
                    return Err(NotPorted("CSV value"));
                } else if value != "null" {
                    out.push_str(value);
                }
            }
            out.push('\n');
        }
        Ok(out)
    }

    /// `CsvEncoder#_mayNeedQuotes`: long texts are not examined, and every character up to the
    /// separator counts as unsafe, and a backslash.
    fn text(&self, out: &mut String, s: &str) {
        let highest_unsafe = self.format.separator.max('"');
        if s.encode_utf16().count() > 24 || s.chars().any(|c| c <= highest_unsafe || c == '\\') {
            out.push('"');
            out.push_str(&s.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(s);
        }
    }
}

/// The fields split at the commas outside brackets.
fn top_level(fields: &str) -> Result<Vec<&str>, NotPorted> {
    let (mut out, mut depth, mut from) = (Vec::new(), 0i32, 0);
    for (i, c) in fields.char_indices() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(&fields[from..i]);
                from = i + 1;
            }
            _ => {}
        }
        if depth < 0 {
            return Err(NotPorted("CSV fields"));
        }
    }
    if depth != 0 {
        return Err(NotPorted("CSV fields"));
    }
    out.push(&fields[from..]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lists(fields: &str, separator: char, objects: &[&str]) -> Result<String, NotPorted> {
        let schema = dhis_schema::registered::by_singular("dataElementGroup").unwrap();
        let format = Format {
            separator,
            array_separator: ";".into(),
            skip_header: false,
        };
        let objects: Vec<String> = objects.iter().map(|o| (*o).to_string()).collect();
        Csv::plan(schema, fields, format)?.write(&objects)
    }

    #[test]
    fn quotes_like_jackson() {
        let object = r#"{"id":"Crp0DEGr001","name":"a b","code":"\\d","dataElements":[{"id":"A"},{"id":"B"}]}"#;
        assert_eq!(
            lists("id,name,code,nope,user[id],dataElements", ',', &[object]).unwrap(),
            "id,name,code,dataElements\nCrp0DEGr001,\"a b\",\"\\d\",A;B\n"
        );
        // everything up to the separator is quoted
        assert_eq!(
            lists("id,code", ';', &[r#"{"id":"A1"}"#]).unwrap(),
            "id;code\n\"A1\";\n"
        );
        assert_eq!(lists("id", ',', &[]).unwrap(), "");
        assert!(lists("*", ',', &[]).is_err());
    }
}
