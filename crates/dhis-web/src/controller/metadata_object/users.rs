//! `UserController`: the parameters of `GetUserObjectListParams` (`getAdditionalFilters`,
//! `modifyGetObjectList` and `UserPredicateSupplier`) as conditions on the rows of `GET /api/users`.
//!
//! `query` searches the first and last name, email and username here, not the name, code and id
//! as for other types. `needsSpecialPredicates`: any of `query`, `canManage`, `authSubset`,
//! `manage`, `userOrgUnits`, `orgUnitBoundary`, `ou`, `includeChildren` and
//! `invitationStatus=EXPIRED` makes Java compare the users with the current one: its roles, managed
//! groups and organisation units as they were at login (`Identity::details`; unknown: Java).
//! Superusers are exempt, but for their organisation units.
//!
//! As in Java, an empty set does not restrict: who has no organisation units sees all users with
//! `userOrgUnits=true`. `ou` names a unit, but `handleUserQueryParams` replaces it with those of
//! the current user.

use dhis_core_model::java::time::system_tz_id;
use dhis_core_model::user::UserDetails;
use dhis_query::gist::plan::SqlParam;
use dhis_schema::hibernate::{Entity, MappedProperty, entity};

use super::{NotPorted, mapped_column};
use crate::params::Params;

/// The parameters of `GetUserObjectListParams` itself.
pub(crate) const PARAMS: [&str; 14] = [
    "phoneNumber",
    "canManage",
    "authSubset",
    "lastLogin",
    "inactiveMonths",
    "inactiveSince",
    "selfRegistered",
    "invitationStatus",
    "userOrgUnits",
    "orgUnitBoundary",
    "includeChildren",
    "ou",
    "manage",
    "query",
];

const USER_ROLE: &str = "org.hisp.dhis.user.UserRole";
const ORG_UNIT: &str = "org.hisp.dhis.organisationunit.OrganisationUnit";

/// The bound parameters. Empty collections do not restrict.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct UserFilter {
    phone_number: Option<String>,
    last_login: Option<String>,
    inactive_months: Option<i32>,
    inactive_since: Option<String>,
    self_registered: bool,
    invited: bool,
    // `UserPredicateSupplier`
    query: Option<String>,
    invitation_expired: bool,
    /// In one of these groups (`canManage`).
    managed_groups: Vec<i64>,
    /// No other authorities than these (`authSubset`).
    authorities: Vec<String>,
    /// None of these roles (`disjointRoles`), unless `keyCanGrantOwnUserAuthorityGroups`.
    disjoint_roles: Vec<i64>,
    org_units: Option<OrgUnits>,
}

#[derive(Debug, Clone, PartialEq)]
struct OrgUnits {
    /// The collection of the user to look in (`OU_PROPERTY_MAP`).
    property: &'static str,
    uids: Vec<String>,
    children: bool,
}

/// A date without a time (other forms are Java's to read).
fn date(v: &str) -> Option<String> {
    let b = v.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| -> Option<u32> {
        let s = &v[r];
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse().ok())?
    };
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    // the last days of a month are left to Java rather than checked
    (y >= 1900 && (1..=12).contains(&m) && (1..=28).contains(&d)).then(|| v.to_string())
}

