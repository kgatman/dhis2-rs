//! `Attribute.ObjectType`: the types an attribute applies to are stored as a JSON array of
//! constant names; the API also shows one boolean per constant (`dataElementAttribute`, ...).

use dhis_schema::hibernate::Entity;

pub const ATTRIBUTE: &str = "org.hisp.dhis.attribute.Attribute";

/// The constants, in declaration order (the iteration order of an `EnumSet`).
pub const OBJECT_TYPES: &[&str] = &[
    "DATA_ELEMENT",
    "DATA_ELEMENT_GROUP",
    "INDICATOR",
    "INDICATOR_GROUP",
    "DATA_SET",
    "ORGANISATION_UNIT",
    "ORGANISATION_UNIT_GROUP",
    "ORGANISATION_UNIT_GROUP_SET",
    "USER",
    "USER_GROUP",
    "PROGRAM",
    "PROGRAM_STAGE",
    "TRACKED_ENTITY_TYPE",
    "TRACKED_ENTITY_ATTRIBUTE",
    "CATEGORY_OPTION",
    "CATEGORY_OPTION_GROUP",
    "DOCUMENT",
    "OPTION",
    "OPTION_SET",
    "CONSTANT",
    "LEGEND_SET",
    "PROGRAM_INDICATOR",
    "SQL_VIEW",
    "SECTION",
    "CATEGORY_OPTION_COMBO",
    "CATEGORY_OPTION_GROUP_SET",
    "DATA_ELEMENT_GROUP_SET",
    "VALIDATION_RULE",
    "VALIDATION_RULE_GROUP",
    "CATEGORY",
    "VISUALIZATION",
    "MAP",
    "EVENT_REPORT",
    "EVENT_CHART",
    "RELATIONSHIP_TYPE",
];

/// The constant behind a property (`ObjectType#getPropertyName`).
pub fn object_type(property: &str) -> Option<&'static str> {
    OBJECT_TYPES
        .iter()
        .copied()
        .find(|t| property_name(t) == property)
}

/// `UPPER_UNDERSCORE` to `lowerCamel`, and `Attribute`.
fn property_name(constant: &str) -> String {
    let mut out = String::new();
    for (i, word) in constant.split('_').enumerate() {
        let (first, rest) = word.split_at(1);
        out.push_str(&if i == 0 {
            first.to_ascii_lowercase()
        } else {
            first.to_string()
        });
        out.push_str(&rest.to_ascii_lowercase());
    }
    out + "Attribute"
}

/// The column of `Attribute#objectTypes`.
pub fn object_types_column(entity: &Entity) -> Option<&str> {
    entity
        .properties
        .get("objectTypes")
        .filter(|m| m.hibernate_type.as_deref() == Some("jbSet"))
        .and_then(|m| m.column.as_deref())
}

/// Whether the object types of the row `alias` include `constant`.
pub fn flag_sql(entity: &Entity, alias: &str, constant: &str) -> Option<String> {
    let column = object_types_column(entity)?;
    Some(format!("{alias}.{column} @> '[\"{constant}\"]'::jsonb"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_flag_of_the_schema() {
        let schema = dhis_schema::registered::by_klass(ATTRIBUTE).unwrap();
        let flags: Vec<_> = schema
            .properties
            .iter()
            .filter(|p| p.name.ends_with("Attribute"))
            .collect();
        assert_eq!(flags.len(), OBJECT_TYPES.len());
        assert!(flags.iter().all(|p| object_type(&p.name).is_some()));
        assert_eq!(
            object_type("trackedEntityAttributeAttribute"),
            Some("TRACKED_ENTITY_ATTRIBUTE")
        );
        assert_eq!(object_type("mandatory"), None);
    }
}
