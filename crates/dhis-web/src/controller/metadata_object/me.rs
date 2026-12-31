//! The `MeDto` of `MeController#getCurrentUser` (`GET /api/me`), as the field filter writes it.
//!
//! The user is read from the database, as Java does (`userService.getUserByUsername` and a fresh
//! `UserDetails`), not from the session; only the settings, the impersonation and the access to
//! programs (`programService.getCurrentUserPrograms`) are session state. Referenced objects
//! (roles, groups, organisation units, tokens, avatar) are written by the object renderer.
//! `MeDto` is not an identifiable object, so the field filter fills neither `access` nor the
//! sharing display names of anything beneath it, and `href` is never set.

use std::collections::{BTreeSet, HashMap};

use dhis_auth::{CurrentUser, Impersonation};
use dhis_core_model::jsonb;
use dhis_core_model::locale::Locale;
use dhis_query::field_filter::{Node, filter, include_paths};
use dhis_query::gist::output::Cell;
use dhis_query::gist::plan::{ColumnType, data_read_condition};
use dhis_schema::hibernate::{self, Entity, MappedProperty};
use dhis_schema::registered;
use serde_json::Value;

use super::{NotPorted, RenderCtx, Select, acl_sharing, mapped_column, prepare_with, render};
use super::{super_select, text};
use crate::controller::metadata_controller::decode;

const ME: &str = "org.hisp.dhis.webapi.controller.user.MeDto";
const USER: &str = "org.hisp.dhis.user.User";

/// What the request and the session contribute.
pub(crate) struct MeRequest<'a> {
    /// `GetObjectParams#getFields`, `*` when empty.
    pub fields: &'a str,
    /// The translation locale (`keyDbLocale`).
    pub locale: Locale,
    /// The members of `settings`, values as JSON.
    pub settings: Vec<(String, String)>,
    pub impersonation: Impersonation,
}

/// The text properties copied from the user, `None` left out.
const TEXTS: &[&str] = &[
    "surname",
    "firstName",
    "employer",
    "languages",
    "gender",
    "jobTitle",
    "email",
    "phoneNumber",
    "introduction",
    "nationality",
    "education",
    "interests",
    "whatsApp",
    "facebookMessenger",
    "skype",
    "telegram",
    "twitter",
];

/// `MeDto`'s properties in the order they are written.
const ORDER: &[&str] = &[
    "id",
    "username",
    "surname",
    "firstName",
    "employer",
    "languages",
    "gender",
    "jobTitle",
    "avatar",
    "created",
    "lastUpdated",
    "dataViewOrganisationUnits",
    "userGroups",
    "translations",
    "teiSearchOrganisationUnits",
    "organisationUnits",
    "displayName",
    "access",
    "name",
    "email",
    "emailVerified",
    "phoneNumber",
    "introduction",
    "birthday",
    "nationality",
    "education",
    "interests",
    "whatsApp",
    "facebookMessenger",
    "skype",
    "telegram",
    "twitter",
    "userRoles",
    "settings",
    "programs",
    "authorities",
    "dataSets",
    "impersonation",
    "canImpersonate",
    "patTokens",
    "twoFactorType",
    "attributeValues",
];

fn string(v: impl Into<String>) -> Node {
    Node::Scalar(Value::String(v.into()))
}

fn strings(v: Vec<String>) -> Node {
    Node::Array(v.into_iter().map(string).collect())
}

fn query_failed(e: sqlx::Error) -> NotPorted {
    tracing::warn!(error = %e, "current user query failed");
    NotPorted("query failed")
}

/// The include paths beneath `property`, relative to it.
fn beneath(includes: &BTreeSet<String>, property: &str) -> BTreeSet<String> {
    includes
        .iter()
        .filter_map(|p| p.strip_prefix(property)?.strip_prefix('.'))
        // never set on nested objects (see the module documentation)
        .filter(|p| !matches!(p.split('.').next(), Some("access" | "href")))
        .map(str::to_string)
        .collect()
}