impl UserFilter {
    pub(crate) fn bind(
        params: &Params,
        superuser: bool,
        session: Option<&UserDetails>,
    ) -> Result<Self, NotPorted> {
        let single = |name: &str| match params.all(name).as_slice() {
            [] => Ok(None),
            [v] => Ok(Some(*v)),
            _ => Err(NotPorted("repeated parameter")),
        };
        let flag = |name: &str| match single(name)? {
            None | Some("false") => Ok(false),
            Some("true") => Ok(true),
            Some(_) => Err(NotPorted("boolean parameter")),
        };
        let day = |name: &str| match single(name)? {
            None => Ok(None),
            Some(v) => date(v).map(Some).ok_or(NotPorted("date parameter")),
        };
        let (invited, invitation_expired) = match single("invitationStatus")? {
            None => (false, false),
            Some("ALL") => (true, false),
            Some("EXPIRED") => (false, true),
            Some(_) => return Err(NotPorted("invitation status")),
        };
        let months = match single("inactiveMonths")? {
            None => None,
            Some(v) => Some(
                v.parse::<i32>()
                    .ok()
                    .filter(|m| (0..=1200).contains(m) && v.bytes().all(|b| b.is_ascii_digit()))
                    .ok_or(NotPorted("integer parameter"))?,
            ),
        };
        // addOrganisationUnit (`ou`) sets the boundary, an explicit one replaces it
        let mut boundary = single("ou")?.map(|_| "DATA_CAPTURE");
        match single("orgUnitBoundary")? {
            None => {}
            Some(b @ ("DATA_CAPTURE" | "DATA_OUTPUT" | "TEI_SEARCH")) => boundary = Some(b),
            Some(_) => return Err(NotPorted("organisation unit boundary")),
        }
        if flag("userOrgUnits")? {
            boundary = Some("DATA_CAPTURE");
        }
        let query = single("query")?;
        let children = flag("includeChildren")?;
        let manage = flag("manage")?;
        let can_manage = flag("canManage")? || manage;
        let auth_subset = flag("authSubset")? || manage;
        let special = query.is_some()
            || can_manage
            || auth_subset
            || boundary.is_some()
            || children
            || invitation_expired;
        let mut filter = UserFilter::default();
        if special && (!superuser || boundary.is_some()) {
            let session = session
                .filter(|s| s.is_super() == superuser)
                .ok_or(NotPorted("details of the session's user not known"))?;
            if !superuser {
                if can_manage {
                    filter.managed_groups = session.managed_group_ids.clone();
                }
                if auth_subset {
                    filter.authorities = session.authorities.to_vec();
                }
                filter.disjoint_roles = session.role_ids.clone();
            }
            filter.org_units = boundary
                .map(|b| match b {
                    "DATA_OUTPUT" => ("dataViewOrganisationUnits", &session.data_org_units),
                    "TEI_SEARCH" => ("teiSearchOrganisationUnits", &session.search_org_units),
                    _ => ("organisationUnits", &session.org_units),
                })
                .filter(|(_, uids)| !uids.is_empty())
                .map(|(property, uids)| OrgUnits {
                    property,
                    uids: uids.clone(),
                    children,
                });
        }
        Ok(UserFilter {
            phone_number: single("phoneNumber")?.map(str::to_string),
            last_login: day("lastLogin")?,
            inactive_months: months,
            inactive_since: day("inactiveSince")?,
            self_registered: flag("selfRegistered")?,
            invited,
            // StringUtils#trimToNull: control characters and spaces
            query: query
                .map(|q| q.trim_matches(|c: char| c <= ' '))
                .filter(|q| !q.is_empty())
                .map(str::to_string),
            invitation_expired,
            ..filter
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        *self == UserFilter::default()
    }

    /// Whether `keyCanGrantOwnUserAuthorityGroups` matters.
    pub(crate) fn excludes_own_roles(&self) -> bool {
        !self.disjoint_roles.is_empty()
    }

    pub(crate) fn include_own_roles(&mut self) {
        self.disjoint_roles.clear();
    }

    /// The conditions on `e`, each with ` and ` before it; values are added to `params`.
    pub(crate) fn conditions(
        &self,
        user: &Entity,
        params: &mut Vec<SqlParam>,
    ) -> Result<String, NotPorted> {
        let col = |f: &str| {
            mapped_column(user, f)
                .map(|c| format!("e.{c}"))
                .ok_or(NotPorted("user column"))
        };
        // `exists (<rows of the join table m that belong to e> <more>)`
        let pk = &user.id.as_ref().ok_or(NotPorted("user id"))?.column;
        let member = |property: &str, joins: &str, more: &str| {
            let (table, key, _) = join(user.properties.get(property))?;
            Ok::<_, NotPorted>(format!(
                "exists (select 1 from {table} m{joins} where m.{key} = e.{pk} and {more})"
            ))
        };
        let element = |property: &str| Ok::<_, NotPorted>(join(user.properties.get(property))?.2);
        let ids = |v: &[i64]| v.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let mut sql = String::new();
        let mut bind = |v: &str| {
            params.push(SqlParam::Text(v.to_string()));
            format!("${}", params.len())
        };
        // createCalendarInstance() starts at midnight; `timestamp` columns hold the time of the server's zone
        let now = format!(
            "(now() at time zone '{}')",
            system_tz_id().replace('\'', "")
        );
        if let Some(v) = &self.phone_number {
            sql += &format!(" and {} = {}", col("phoneNumber")?, bind(v));
        }
        let last_login = col("lastLogin")?;
        if let Some(v) = &self.last_login {
            sql += &format!(" and {last_login} >= {}::timestamp", bind(v));
        }
        if let Some(m) = self.inactive_months {
            sql += &format!(" and {last_login} < date_trunc('day', {now}) - interval '{m} months'");
        } else if let Some(v) = &self.inactive_since {
            sql += &format!(" and {last_login} < {}::timestamp", bind(v));
        }
        if self.self_registered {
            sql += &format!(" and {} = true", col("selfRegistered")?);
        }
        if self.invited {
            sql += &format!(" and {} = true", col("invitation")?);
        }
        if let Some(q) = &self.query {
            if !q.is_ascii() {
                return Err(NotPorted("locale-dependent lower case"));
            }
            let key = bind(&format!("%{}%", q.to_ascii_lowercase()));
            sql += &format!(
                " and (lower({} || ' ' || {}) like {key} or lower({}) like {key} or lower({}) like {key})",
                col("firstName")?,
                col("surname")?,
                col("email")?,
                col("username")?,
            );
        }
        if self.invitation_expired {
            let expiry = col("restoreExpiry")?;
            sql += &format!(
                " and {} = true and {} is not null and {expiry} < {now}",
                col("invitation")?,
                col("restoreToken")?,
            );
        }
        if !self.managed_groups.is_empty() {
            let groups = format!(
                "m.{} in ({})",
                element("groups")?,
                ids(&self.managed_groups)
            );
            sql += &format!(" and {}", member("groups", "", &groups)?);
        }
        if !self.authorities.is_empty() {
            let auths = bind(&self.authorities.join(SEPARATOR));
            let role = entity(USER_ROLE).ok_or(NotPorted("role mapping"))?;
            let (table, key, authority) = join(role.properties.get("authorities"))?;
            let joins = format!(" join {table} a on a.{key} = m.{}", element("userRoles")?);
            let more = format!("a.{authority} <> all (string_to_array({auths}, e'\\x1f'))");
            sql += &format!(" and not {}", member("userRoles", &joins, &more)?);
        }
        if !self.disjoint_roles.is_empty() {
            let roles = format!(
                "m.{} in ({})",
                element("userRoles")?,
                ids(&self.disjoint_roles)
            );
            sql += &format!(" and not {}", member("userRoles", "", &roles)?);
        }
        if let Some(units) = &self.org_units {
            let unit = entity(ORG_UNIT).ok_or(NotPorted("unit mapping"))?;
            let missing = || NotPorted("unit column");
            let table = unit.table.as_deref().ok_or_else(missing)?;
            let id = &unit.id.as_ref().ok_or_else(missing)?.column;
            let uid = mapped_column(unit, "uid").ok_or_else(missing)?;
            let path = mapped_column(unit, "path").ok_or_else(missing)?;
            let own = bind(&units.uids.join(SEPARATOR));
            // units deleted since the login do not count, and none left does not restrict
            let own = format!(
                "(select x.{uid} from {table} x where x.{uid} = any (string_to_array({own}, e'\\x1f')))"
            );
            let joins = format!(" join {table} o on o.{id} = m.{}", element(units.property)?);
            let more = if units.children {
                format!("exists (select 1 from {own} y where o.{path} like '%/' || y.{uid} || '%')")
            } else {
                format!("o.{uid} in {own}")
            };
            sql += &format!(
                " and (not exists {own} or {})",
                member(units.property, &joins, &more)?
            );
        }
        Ok(sql)
    }
}

/// Between the values of an array sent as one text: neither uids nor authorities hold it.
const SEPARATOR: &str = "\u{1f}";

/// The join table of a collection, its owner's key column and its element column.
fn join(p: Option<&MappedProperty>) -> Result<(&str, &str, &str), NotPorted> {
    p.and_then(|p| {
        Some((
            p.table.as_deref()?,
            p.key_column.as_deref()?,
            p.element_column.as_deref()?,
        ))
    })
    .ok_or(NotPorted("join table of a user"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bind(query: &str, superuser: bool) -> Result<UserFilter, &'static str> {
        UserFilter::bind(&Params::parse(Some(query)), superuser, None).map_err(|e| e.0)
    }

    fn details(authority: &str) -> UserDetails {
        UserDetails {
            role_ids: vec![7],
            authorities: vec![authority.to_string()].into(),
            managed_group_ids: vec![8, 9],
            org_units: vec!["OU".into()],
            search_org_units: vec!["SEARCH".into()],
            data_org_units: vec![],
        }
    }

    #[test]
    fn without_the_session_details_to_java() {
        for q in [
            "query=a",
            "query=",
            "manage=true",
            "canManage=true",
            "authSubset=true",
            "includeChildren=true",
            "invitationStatus=EXPIRED",
        ] {
            assert!(bind(q, false).is_err(), "{q}");
            assert!(bind(q, true).is_ok(), "{q}");
        }
        for q in ["userOrgUnits=true", "orgUnitBoundary=TEI_SEARCH", "ou=x"] {
            assert!(bind(q, true).is_err(), "{q}");
        }
        for q in [
            "phoneNumber=1",
            "manage=false",
            "selfRegistered=true",
            "inactiveMonths=3",
        ] {
            assert!(bind(q, false).is_ok(), "{q}");
        }
        // the authorities of this request are not those of the session
        let p = Params::parse(Some("query=a"));
        assert!(UserFilter::bind(&p, false, Some(&details("ALL"))).is_err());
    }

    #[test]
    fn relative_to_the_session() {
        let with = |q: &str, authority: &str| {
            let p = Params::parse(Some(q));
            UserFilter::bind(&p, authority == "ALL", Some(&details(authority))).unwrap()
        };
        let f = with("manage=true", "F_A");
        assert_eq!(
            (&f.managed_groups[..], &f.disjoint_roles[..]),
            (&[8, 9][..], &[7][..])
        );
        assert_eq!(f.authorities, ["F_A"]);
        // Superusers are exempt, but for their units
        assert!(with("manage=true", "ALL").is_empty());
        let unit = |q: &str| {
            let u = with(q, "ALL").org_units?;
            Some((u.property, u.uids.join(","), u.children))
        };
        let own = ("organisationUnits", "OU".to_string(), false);
        assert_eq!(unit("userOrgUnits=true"), Some(own.clone()));
        assert_eq!(unit("ou=other"), Some(own.clone()));
        assert_eq!(
            unit("userOrgUnits=true&orgUnitBoundary=TEI_SEARCH"),
            Some(own)
        );
        assert_eq!(
            unit("ou=other&orgUnitBoundary=TEI_SEARCH&includeChildren=true"),
            Some(("teiSearchOrganisationUnits", "SEARCH".into(), true))
        );
        // none: no restriction
        assert_eq!(unit("orgUnitBoundary=DATA_OUTPUT"), None);
        assert_eq!(unit("includeChildren=true"), None);
    }

    #[test]
    fn values() {
        assert_eq!(
            bind("query=%20Ab%20", true).unwrap().query.as_deref(),
            Some("Ab")
        );
        assert!(bind("query=%20", true).unwrap().is_empty());
        for q in [
            "lastLogin=2020-13-01",
            "lastLogin=x",
            "inactiveMonths=-1",
            "invitationStatus=NONE",
        ] {
            assert!(bind(q, true).is_err(), "{q}");
        }
    }
}
