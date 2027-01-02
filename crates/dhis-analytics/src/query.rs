//! The SQL of aggregate queries (`JdbcAnalyticsManager`, `DefaultQueryPlanner`).
//!
//! Java splits a request by organisation unit level, period type and aggregation, and then
//! further for speed. The first split is a `union all` here.

use std::fmt::Write;

/// The values of a column of the analytics table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub values: Vec<String>,
}

/// A dimension (or filter), by the columns its items are in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dimension {
    pub columns: Vec<Column>,
    pub filter: bool,
}

impl Dimension {
    /// Items with the column of each, grouped by column in the order of first use.
    pub fn of<'a>(filter: bool, items: impl IntoIterator<Item = (String, &'a str)>) -> Self {
        let mut columns: Vec<Column> = Vec::new();
        for (name, item) in items {
            let item = item.to_string();
            match columns.iter_mut().find(|c| c.name == name) {
                Some(column) => column.values.push(item),
                None => columns.push(Column {
                    name,
                    values: vec![item],
                }),
            }
        }
        Self { columns, filter }
    }
}

/// Data elements with the same aggregation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aggregation {
    /// `sum`, `avg`, ...
    pub function: &'static str,
    pub elements: Vec<String>,
}

/// What was asked for, the data elements (`None`) among the other dimensions in their order.
pub struct Query {
    pub dimensions: Vec<Option<Dimension>>,
    pub aggregations: Vec<Aggregation>,
    pub years: Vec<i32>,
}

fn condition(column: &Column) -> String {
    let values: Vec<String> = (column.values.iter())
        .map(|v| format!("'{}'", v.replace('\'', "''")))
        .collect();
    format!("ax.\"{}\" in ({})", column.name, values.join(","))
}

impl Query {
    /// Rows of one text for each dimension that is not a filter, and a number.
    pub fn sql(&self) -> String {
        // every choice of a column for each dimension that is not a filter
        let mut choices: Vec<Vec<&Column>> = vec![vec![]];
        for dimension in self.dimensions.iter().flatten().filter(|d| !d.filter) {
            choices = (choices.iter())
                .flat_map(|c| (dimension.columns.iter()).map(|column| [&c[..], &[column]].concat()))
                .collect();
        }
        let filters: String = (self.dimensions.iter().flatten())
            .filter(|d| d.filter)
            .map(|d| {
                let any: Vec<String> = d.columns.iter().map(condition).collect();
                format!(" and ({})", any.join(" or "))
            })
            .collect();
        let years: Vec<String> = self.years.iter().map(i32::to_string).collect();

        let mut sql = String::new();
        for aggregation in &self.aggregations {
            let elements = Column {
                name: "dx".to_string(),
                values: aggregation.elements.clone(),
            };
            for choice in &choices {
                let mut choice = choice.iter();
                let columns: Vec<&Column> = (self.dimensions.iter())
                    .filter(|d| d.as_ref().is_none_or(|d| !d.filter))
                    .map(|d| match d {
                        None => &elements,
                        Some(_) => choice.next().expect("a column for each dimension"),
                    })
                    .collect();
                if !sql.is_empty() {
                    sql.push_str(" union all ");
                }
                let names: Vec<String> = (columns.iter())
                    .map(|c| format!("ax.\"{}\"", c.name))
                    .collect();
                let conditions: Vec<String> = columns.iter().map(|c| condition(c)).collect();
                // the columns of uids are of type character, their names repeat
                let selected: Vec<String> = (names.iter().enumerate())
                    .map(|(i, name)| format!("{name}::text as d{i}"))
                    .collect();
                let _ = write!(
                    sql,
                    "select {}, coalesce({}(value), 0)::float8 as value from analytics as ax \
                     where {}{filters} and ax.\"year\" in ({}) group by {}",
                    selected.join(", "),
                    aggregation.function,
                    conditions.join(" and "),
                    years.join(","),
                    names.join(", "),
                );
            }
        }
        sql
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(filter: bool) -> Query {
        let level = |n: i32| format!("uidlevel{n}");
        Query {
            dimensions: vec![
                None,
                Some(Dimension::of(false, [("monthly".to_string(), "202501")])),
                Some(Dimension::of(
                    filter,
                    [(level(1), "A"), (level(2), "B"), (level(1), "C")],
                )),
            ],
            aggregations: vec![Aggregation {
                function: "sum",
                elements: vec!["X".to_string(), "Y".to_string()],
            }],
            years: vec![2025],
        }
    }

    #[test]
    fn a_query_for_each_level() {
        assert_eq!(
            query(false).sql(),
            "select ax.\"dx\"::text as d0, ax.\"monthly\"::text as d1, ax.\"uidlevel1\"::text as d2, \
             coalesce(sum(value), 0)::float8 as value from analytics as ax where ax.\"dx\" in ('X','Y') \
             and ax.\"monthly\" in ('202501') and ax.\"uidlevel1\" in ('A','C') and ax.\"year\" in (2025) \
             group by ax.\"dx\", ax.\"monthly\", ax.\"uidlevel1\" union all \
             select ax.\"dx\"::text as d0, ax.\"monthly\"::text as d1, ax.\"uidlevel2\"::text as d2, \
             coalesce(sum(value), 0)::float8 as value from analytics as ax where ax.\"dx\" in ('X','Y') \
             and ax.\"monthly\" in ('202501') and ax.\"uidlevel2\" in ('B') and ax.\"year\" in (2025) \
             group by ax.\"dx\", ax.\"monthly\", ax.\"uidlevel2\""
        );
    }

    #[test]
    fn levels_of_a_filter() {
        assert_eq!(
            query(true).sql(),
            "select ax.\"dx\"::text as d0, ax.\"monthly\"::text as d1, \
             coalesce(sum(value), 0)::float8 as value from analytics as ax where ax.\"dx\" in ('X','Y') \
             and ax.\"monthly\" in ('202501') and (ax.\"uidlevel1\" in ('A','C') or ax.\"uidlevel2\" in ('B')) \
             and ax.\"year\" in (2025) group by ax.\"dx\", ax.\"monthly\""
        );
    }
}