fn mapping<'e>(entity: &'e Entity, property: &str) -> Result<&'e MappedProperty, NotPorted> {
    entity
        .properties
        .get(property)
        .ok_or(NotPorted("property not mapped"))
}

/// `(select elementColumn from table where keyColumn = userid)` of a collection of the user.
fn members_sql(entity: &Entity, property: &str, id: i64) -> Result<String, NotPorted> {
    let m = mapping(entity, property)?;
    match (&m.table, &m.key_column, &m.element_column) {
        (Some(t), Some(k), Some(e)) => Ok(format!("(select j.{e} from {t} j where j.{k} = {id})")),
        _ => Err(NotPorted("collection mapping")),
    }
}

fn id_column(entity: &Entity) -> Result<&str, NotPorted> {
    Ok(entity.id.as_ref().ok_or(NotPorted("id"))?.column.as_str())
}

/// Reads and renders referenced objects for one user.
struct Related<'a> {
    db: &'a sqlx::PgPool,
    acl_user: dhis_acl::User<'a>,
    locale: &'a Locale,
    includes: &'a BTreeSet<String>,
}

impl Related<'_> {
    /// The objects of `klass` matching `condition` (on table `e`), written with the fields
    /// requested beneath `property`; with `readable`, only those the user can read
    /// (`aclService.canRead`).
    async fn objects(
        &self,
        property: &str,
        klass: &str,
        condition: &str,
        readable: bool,
    ) -> Result<Vec<Node>, NotPorted> {
        let schema = registered::by_klass(klass).ok_or(NotPorted("not registered"))?;
        let prep = prepare_with(
            self.acl_user.clone(),
            self.locale.clone(),
            schema,
            beneath(self.includes, property),
        )?;
        let sql = format!(
            "select {} from {} e{} where {condition}",
            prep.select_list(),
            prep.table,
            prep.sel.joins.concat(),
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .fetch_all(self.db)
            .await
            .map_err(query_failed)?;
        let ctx = RenderCtx {
            schema,
            locale: self.locale.clone(),
            href: String::new(),
            acl_user: self.acl_user.clone(),
            display_names: &HashMap::new(),
        };
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let cells = prep.cells(row)?;
            if readable {
                let sharing = acl_sharing(prep.sharing_col.and_then(|i| text(&cells, i)))
                    .ok_or(NotPorted("sharing"))?;
                if !dhis_acl::can_read(&self.acl_user, schema, &sharing) {
                    continue;
                }
            }
            out.push(render(
                &prep.sources,
                &cells,
                &ctx,
                prep.sharing_col,
                prep.translations_col,
            )?);
        }
        Ok(out)
    }

    /// The uids of the `klass` objects whose data the user can read, or of all for a superuser
    /// (`getAll`/`getDataReadAll`: neither has an order).
    async fn data_readable(&self, klass: &str, superuser: bool) -> Result<Node, NotPorted> {
        let entity = hibernate::entity(klass).ok_or(NotPorted("not mapped"))?;
        let condition = if superuser {
            "1=1".to_string()
        } else {
            data_read_condition("e", entity, self.acl_user.uid, self.acl_user.group_ids)
                .ok_or(NotPorted("data sharing filter"))?
        };
        // the name keeps the database from answering out of the uid index, in the index's order
        let sql = format!(
            "select e.{}, e.{} from {} e where {condition}",
            mapped_column(entity, "uid").ok_or(NotPorted("uid"))?,
            mapped_column(entity, "name").ok_or(NotPorted("name"))?,
            entity.table.as_deref().ok_or(NotPorted("table"))?,
        );
        let rows: Vec<(String, String)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .fetch_all(self.db)
            .await
            .map_err(query_failed)?;
        Ok(strings(rows.into_iter().map(|(uid, _)| uid).collect()))
    }
}

/// The user's row: the columns by property, its id, authorities and group uids.
struct UserRow {
    id: i64,
    cells: HashMap<&'static str, Cell>,
    authorities: Vec<String>,
    group_ids: Vec<String>,
}

