//! Fields of referenced objects and collections (`dataElements[id,name]`), and the attribute steps
//! of `FieldFilterService`: properties of the attributes in `attributeValues`
//! (`addAttributeFieldsInAttributeValues`) and attribute ids used as fields
//! (`applyAttributeAsPropertyFields`).
//!
//! The objects of each such property are read with one query for all rows, level by level. Java
//! does not check whether the user can read a referenced object. On nested objects:
//! - `access` and the sharing display names are filled in (`FieldPathHelper#visitPaths`);
//! - `href` is only there when `LinkService#generateLinks` reached the object: for a single object
//!   its direct references, for a list just the listed objects themselves, which nested objects
//!   can be too (one session, one instance).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::pin::Pin;

use dhis_core_model::jsonb;
use dhis_core_model::locale::Locale;
use dhis_query::field_filter::{Node, filter, select};
use dhis_query::fields::FieldPath;
use dhis_query::gist::output::Cell;
use dhis_query::gist::plan::ColumnType;
use dhis_schema::hibernate::Entity;
use dhis_schema::registered::{self, RegisteredSchema};
use serde_json::Value;

use super::{
    CollectionKind, NotPorted, Prepared, RenderCtx, Select, Source, clear_default,
    collection_count_sql, embedded_entity, prepare_with, render, text,
};

const ATTRIBUTE: &str = "org.hisp.dhis.attribute.Attribute";
const USER: &str = "org.hisp.dhis.user.User";

/// Rendered objects by property and uid.
pub(super) type Children = HashMap<&'static str, HashMap<String, Node>>;

/// A property whose objects are written with more than the id.
pub(super) struct Child<'u> {
    property: &'static str,
    /// The cell with the uid, or the JSON array of uids.
    cell: usize,
    array: bool,
    /// `getLegendSet()`: only the first of the array.
    first: bool,
    prepared: Prepared<'u>,
}

impl Child<'_> {
    fn uids(&self, cells: &[Cell]) -> Result<Vec<String>, NotPorted> {
        let Some(t) = text(cells, self.cell) else {
            return Ok(Vec::new());
        };
        if !self.array {
            return Ok(vec![t.to_string()]);
        }
        let mut uids: Vec<String> =
            serde_json::from_str(t).map_err(|_| NotPorted("collection ids"))?;
        if self.first {
            uids.truncate(1);
        }
        Ok(uids)
    }
}

