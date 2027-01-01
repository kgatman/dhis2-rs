//! `GET /api/sharing` and `GET /api/sharing/search` (`SharingController`). What it refuses (an
//! unknown type or object, an object the user may not read) is Java's. For writing see
//! [`super::write`].

use dhis_core_model::java::json::string_literal;
use dhis_core_model::java::number::spring_integer;

use super::*;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/sharing", get(get_sharing))
        .route("/api/sharing/search", get(search))
}

/// `Pager.DEFAULT_PAGE_SIZE`
const PAGE_SIZE: i32 = 50;

async fn get_sharing(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    req: Request,
) -> Response {
    if !json_requested(&req) {
        return fallback("content negotiation");
    }
    let params = Params::parse(req.uri().query());
    let result = match (&params.all("type")[..], &params.all("id")[..]) {
        ([of], [uid]) => sharing(&state, &user, of, uid).await,
        _ => Err(NotPorted("sharing parameters")),
    };
    answer(result)
}

async fn search(
    State(state): State<Arc<AppState>>,
    Authenticated(user): Authenticated,
    req: Request,
) -> Response {
    if !json_requested(&req) {
        return fallback("content negotiation");
    }
    let params = Params::parse(req.uri().query());
    let max = match &params.all("pageSize")[..] {
        [] => Some(PAGE_SIZE),
        [max] => (spring_integer(max).ok())
            .map(|max| max.unwrap_or(PAGE_SIZE))
            .filter(|max| *max > 0),
        _ => None,
    };
    let result = match (&params.all("key")[..], max) {
        // an escape character, which Hibernate and PostgreSQL may see differently
        ([key], Some(max)) if !key.contains(['\\', '\0']) => found(&state, &user, key, max).await,
        _ => Err(NotPorted("sharing parameters")),
    };
    answer(result)
}

fn answer(result: Result<String, NotPorted>) -> Response {
    match result {
        Ok(json) => {
            let mut r = json_response(json);
            r.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            r
        }
        Err(NotPorted(reason)) => fallback(reason),
    }
}

/// An object of texts. Null is left out.
fn bean(members: &[(&str, Option<&str>)]) -> String {
    let members: Vec<String> = (members.iter())
        .filter_map(|(name, value)| Some(format!("\"{name}\":{}", string_literal((*value)?))))
        .collect();
    format!("{{{}}}", members.join(","))
}

/// `String#compareToIgnoreCase`
fn ignoring_case(s: &str) -> Vec<u16> {
    let single = |mut of: Box<dyn Iterator<Item = char>>, c: char| match (of.next(), of.next()) {
        (Some(mapped), None) => mapped,
        _ => c,
    };
    let fold = |c: char| {
        let upper = single(Box::new(c.to_uppercase()), c);
        single(Box::new(upper.to_lowercase()), upper)
    };
    let folded: String = s.chars().map(fold).collect();
    folded.encode_utf16().collect()
}

