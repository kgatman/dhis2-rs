//! `UserController`: the parameters of `GetUserObjectListParams` (`getAdditionalFilters`,
//! `modifyGetObjectList` and `UserPredicateSupplier`) as conditions on the rows of `GET /api/users`.
//!
//! `query` searches the first and last name, email and username here, not the name, code and id
//! as for other types. Any of `query`, `canManage`, `authSubset`, `manage`, `userOrgUnits`,
//! `orgUnitBoundary`, `ou`, `includeChildren` and `invitationStatus=EXPIRED` makes Java compare the
//! users with the current one: its roles, managed groups and organisation units as they were at
//! login. Only superusers are exempt from those (but for their organisation units), so such
//! requests of other users go to Java, as do `userOrgUnits=true`, `orgUnitBoundary` and `ou`:
//! `handleUserQueryParams` replaces the unit named by `ou` with those of the current user.

use dhis_core_model::java::time::system_tz_id;
use dhis_query::gist::plan::SqlParam;
use dhis_schema::hibernate::Entity;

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

/// The bound parameters.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct UserFilter {
    phone_number: Option<String>,
    last_login: Option<String>,
    inactive_months: Option<i32>,
    inactive_since: Option<String>,
    self_registered: bool,
    invited: bool,
    /// The parts of `UserPredicateSupplier` that hold for superusers.
    query: Option<String>,
    invitation_expired: bool,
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
    pub(crate) fn bind(params: &Params, superuser: bool) -> Result<Self, NotPorted> {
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
        if flag("userOrgUnits")? || single("orgUnitBoundary")?.is_some() || single("ou")?.is_some()
        {
            return Err(NotPorted("organisation units of the session"));
        }
        let query = single("query")?;
        let include_children = flag("includeChildren")?;
        let relative = [flag("canManage")?, flag("authSubset")?, flag("manage")?];
        let special =
            query.is_some() || include_children || invitation_expired || relative.contains(&true);
        if special && !superuser {
            return Err(NotPorted("users relative to the session's"));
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
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        *self == UserFilter::default()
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
        Ok(sql)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bind(query: &str, superuser: bool) -> Result<UserFilter, &'static str> {
        UserFilter::bind(&Params::parse(Some(query)), superuser).map_err(|e| e.0)
    }

    #[test]
    fn what_depends_on_the_session_goes_to_java() {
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
        for q in [
            "userOrgUnits=true",
            "orgUnitBoundary=TEI_SEARCH",
            "ou=Crp0OrgU001",
        ] {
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
