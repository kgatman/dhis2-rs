//! User lookups that replace Hibernate queries on `User`.
//!
//! Table and column names come from the generated mappings (`dhis_schema::hibernate`).

use std::sync::LazyLock;

use dhis_core_model::user::UserDetails;
use dhis_schema::hibernate::{Entity, entity};
use sqlx::PgPool;

const USER: &str = "org.hisp.dhis.user.User";
const USER_GROUP: &str = "org.hisp.dhis.user.UserGroup";
const USER_ROLE: &str = "org.hisp.dhis.user.UserRole";
const ORG_UNIT: &str = "org.hisp.dhis.organisationunit.OrganisationUnit";

/// The user's `uid` and what `UserDetails` takes from its groups, roles and organisation units, in
/// one statement (one snapshot), built from the mappings.
static IDENTITY_SQL: LazyLock<Option<String>> = LazyLock::new(identity_sql);

/// `select uid, group uids from User where uid = ?`.
static GROUPS_BY_UID_SQL: LazyLock<Option<String>> = LazyLock::new(|| {
    let user = entity(USER)?;
    Some(format!(
        "select u.{uid}, {groups} from {table} u where u.{uid} = $1",
        uid = column(user, "uid")?,
        groups = uids(user, "groups", USER_GROUP)?,
        table = user.table.as_deref()?,
    ))
});

fn column(e: &Entity, p: &str) -> Option<String> {
    e.properties
        .get(p)
        .filter(|m| m.kind == "property")
        .and_then(|m| m.column.clone())
}

/// The join table of a collection, its owner's key column and its element column.
fn join<'e>(e: &'e Entity, p: &str) -> Option<(&'e str, &'e str, &'e str)> {
    let m = e.properties.get(p)?;
    Some((
        m.table.as_deref()?,
        m.key_column.as_deref()?,
        m.element_column.as_deref()?,
    ))
}

/// The `uid`s of the elements of a collection of the user `u`.
fn uids(user: &Entity, property: &str, class: &str) -> Option<String> {
    if user.properties.get(property)?.element_class.as_deref() != Some(class) {
        return None;
    }
    let target = entity(class)?;
    let (table, key, element) = join(user, property)?;
    Some(format!(
        "array(select g.{uid} from {table} m join {gtable} g on g.{gid} = m.{element} \
         where m.{key} = u.{pk})",
        uid = column(target, "uid")?,
        gtable = target.table.as_deref()?,
        gid = target.id.as_ref()?.column,
        pk = user.id.as_ref()?.column,
    ))
}

fn identity_sql() -> Option<String> {
    let user = entity(USER)?;
    let pk = &user.id.as_ref()?.column;
    let (roles, role_user, role_id) = join(user, "userRoles")?;
    let (auths, auth_role, authority) = join(entity(USER_ROLE)?, "authorities")?;
    let (groups, group_user, group_id) = join(user, "groups")?;
    let (managed, managed_by, managed_id) = join(entity(USER_GROUP)?, "managedGroups")?;
    Some(format!(
        "select u.{uid}, {group_uids}, \
         array(select m.{role_id} from {roles} m where m.{role_user} = u.{pk}), \
         array(select distinct a.{authority} from {roles} m join {auths} a \
         on a.{auth_role} = m.{role_id} where m.{role_user} = u.{pk} and a.{authority} is not null), \
         array(select distinct x.{managed_id} from {groups} m join {managed} x \
         on x.{managed_by} = m.{group_id} where m.{group_user} = u.{pk}), \
         {units}, {search}, {data} from {table} u where u.{username} = $1",
        uid = column(user, "uid")?,
        group_uids = uids(user, "groups", USER_GROUP)?,
        units = uids(user, "organisationUnits", ORG_UNIT)?,
        search = uids(user, "teiSearchOrganisationUnits", ORG_UNIT)?,
        data = uids(user, "dataViewOrganisationUnits", ORG_UNIT)?,
        table = user.table.as_deref()?,
        username = column(user, "username")?,
    ))
}

/// A user as Java's `UserDetails` holds it.
#[derive(Debug, Clone)]
pub struct UserIdentity {
    pub uid: String,
    /// Sorted as Java sorts them (by UTF-16 code units, here ASCII UIDs).
    pub group_uids: Vec<String>,
    pub details: UserDetails,
}

type IdentityRow = (
    String,
    Vec<String>,
    Vec<i64>,
    Vec<String>,
    Vec<i64>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
);

/// `UserStore#getUserByUsername(username)` (exact match, as basic authentication uses it) and
/// `UserService#createUserDetails`. `None` when there is no such user.
pub async fn identity_by_username(
    pool: &PgPool,
    username: &str,
) -> Result<Option<UserIdentity>, sqlx::Error> {
    let Some(sql) = IDENTITY_SQL.as_deref() else {
        return Err(sqlx::Error::Protocol("user mapping incomplete".into()));
    };
    let row: Option<IdentityRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql.to_string()))
        .bind(username)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(
        |(uid, mut group_uids, role_ids, mut authorities, managed, units, search, data)| {
            group_uids.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            authorities.sort();
            let or_own = |v: Vec<String>| if v.is_empty() { units.clone() } else { v };
            UserIdentity {
                uid,
                group_uids,
                details: UserDetails {
                    role_ids,
                    authorities: authorities.into(),
                    managed_group_ids: managed,
                    search_org_units: or_own(search),
                    data_org_units: or_own(data),
                    org_units: units,
                },
            }
        },
    ))
}

/// `InternalHibernateGenericStoreImpl#fetchCurrentUserGroupInfo`: the uids of the user's groups,
/// read from the database (Java caches them per user and invalidates the cache when groups or
/// memberships change). Empty when there is no such user.
pub async fn group_uids_by_uid(pool: &PgPool, uid: &str) -> Result<Vec<String>, sqlx::Error> {
    let Some(sql) = GROUPS_BY_UID_SQL.as_deref() else {
        return Err(sqlx::Error::Protocol("user mapping incomplete".into()));
    };
    let row: Option<(String, Vec<String>)> = sqlx::query_as(sqlx::AssertSqlSafe(sql.to_string()))
        .bind(uid)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|(_, groups)| groups).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_from_mappings() {
        assert_eq!(
            GROUPS_BY_UID_SQL.as_deref(),
            Some(
                "select u.uid, array(select g.uid from usergroupmembers m join usergroup g on \
                 g.usergroupid = m.usergroupid where m.userid = u.userinfoid) from userinfo u \
                 where u.uid = $1"
            )
        );
        let sql = IDENTITY_SQL.as_deref().unwrap();
        for part in [
            "array(select m.userroleid from userrolemembers m where m.userid = u.userinfoid)",
            "join userroleauthorities a on a.userroleid = m.userroleid",
            "join usergroupmanaged x on x.managedbygroupid = m.usergroupid",
            "from usermembership m join organisationunit g",
            "from userteisearchorgunits m join organisationunit g",
            "from userdatavieworgunits m join organisationunit g",
            "from userinfo u where u.username = $1",
        ] {
            assert!(sql.contains(part), "{part} in {sql}");
        }
    }
}