/// Plans the queries for the references in `out` that include more than the id.
pub(super) fn plan_children(
    schema: &'static RegisteredSchema,
    entity: &'static Entity,
    includes: &BTreeSet<String>,
    out: &mut [(&'static str, Source)],
    sel: &mut Select<'_>,
) -> Result<(), NotPorted> {
    for (name, src) in out {
        let beneath: BTreeSet<String> = includes
            .iter()
            .filter_map(|p| p.strip_prefix(*name)?.strip_prefix('.'))
            .map(str::to_string)
            .collect();
        let embedded = schema
            .property(name)
            .and_then(|p| p.item_klass.as_deref().or(p.klass.as_deref()))
            .is_some_and(|k| embedded_entity(k).is_some());
        if beneath.iter().all(|p| p == "id") && !embedded {
            continue;
        }
        let (cell, array, first) = match src {
            Source::RefId(i) => (*i, false, false),
            Source::FirstRef(i) => (*i, true, true),
            Source::Collection {
                index,
                kind: CollectionKind::Refs,
            } => (*index, true, false),
            Source::Collection {
                kind: CollectionKind::IdMaps,
                ..
            } => return Err(NotPorted("item fields")),
            // written in a fixed shape, or filtered where they are
            _ => continue,
        };
        let property = schema.property(name).ok_or(NotPorted("unknown property"))?;
        let klass = if property.collection {
            property.item_klass.as_deref()
        } else {
            property.klass.as_deref()
        };
        let planned = klass
            .filter(|k| *k != USER)
            .and_then(registered::by_klass)
            .ok_or(NotPorted("nested type"))
            .and_then(|target| {
                prepare_with(sel.acl_user.clone(), sel.locale.clone(), target, beneath)
            });
        match planned {
            Ok(prepared) => sel.children.push(Child {
                property: name,
                cell,
                array,
                first,
                prepared,
            }),
            // still reproducible when empty: `[]`
            Err(e) if property.collection => {
                let count = collection_count_sql(entity, property).ok_or(e)?;
                *src = Source::EmptyOnly(sel.add(count, ColumnType::Long), e.0);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// What rendering needs beyond the plan.
pub(super) struct Env<'e> {
    db: &'e sqlx::PgPool,
    api_path: &'e str,
    defaults: Option<&'e HashSet<String>>,
    /// The type and uids of the objects that were asked for.
    roots: (&'e str, HashSet<String>),
    /// `generateLinks(.., deepScan)`: a single object.
    deep: bool,
}

type Rendering<'a, T> = Pin<Box<dyn Future<Output = Result<T, NotPorted>> + Send + 'a>>;

impl Prepared<'_> {
    fn href(&self, env: &Env<'_>, uid: &str, depth: usize) -> Result<Option<String>, NotPorted> {
        let Some(endpoint) = self.schema.relative_api_endpoint.as_deref() else {
            return Ok(None);
        };
        let root = env.roots.0 == self.schema.klass && env.roots.1.contains(uid);
        if !root && depth > 0 {
            if !env.deep || !self.includes.contains("href") {
                return Ok(None);
            }
            if depth > 1 {
                // there if some property of the root refers to the object too
                return Err(NotPorted("href of deeper objects"));
            }
        }
        Ok(Some(format!("{}{endpoint}/{uid}", env.api_path)))
    }

    /// The rows as (unfiltered) beans.
    fn nodes<'a>(
        &'a self,
        env: &'a Env<'a>,
        rows: &'a [Vec<Cell>],
        depth: usize,
    ) -> Rendering<'a, Vec<Node>> {
        Box::pin(async move {
            let mut names = HashMap::new();
            for cells in rows {
                self.sharing_display_names(env.db, cells, &mut names)
                    .await?;
            }
            let mut children = Children::new();
            for child in &self.sel.children {
                let mut uids = BTreeSet::new();
                for cells in rows {
                    uids.extend(child.uids(cells)?);
                }
                let uids: Vec<String> = uids.into_iter().collect();
                let nodes = child.prepared.by_uid(env, &uids, depth + 1).await?;
                children.insert(child.property, nodes);
            }
            let mut out = Vec::with_capacity(rows.len());
            for cells in rows {
                if depth > 0 && self.is_default(cells, env.defaults) {
                    // no property of a default object is written
                    out.push(Node::Bean {
                        klass: "",
                        props: Vec::new(),
                    });
                    continue;
                }
                let uid = text(cells, self.uid_index).ok_or(NotPorted("uid"))?;
                let ctx = RenderCtx {
                    schema: self.schema,
                    locale: self.locale.clone(),
                    href: self.href(env, uid, depth)?,
                    acl_user: self.acl_user.clone(),
                    display_names: &names,
                    children: &children,
                };
                let mut node = render(
                    &self.sources,
                    cells,
                    &ctx,
                    self.sharing_col,
                    self.translations_col,
                )?;
                if let Some(defaults) = env.defaults
                    && let Node::Bean { props, .. } = &mut node
                {
                    for (_, v) in props {
                        match v {
                            Node::Array(items) => {
                                items.iter_mut().for_each(|i| clear_default(i, defaults));
                            }
                            v => clear_default(v, defaults),
                        }
                    }
                }
                out.push(node);
            }
            Ok(out)
        })
    }

    /// The objects with these uids.
    async fn by_uid(
        &self,
        env: &Env<'_>,
        uids: &[String],
        depth: usize,
    ) -> Result<HashMap<String, Node>, NotPorted> {
        if uids.is_empty() {
            return Ok(HashMap::new());
        }
        let sql = format!(
            "select {} from {} e{} where e.{} = any($1{})",
            self.select_list(),
            self.table,
            self.sel.joins.concat(),
            self.uid_col,
            if self.by_id { "::text[]::bigint[]" } else { "" }
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(uids)
            .fetch_all(env.db)
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "nested objects query failed");
                NotPorted("query failed")
            })?;
        let rows = rows
            .iter()
            .map(|r| self.cells(r))
            .collect::<Result<Vec<_>, _>>()?;
        let nodes = self.nodes(env, &rows, depth).await?;
        rows.iter()
            .zip(nodes)
            .map(|(cells, n)| {
                let uid = text(cells, self.uid_index).ok_or(NotPorted("uid"))?;
                Ok((uid.to_string(), n))
            })
            .collect()
    }

    /// The rows as the field filter writes them. With `defaults` (`defaults=EXCLUDE`), those
    /// objects lose their properties where they are referenced, and properties written as `{}`
    /// are left out. `single`: `getObject`, not a list.
    pub(super) async fn rows_json(
        &self,
        db: &sqlx::PgPool,
        rows: &[Vec<Cell>],
        api_path: &str,
        defaults: Option<&HashSet<String>>,
        single: bool,
    ) -> Result<Vec<String>, NotPorted> {
        let uids = rows
            .iter()
            .filter_map(|c| text(c, self.uid_index).map(str::to_string));
        let env = Env {
            db,
            api_path,
            defaults,
            roots: (&self.schema.klass, uids.collect()),
            deep: single,
        };
        let nodes = self.nodes(&env, rows, 0).await?;
        let mut filtered: Vec<Node> = nodes.iter().map(|n| filter(n, &self.includes)).collect();
        self.attributes
            .apply(&env, &nodes, &mut filtered, self, rows)
            .await?;
        Ok(filtered
            .into_iter()
            .map(|mut node| {
                self.transforms.apply(&mut node);
                if defaults.is_some()
                    && let Node::Bean { props, .. } | Node::Map(props) = &mut node
                {
                    // FieldFilterService#removeEmptyObjects
                    props.retain(|(_, v)| {
                        !matches!(v, Node::Bean { props, .. } | Node::Map(props) if props.is_empty())
                    });
                }
                node.to_json_string()
            })
            .collect())
    }
}

/// What the fields ask of the attributes of the objects' attribute values.
#[derive(Default)]
pub(super) struct AttributeFields<'u> {
    /// `attributeValues[attribute[name,...]]`.
    nested: Option<Box<Prepared<'u>>>,
    /// Attribute ids used as fields.
    ids: Vec<String>,
}