async fn sharing(
    state: &AppState,
    user: &CurrentUser,
    of: &str,
    uid: &str,
) -> Result<String, NotPorted> {
    let db = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let failed = |e: sqlx::Error| {
        tracing::warn!(error = %e, "sharing query failed");
        NotPorted("query failed")
    };
    let schema = registered::by_singular(of)
        .filter(|s| s.shareable)
        .ok_or(NotPorted("type without sharing"))?;
    let entity = hibernate::entity(&schema.klass).ok_or(NotPorted("not mapped"))?;
    let prep = prepare(user, schema, "displayName", "displayName")?;
    let column = |field| mapped_column(entity, field).ok_or(NotPorted("property mapping"));
    let creator = (entity.properties.get("createdBy")).and_then(|m| m.column.clone());
    let sql = format!(
        "select e.{}::text, {} from {} e where e.{} = $1",
        column("sharing")?,
        creator.map_or("null".into(), |c| format!(
            "(select u.uid from userinfo u where u.userinfoid = e.{c})"
        )),
        prep.table,
        prep.uid_col
    );
    let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(uid)
        .fetch_optional(db)
        .await
        .map_err(failed)?;
    let (sharing, creator) = row.ok_or(NotPorted("object not found"))?;
    let sharing = acl_sharing(sharing.as_deref()).ok_or(NotPorted("sharing"))?;
    if !dhis_acl::can_read(&prep.acl_user, schema, &sharing) {
        return Err(NotPorted("not allowed"));
    }

    let sql = format!(
        "select {} from {} e{} where e.{} = $1",
        prep.select_list(),
        prep.table,
        prep.sel.joins.concat(),
        prep.uid_col
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(uid)
        .fetch_optional(db)
        .await
        .map_err(failed)?
        .ok_or(NotPorted("object not found"))?;
    let json = (prep
        .rows_json(db, &[prep.cells(&row)?], "", None, true)
        .await?)
        .pop()
        .ok_or(NotPorted("no row"))?;
    let shown: Value = serde_json::from_str(&json).map_err(|_| NotPorted("display name"))?;
    let name = shown.get("displayName").and_then(Value::as_str);

    let can_make_public = dhis_acl::can_make_public(&prep.acl_user, schema);
    let public = sharing.public.as_deref().unwrap_or(match can_make_public {
        true => "rw------",
        false => dhis_acl::DEFAULT,
    });
    let creator_name = match &creator {
        Some(uid) => user_display_name(db, uid).await?,
        None => None,
    };
    let access = |uid: &str, name: &str, access: Option<&str>| {
        bean(&[
            ("id", Some(uid)),
            ("name", Some(name)),
            ("displayName", Some(name)),
            ("access", access),
        ])
    };
    let mut users = Vec::new();
    for (uid, a) in &sharing.users {
        if let Some(name) = user_display_name(db, uid).await? {
            users.push(access(uid, &name, a.as_deref()));
        }
    }
    let group_uids: Vec<&String> = sharing.user_groups.iter().map(|(uid, _)| uid).collect();
    let existing: Vec<String> = sqlx::query_scalar("select uid from usergroup where uid = any($1)")
        .bind(group_uids)
        .fetch_all(db)
        .await
        .map_err(failed)?;
    let mut groups = Vec::new();
    for (uid, a) in sharing
        .user_groups
        .iter()
        .filter(|(u, _)| existing.contains(u))
    {
        if let Some(name) = group_display_name(db, uid, &prep.locale).await? {
            groups.push((ignoring_case(&name), access(uid, &name, a.as_deref())));
        }
    }
    groups.sort_by(|a, b| a.0.cmp(&b.0));
    let groups: Vec<String> = groups.into_iter().map(|(_, group)| group).collect();

    let object = bean(&[
        ("id", Some(uid)),
        ("name", name),
        ("displayName", name),
        ("publicAccess", Some(public)),
    ]);
    Ok(format!(
        r#"{{"meta":{{"allowPublicAccess":{can_make_public}}},"object":{},"user":{},"userGroupAccesses":[{}],"userAccesses":[{}]}}}}"#,
        object.trim_end_matches('}'),
        bean(&[
            ("id", creator.as_deref()),
            ("name", creator_name.as_deref())
        ]),
        groups.join(","),
        users.join(",")
    ))
}

/// `getSharingUser` and `getSharingUserGroups`. Java shows every user here, but only the groups
/// that the current one may read.
async fn found(
    state: &AppState,
    user: &CurrentUser,
    key: &str,
    max: i32,
) -> Result<String, NotPorted> {
    let db = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let failed = |e: sqlx::Error| {
        tracing::warn!(error = %e, "sharing search failed");
        NotPorted("query failed")
    };
    let locale = translation_locale(user, "").ok_or(NotPorted("locale"))?;
    let locale = Locale::parse(&locale).map_err(|_| NotPorted("locale"))?;
    let like = format!("%{}%", key.to_lowercase());

    let users: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "select uid, concat(firstname, ' ', surname), username from userinfo \
         where (lower(firstname) || ' ' || lower(surname)) like $1 or lower(email) like $1 \
         or lower(username) like $1 order by surname, firstname, userinfoid limit $2",
    )
    .bind(&like)
    .bind(i64::from(max))
    .fetch_all(db)
    .await
    .map_err(failed)?;
    let users: Vec<String> = (users.iter())
        .map(|(uid, name, username)| {
            bean(&[
                ("id", Some(uid)),
                ("name", Some(name)),
                ("displayName", Some(name)),
                ("username", username.as_deref()),
            ])
        })
        .collect();

    let readable = if user.is_super() == Some(true) {
        "1=1".to_string()
    } else {
        let identity = (user.identity.as_ref()).ok_or(NotPorted("session identity unknown"))?;
        let entity = registered::by_singular("userGroup")
            .and_then(|s| hibernate::entity(&s.klass))
            .ok_or(NotPorted("not mapped"))?;
        let groups = dhis_db::users::group_uids_by_uid(db, &identity.uid)
            .await
            .map_err(|_| NotPorted("user groups"))?;
        dhis_query::gist::plan::sharing_condition("e", entity, &identity.uid, &groups)
            .ok_or(NotPorted("sharing filter"))?
    };
    let sql = format!(
        "select e.uid, e.name, e.translations::text from usergroup e \
         where ({readable}) and lower(e.name) like $1 order by e.name limit $2"
    );
    let found: Vec<(String, String, Option<String>)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(&like)
        .bind(i64::from(max))
        .fetch_all(db)
        .await
        .map_err(failed)?;
    let mut groups = Vec::new();
    for (uid, name, translations) in &found {
        let name = jsonb::translate(translations.as_deref(), &locale, "NAME", Some(name))
            .ok_or(NotPorted("group translations"))?;
        groups.push(bean(&[
            ("id", Some(uid)),
            ("name", name.as_deref()),
            ("displayName", name.as_deref()),
        ]));
    }
    Ok(format!(
        r#"{{"users":[{}],"userGroups":[{}]}}"#,
        users.join(","),
        groups.join(",")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_is_left_out() {
        assert_eq!(bean(&[("id", None)]), "{}");
        assert_eq!(
            bean(&[("id", Some("a")), ("access", None), ("name", Some("\"b\""))]),
            r#"{"id":"a","name":"\"b\""}"#
        );
    }

    #[test]
    fn the_case_does_not_matter() {
        assert_eq!(ignoring_case("Group É"), ignoring_case("gROUP é"));
        assert!(ignoring_case("a") < ignoring_case("B"));
    }
}