impl UserRow {
    fn text(&self, property: &str) -> Option<&str> {
        match self.cells.get(property) {
            Some(Cell::Text(t)) => Some(t),
            _ => None,
        }
    }
}

async fn user_row(
    db: &sqlx::PgPool,
    entity: &Entity,
    username: &str,
) -> Result<Option<UserRow>, NotPorted> {
    let mut sel = Select {
        columns: Vec::new(),
        joins: Vec::new(),
    };
    let mut names: Vec<&'static str> = Vec::new();
    let column = |f: &str| {
        mapped_column(entity, f)
            .map(|c| format!("e.{c}"))
            .ok_or(NotPorted("user column"))
    };
    for f in TEXTS
        .iter()
        .chain(&["uid", "username", "name", "verifiedEmail", "twoFactorType"])
    {
        names.push(f);
        sel.columns.push((column(f)?, ColumnType::Text));
    }
    for f in ["created", "lastUpdated", "birthday"] {
        names.push(f);
        let ty = ColumnType::Timestamp;
        sel.columns.push((super_select(&column(f)?, ty), ty));
    }
    names.push("attributeValues");
    sel.columns.push((
        format!("{}::text", column("attributeValues")?),
        ColumnType::Text,
    ));

    let roles = mapping(entity, "userRoles")?;
    let role = hibernate::entity("org.hisp.dhis.user.UserRole").ok_or(NotPorted("not mapped"))?;
    let auths = mapping(role, "authorities")?;
    let groups = mapping(entity, "groups")?;
    let group = hibernate::entity("org.hisp.dhis.user.UserGroup").ok_or(NotPorted("not mapped"))?;
    let c = |v: &Option<String>| v.clone().ok_or(NotPorted("collection mapping"));
    let pk = id_column(entity)?;
    let n = names.len();
    let sql = format!(
        "select {}, e.{pk}::bigint, \
         array(select distinct a.{}::text from {} j join {} a on a.{} = j.{} where j.{} = e.{pk}), \
         array(select g.{}::text from {} m join {} g on g.{} = m.{} where m.{} = e.{pk}) \
         from {} e where e.{} = $1",
        sel.columns
            .iter()
            .map(|(e, _)| e.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        c(&auths.element_column)?,
        c(&roles.table)?,
        c(&auths.table)?,
        c(&auths.key_column)?,
        c(&roles.element_column)?,
        c(&roles.key_column)?,
        mapped_column(group, "uid").ok_or(NotPorted("uid"))?,
        c(&groups.table)?,
        c(&group.table)?,
        id_column(group)?,
        c(&groups.element_column)?,
        c(&groups.key_column)?,
        c(&entity.table)?,
        mapped_column(entity, "username").ok_or(NotPorted("username"))?,
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(username)
        .fetch_optional(db)
        .await
        .map_err(query_failed)?;
    let Some(row) = row else { return Ok(None) };
    let mut cells = HashMap::new();
    for (i, (name, (_, ty))) in names.into_iter().zip(&sel.columns).enumerate() {
        cells.insert(name, decode(&row, i, *ty).ok_or(NotPorted("column type"))?);
    }
    use sqlx::Row;
    Ok(Some(UserRow {
        id: row.try_get(n).map_err(query_failed)?,
        cells,
        authorities: row.try_get(n + 1).map_err(query_failed)?,
        group_ids: row.try_get(n + 2).map_err(query_failed)?,
    }))
}

/// `getCurrentUser`'s body.
pub(crate) async fn current_user(
    db: &sqlx::PgPool,
    session: &CurrentUser,
    req: MeRequest<'_>,
) -> Result<String, NotPorted> {
    let identity = session
        .identity
        .as_ref()
        .ok_or(NotPorted("session identity unknown"))?;
    let session_super = session.is_super().ok_or(NotPorted("no authorities"))?;
    let paths = dhis_query::fields::parse(req.fields).map_err(|_| NotPorted("fields"))?;
    let includes = include_paths(&paths, ME).map_err(|_| NotPorted("transformers"))?;

    let entity = hibernate::entity(USER).ok_or(NotPorted("not mapped"))?;
    let mut user = user_row(db, entity, &identity.username)
        .await?
        .ok_or(NotPorted("no such user"))?;
    // `Collectors.toUnmodifiableSet()`: the order depends on a salt of the running JVM. Keep the
    // session's order when it has the same authorities.
    if let Some(of_session) = &session.authorities
        && of_session.len() == user.authorities.len()
        && of_session.iter().collect::<BTreeSet<_>>() == user.authorities.iter().collect()
    {
        user.authorities.clone_from(of_session);
    }
    let superuser = user.authorities.iter().any(|a| a == "ALL");
    let uid = user.text("uid").ok_or(NotPorted("uid"))?;
    let related = Related {
        db,
        acl_user: dhis_acl::User {
            superuser,
            uid,
            group_ids: &user.group_ids,
            authorities: &user.authorities,
        },
        locale: &req.locale,
        includes: &includes,
    };

    let mut settings = Some(req.settings);
    let mut props: Vec<(String, Node)> = Vec::new();
    for name in ORDER.iter().copied().filter(|n| includes.contains(*n)) {
        let node = match name {
            "id" => string(uid),
            "username" => match user.text("username") {
                Some(u) => string(u),
                None => continue,
            },
            "created" | "lastUpdated" | "birthday" => match user.text(name) {
                Some(t) => string(t),
                None => continue,
            },
            // User is not translatable: the display name is the name (`User#getName`)
            "name" | "displayName" => string(match user.text("name") {
                Some(n) => n.to_string(),
                None => format!(
                    "{} {}",
                    user.text("firstName").unwrap_or("null"),
                    user.text("surname").unwrap_or("null")
                ),
            }),
            "translations" => Node::Array(vec![]),
            "emailVerified" => {
                let email = user.text("email");
                Node::Scalar(Value::Bool(
                    email.is_some() && email == user.text("verifiedEmail"),
                ))
            }
            "twoFactorType" => string(user.text(name).unwrap_or("NOT_ENABLED")),
            "avatar" => {
                let fk = mapping(entity, "avatar")?
                    .column
                    .as_deref()
                    .ok_or(NotPorted("avatar"))?;
                let klass = "org.hisp.dhis.fileresource.FileResource";
                let target = hibernate::entity(klass).ok_or(NotPorted("not mapped"))?;
                let condition = format!(
                    "e.{} = (select u.{fk} from {} u where u.{} = {})",
                    id_column(target)?,
                    entity.table.as_deref().ok_or(NotPorted("table"))?,
                    id_column(entity)?,
                    user.id
                );
                match related.objects(name, klass, &condition, false).await?.pop() {
                    Some(n) => n,
                    None => continue,
                }
            }
            "dataViewOrganisationUnits"
            | "teiSearchOrganisationUnits"
            | "organisationUnits"
            | "userGroups"
            | "userRoles" => {
                let property = if name == "userGroups" { "groups" } else { name };
                let klass = mapping(entity, property)?
                    .element_class
                    .as_deref()
                    .ok_or(NotPorted("element class"))?;
                let target = hibernate::entity(klass).ok_or(NotPorted("not mapped"))?;
                let condition = format!(
                    "e.{} in {}",
                    id_column(target)?,
                    members_sql(entity, property, user.id)?
                );
                let readable = matches!(name, "userGroups" | "userRoles");
                Node::Array(related.objects(name, klass, &condition, readable).await?)
            }
            "patTokens" => {
                let klass = "org.hisp.dhis.security.apikey.ApiToken";
                let target = hibernate::entity(klass).ok_or(NotPorted("not mapped"))?;
                let owner = mapping(target, "createdBy")?
                    .column
                    .as_deref()
                    .ok_or(NotPorted("createdBy"))?;
                let created = mapped_column(target, "created").ok_or(NotPorted("created"))?;
                let condition = format!("e.{owner} = {} order by e.{created}", user.id);
                Node::Array(related.objects(name, klass, &condition, false).await?)
            }
            "access" => {
                let f = req.fields;
                if !(f.contains("access") || f.contains('*') || f.contains(":all")) {
                    continue;
                }
                let schema = registered::by_klass(USER).ok_or(NotPorted("not registered"))?;
                let a =
                    dhis_acl::get_access(&related.acl_user, schema, &dhis_acl::Sharing::default())
                        .ok_or(NotPorted("access of this type"))?;
                let flag = |n: &str, v: bool| (n.to_string(), Node::Scalar(Value::Bool(v)));
                Node::Bean {
                    klass: "org.hisp.dhis.security.acl.Access",
                    props: vec![
                        flag("manage", a.manage),
                        flag("write", a.write),
                        flag("read", a.read),
                        flag("update", a.update),
                        flag("delete", a.delete),
                    ],
                }
            }
            "settings" => Node::Map(
                settings
                    .take()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(k, v)| Ok((k, Node::Scalar(serde_json::from_str(&v)?))))
                    .collect::<Result<_, serde_json::Error>>()
                    .map_err(|_| NotPorted("user setting value"))?,
            ),
            "programs" => {
                related
                    .data_readable("org.hisp.dhis.program.Program", session_super)
                    .await?
            }
            "dataSets" => {
                related
                    .data_readable("org.hisp.dhis.dataset.DataSet", superuser)
                    .await?
            }
            "authorities" => strings(user.authorities.clone()),
            "impersonation" => match &req.impersonation.impersonator {
                Some(u) => string(u),
                None => continue,
            },
            "canImpersonate" => {
                if !req.impersonation.can_impersonate {
                    continue;
                }
                Node::Scalar(Value::Bool(true))
            }
            // AttributeValuesSerializer: the array form, written raw (not filtered)
            "attributeValues" => {
                let stored = user.text(name).ok_or(NotPorted("no attribute values"))?;
                let values =
                    jsonb::attribute_values(stored).ok_or(NotPorted("attribute values"))?;
                Node::Array(
                    values
                        .into_iter()
                        .map(|(k, v)| {
                            Node::Map(vec![
                                ("value".into(), string(v)),
                                (
                                    "attribute".into(),
                                    Node::Map(vec![("id".into(), string(k))]),
                                ),
                            ])
                        })
                        .collect(),
                )
            }
            text => match user.text(text) {
                Some(t) => string(t),
                None => continue,
            },
        };
        props.push((name.to_string(), node));
    }
    Ok(filter(&Node::Bean { klass: ME, props }, &includes).to_json_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn includes(fields: &str) -> BTreeSet<String> {
        include_paths(&dhis_query::fields::parse(fields).unwrap(), ME).unwrap()
    }

    #[test]
    fn order_covers_the_schema() {
        // `sharing`, `userAccesses` and `userGroupAccesses` are never set
        let schema = dhis_schema::schema(ME).unwrap();
        let mut written: Vec<&str> = ORDER.to_vec();
        written.extend(["sharing", "userAccesses", "userGroupAccesses"]);
        written.sort_unstable();
        let mut all: Vec<&str> = schema
            .properties
            .values()
            .map(|p| p.name.as_str())
            .collect();
        all.sort_unstable();
        assert_eq!(written, all);
    }

    #[test]
    fn nested_fields() {
        let i = includes("userRoles[id,name,access,href,users[id]],userGroups");
        let roles: Vec<String> = beneath(&i, "userRoles").into_iter().collect();
        assert!(roles.contains(&"id".to_string()) && roles.contains(&"name".to_string()));
        assert!(!roles.iter().any(|p| p == "access" || p == "href"));
        assert_eq!(
            beneath(&i, "userGroups").into_iter().collect::<Vec<_>>(),
            ["id"]
        );
    }

    #[test]
    fn settings_keys_include_the_property() {
        assert!(includes("settings[keyStyle]").contains("settings"));
        assert!(!includes("!settings,*").contains("settings"));
    }
}