/// `PropertyPath#isUID`, of the last segment.
fn is_uid(s: &str) -> bool {
    s.len() == 11
        && s.starts_with(|c: char| c.is_ascii_alphabetic())
        && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

impl<'u> AttributeFields<'u> {
    pub(super) fn plan(
        schema: &'static RegisteredSchema,
        includes: &BTreeSet<String>,
        paths: &[FieldPath],
        user: impl FnOnce() -> (dhis_acl::User<'u>, Locale),
    ) -> Result<Self, NotPorted> {
        // any path that ends in an attribute's id, whatever is before it
        let ids: BTreeSet<&str> = includes
            .iter()
            .filter_map(|p| p.rsplit('.').next())
            .filter(|p| is_uid(p) && schema.property(p).is_none())
            .collect();
        let ids = ids.into_iter().map(str::to_string).collect();
        let names: Vec<&str> = includes
            .iter()
            .filter_map(|p| p.strip_prefix("attributeValues.attribute."))
            .filter(|f| *f != "id" && !f.contains('.'))
            .collect();
        if names.is_empty() {
            return Ok(AttributeFields { nested: None, ids });
        }
        // applied to the attribute and then once more to the whole object
        if paths.iter().any(|p| {
            !p.transformers.is_empty()
                && p.path.to_string().starts_with("attributeValues.attribute.")
        }) {
            return Err(NotPorted("transformers of attribute properties"));
        }
        // the listed instances are the attributes themselves
        if schema.klass == ATTRIBUTE {
            return Err(NotPorted("attributes of attributes"));
        }
        let relative = dhis_query::fields::parse(&names.join(","))
            .map_err(|_| NotPorted("attribute fields"))?;
        let mut fields = select(&relative, ATTRIBUTE)
            .map_err(|_| NotPorted("attribute fields"))?
            .includes;
        // isSkipSharing: neither sharing nor access; never linked
        fields.retain(|f| {
            !matches!(
                f.split('.').next(),
                Some(
                    "user"
                        | "publicAccess"
                        | "userGroupAccesses"
                        | "userAccesses"
                        | "sharing"
                        | "access"
                        | "href"
                )
            )
        });
        let target = registered::by_klass(ATTRIBUTE).ok_or(NotPorted("not registered"))?;
        let (acl_user, locale) = user();
        let nested = prepare_with(acl_user, locale, target, fields)?;
        Ok(AttributeFields {
            nested: Some(Box::new(nested)),
            ids,
        })
    }

    async fn apply(
        &self,
        env: &Env<'_>,
        nodes: &[Node],
        filtered: &mut [Node],
        owner: &Prepared<'_>,
        rows: &[Vec<Cell>],
    ) -> Result<(), NotPorted> {
        if self.nested.is_none() && self.ids.is_empty() {
            return Ok(());
        }
        let column = super::hibernate::entity(&owner.schema.klass)
            .and_then(|e| super::mapped_column(e, "attributeValues"));
        // `new AttributeValues()` for types that do not map them
        let mut values: Vec<Vec<(String, String)>> = vec![Vec::new(); nodes.len()];
        if let Some(column) = column {
            let uids: Vec<&str> = rows
                .iter()
                .map(|c| text(c, owner.uid_index).ok_or(NotPorted("uid")))
                .collect::<Result<_, _>>()?;
            let sql = format!(
                "select e.{}, e.{column}::text from {} e where e.{} = any($1)",
                owner.uid_col, owner.table, owner.uid_col
            );
            let stored: Vec<(String, Option<String>)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(&uids)
                .fetch_all(env.db)
                .await
                .map_err(|_| NotPorted("query failed"))?;
            let stored: HashMap<String, Option<String>> = stored.into_iter().collect();
            for (uid, out) in uids.iter().zip(&mut values) {
                if let Some(t) = stored.get(*uid).and_then(Option::as_deref) {
                    *out = jsonb::attribute_values(t).ok_or(NotPorted("attribute values"))?;
                }
            }
        }
        if let Some(nested) = &self.nested {
            let ids: BTreeSet<&String> = values.iter().flatten().map(|(id, _)| id).collect();
            let ids: Vec<String> = ids.into_iter().cloned().collect();
            let mut attributes = nested.by_uid(env, &ids, 2).await?;
            for (id, node) in &mut attributes {
                *node = filter(node, &nested.includes);
                if let Node::Bean { props, .. } = node
                    && !props.iter().any(|(k, _)| k == "id")
                {
                    props.push(("id".into(), Node::Scalar(Value::String(id.clone()))));
                }
            }
            for (values, node) in values.iter().zip(&mut *filtered) {
                let items = values
                    .iter()
                    .map(|(id, value)| {
                        let attribute = attributes.get(id).ok_or(NotPorted("attribute"))?;
                        Ok(Node::Map(vec![
                            ("value".into(), Node::Scalar(Value::String(value.clone()))),
                            ("attribute".into(), attribute.clone()),
                        ]))
                    })
                    .collect::<Result<_, NotPorted>>()?;
                put(node, "attributeValues", Node::Array(items));
            }
        }
        if !self.ids.is_empty() {
            let types: Vec<(String, String)> =
                sqlx::query_as("select uid, valuetype from attribute where uid = any($1)")
                    .bind(&self.ids)
                    .fetch_all(env.db)
                    .await
                    .map_err(|_| NotPorted("query failed"))?;
            for (values, node) in values.iter().zip(filtered) {
                for id in &self.ids {
                    let Some((_, value)) = values.iter().find(|(k, _)| k == id) else {
                        continue;
                    };
                    let ty = types.iter().find(|(uid, _)| uid == id);
                    // ValueType#isJson: the parsed value
                    if ty.is_none_or(|(_, t)| t == "GEOJSON") {
                        return Err(NotPorted("JSON attribute value"));
                    }
                    put(node, id, Node::Scalar(Value::String(value.clone())));
                }
            }
        }
        Ok(())
    }
}

/// `ObjectNode#set`: in the member's place, or last.
fn put(node: &mut Node, name: &str, value: Node) {
    if let Node::Bean { props, .. } | Node::Map(props) = node {
        match props.iter_mut().find(|(k, _)| k == name) {
            Some((_, v)) => *v = value,
            None => props.push((name.to_string(), value)),
        }
    }
}
