//! `AbstractFullReadOnlyController#getObjectListInternal` for the requests the `GistBridge`
//! leaves to the metadata query engine (`QueryService`): the rows are planned by
//! [`dhis_query::metadata`], rendered like `getObject`'s and written as `StreamingJsonRoot`
//! (`{"pager":{...},"<collection>":[...]}`).

use axum::response::Response;
use dhis_auth::CurrentUser;
use dhis_query::gist::plan::SqlParam;
use dhis_query::metadata::memory::MemoryPlan;
use dhis_query::metadata::{self, ListQuery};
use dhis_schema::hibernate;
use dhis_schema::registered::RegisteredSchema;
use http::{HeaderValue, header};

use super::{NotPorted, Prepared, RequestParts, default_objects, prepare};
use crate::AppState;
use crate::http::json_response;
use crate::http::paths::api_path;

/// The bound `GetObjectListParams`.
pub(crate) struct ListRequest {
    /// `getFieldsJsonList()`.
    pub fields: String,
    /// The `filter` values joined with commas (`setFilter(String)`).
    pub filter: String,
    /// The `order` values.
    pub orders: Vec<String>,
    /// `query`, unless empty.
    pub query: Option<String>,
    pub any: bool,
    pub paging: bool,
    pub page: i32,
    pub page_size: i32,
    /// The parameters of `GetUserObjectListParams`.
    pub users: super::users::UserFilter,
    /// `defaults=EXCLUDE`.
    pub exclude_defaults: bool,
    /// The list as CSV; `fields` are those of its columns.
    pub csv: Option<super::csv::Csv>,
}

/// `Pager.DEFAULT_PAGE_SIZE`.
const DEFAULT_PAGE_SIZE: i32 = 50;

fn bind<'q>(
    mut q: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    params: &'q [SqlParam],
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    for p in params {
        q = match p {
            SqlParam::Text(s) => q.bind(s.as_str()),
            SqlParam::Double(d) => q.bind(*d),
            SqlParam::Int(i) => q.bind(*i),
            SqlParam::Long(l) => q.bind(*l),
            SqlParam::Bool(b) => q.bind(*b),
        };
    }
    q
}

/// `PagerUtils.pageCollection`: a page past the end holds the last object.
fn page_of(ids: &[i64], offset: usize, limit: usize) -> &[i64] {
    let offset = if offset >= ids.len() {
        ids.len().saturating_sub(1)
    } else {
        offset
    };
    &ids[offset..offset.saturating_add(limit).min(ids.len())]
}

/// The ids of the rows the database part returns that pass the in-memory filters.
async fn memory_matches(
    db: &sqlx::PgPool,
    prep: &Prepared<'_>,
    plan: &metadata::Plan,
    memory: &MemoryPlan,
    id: &str,
) -> Result<Vec<i64>, NotPorted> {
    let columns: Vec<String> = memory
        .columns
        .iter()
        .map(|c| format!(", {c}::text"))
        .collect();
    let sql = format!(
        "select e.{id}::bigint{} from {} e{} where {} order by {}",
        columns.concat(),
        prep.table,
        plan.join_sql,
        plan.where_sql,
        plan.order_sql
    );
    let rows = bind(sqlx::query(sqlx::AssertSqlSafe(sql)), &plan.params)
        .fetch_all(db)
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "metadata filter query failed");
            NotPorted("query failed")
        })?;
    let bad = NotPorted("filtered value not reproduced");
    let mut ids = Vec::new();
    for row in &rows {
        let values = (1..=memory.columns.len())
            .map(|i| sqlx::Row::try_get::<Option<String>, _>(row, i))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| bad)?;
        if memory.matches(&values, &prep.locale).ok_or(bad)? {
            ids.push(sqlx::Row::try_get::<i64, _>(row, 0).map_err(|_| bad)?);
        }
    }
    Ok(ids)
}

pub(crate) async fn object_list(
    state: &AppState,
    user: &CurrentUser,
    req: &RequestParts,
    schema: &'static RegisteredSchema,
    list: &ListRequest,
) -> Result<Response, NotPorted> {
    let db = state.db.as_ref().ok_or(NotPorted("no database"))?;
    let prep = prepare(user, schema, &list.fields, &list.fields)?;
    let entity = hibernate::entity(&schema.klass).ok_or(NotPorted("not mapped"))?;
    // UserSettings#getUserDbLocale, as Locale#toString
    let db_locale = prep.locale.to_string();
    let filters = metadata::split_filters(&list.filter);
    // getSharingPredicates: the groups come from getCurrentUserGroupInfo (the database, through
    // a cache invalidated on membership changes), not from the session
    let groups = if prep.acl_user.superuser {
        Vec::new()
    } else {
        dhis_db::users::group_uids_by_uid(db, prep.acl_user.uid)
            .await
            .map_err(|_| NotPorted("user groups"))?
    };
    let sharing_user = (!prep.acl_user.superuser).then_some((prep.acl_user.uid, &groups[..]));
    let mut plan = metadata::plan(&ListQuery {
        schema,
        entity,
        filters: &filters,
        query: list.query.as_deref(),
        orders: &list.orders,
        any: list.any,
        db_locale: &db_locale,
        sharing_user,
    })
    .map_err(|e| NotPorted(e.0))?;

    if !list.users.is_empty() {
        if list.any {
            return Err(NotPorted("user parameters with rootJunction=OR"));
        }
        let mut users = list.users.clone();
        if users.excludes_own_roles()
            && dhis_db::settings::system_settings(db)
                .await
                .map_err(|_| NotPorted("system settings"))?
                .system_bool("keyCanGrantOwnUserAuthorityGroups")
        {
            users.include_own_roles();
        }
        let conditions = users.conditions(entity, &mut plan.params)?;
        plan.where_sql = format!("({}){conditions}", plan.where_sql);
    }

    // GetObjectListParams#getPagination
    let paging = if list.paging {
        if list.page_size < 1 {
            return Err(NotPorted("page size below 1"));
        }
        let first = i64::from(list.page.max(1) - 1) * i64::from(list.page_size);
        let first = i32::try_from(first).map_err(|_| NotPorted("int overflow of the offset"))?;
        Some((first, list.page_size))
    } else {
        None
    };
    let (sql, params, matches) = match &plan.memory {
        None => {
            let mut sql = format!(
                "select {} from {} e{}{} where {} order by {}",
                prep.select_list(),
                prep.table,
                prep.sel.joins.concat(),
                plan.join_sql,
                plan.where_sql,
                plan.order_sql
            );
            if let Some((first, size)) = paging {
                sql.push_str(&format!(" limit {size} offset {first}"));
            }
            (sql, &plan.params[..], None)
        }
        Some(memory) => {
            // the ids that pass the in-memory filters, in order; then the rows of the page
            let id = &entity.id.as_ref().ok_or(NotPorted("id"))?.column;
            let ids = memory_matches(db, &prep, &plan, memory, id).await?;
            let page = match paging {
                Some((first, size)) => page_of(&ids, first as usize, size as usize),
                None => &ids[..],
            };
            let list: Vec<String> = page.iter().map(i64::to_string).collect();
            let array = format!("'{{{}}}'::bigint[]", list.join(","));
            let sql = format!(
                "select {} from {} e{} where e.{id} = any({array}) order by array_position({array}, e.{id}::bigint)",
                prep.select_list(),
                prep.table,
                prep.sel.joins.concat(),
            );
            (sql, &[][..], Some(ids.len() as i64))
        }
    };
    // SQL from mapping identifiers and validated literals; values are bound
    let rows = bind(sqlx::query(sqlx::AssertSqlSafe(sql)), params)
        .fetch_all(db)
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "metadata list query failed");
            NotPorted("query failed")
        })?;
    let total = if paging.is_none() || list.csv.is_some() {
        None
    } else if matches.is_some() {
        matches
    } else {
        let sql = format!(
            "select count(*) from {} e{} where {}",
            prep.table, plan.join_sql, plan.where_sql
        );
        let row = bind(sqlx::query(sqlx::AssertSqlSafe(sql)), &plan.params)
            .fetch_one(db)
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "metadata count query failed");
                NotPorted("count failed")
            })?;
        Some(sqlx::Row::try_get::<i64, _>(&row, 0).map_err(|_| NotPorted("count"))?)
    };
    let defaults = if list.exclude_defaults {
        Some(default_objects(db).await?)
    } else {
        None
    };

    let api = api_path(&req.headers, &req.original_path);
    let mut page = Vec::with_capacity(rows.len());
    for row in &rows {
        let cells = prep.cells(row)?;
        // DefaultQueryService#removeDefaultObject: after paging, so pages can be short
        if !prep.is_default(&cells, defaults.as_ref()) {
            page.push(cells);
        }
    }
    drop(rows);
    let items = prep
        .rows_json(db, &page, &api, defaults.as_ref(), false)
        .await?;

    if let Some(csv) = &list.csv {
        let mut r = crate::http::json_text_response(csv.write(&items)?);
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/csv;charset=UTF-8"),
        );
        return Ok(r);
    }

    let mut out = String::from("{");
    if let Some(total) = total {
        // no links for a type without an endpoint
        let endpoint = schema.relative_api_endpoint.as_deref().map(|e| {
            let suffix = content_type_suffix(&req.original_path);
            format!("{api}{e}{suffix}")
        });
        let parameters =
            parameters_string(req.query.as_deref()).ok_or(NotPorted("request parameters"))?;
        out.push_str("\"pager\":");
        out.push_str(&pager_json(
            list.page,
            total,
            list.page_size,
            endpoint.as_deref(),
            &parameters,
        ));
        out.push(',');
    }
    let collection = schema
        .collection_name
        .as_deref()
        .unwrap_or(schema.plural.as_str());
    out.push_str(&serde_json::to_string(collection).map_err(|_| NotPorted("name"))?);
    out.push_str(":[");
    out.push_str(&items.join(","));
    out.push_str("]}");
    let mut r = json_response(out);
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, private"),
    );
    Ok(r)
}

/// `DefaultLinkService#getContentTypeSuffix`: from the first `.` of the request URI's last
/// segment.
fn content_type_suffix(request_uri: &str) -> &str {
    let last = request_uri
        .rfind('/')
        .map_or(request_uri, |i| &request_uri[i..]);
    last.find('.').map_or("", |i| &last[i..])
}

/// `new Pager(page, total, pageSize)` with `generatePagerLinks`, as the static JSON mapper writes
/// it (`page`, `total`, `pageSize`, `nextPage`, `prevPage`, `pageCount`; nulls left out).
fn pager_json(
    page: i32,
    total: i64,
    page_size: i32,
    endpoint: Option<&str>,
    parameters: &str,
) -> String {
    let total = total.max(0);
    let page_size = page_size.max(1);
    let page_count = (total as f64 / f64::from(page_size)).ceil() as i32;
    let page = page.min(page_count).max(1);
    let size = if page_size == DEFAULT_PAGE_SIZE {
        String::new()
    } else {
        format!("&pageSize={page_size}")
    };
    let amp = |p: &str| {
        if p.is_empty() {
            String::new()
        } else {
            format!("&{p}")
        }
    };
    let next = endpoint
        .filter(|_| page < page_count)
        .map(|endpoint| format!("{endpoint}?page={}{size}{}", page + 1, amp(parameters)));
    let prev = endpoint.filter(|_| page > 1).map(|endpoint| {
        if page - 1 == 1 {
            if page_size == DEFAULT_PAGE_SIZE {
                if parameters.is_empty() {
                    endpoint.to_string()
                } else {
                    format!("{endpoint}?{parameters}")
                }
            } else {
                format!("{endpoint}?pageSize={page_size}{}", amp(parameters))
            }
        } else {
            format!("{endpoint}?page={}{size}{}", page - 1, amp(parameters))
        }
    });
    let mut s = format!("{{\"page\":{page},\"total\":{total},\"pageSize\":{page_size}");
    let quote = |v: &str| serde_json::to_string(v).unwrap_or_default();
    if let Some(n) = next {
        s.push_str(&format!(",\"nextPage\":{}", quote(&n)));
    }
    if let Some(p) = prev {
        s.push_str(&format!(",\"prevPage\":{}", quote(&p)));
    }
    s.push_str(&format!(",\"pageCount\":{page_count}}}"));
    s
}

/// Tomcat's form decoding of one query component (`+` is a space); `None` for a malformed escape
/// or bytes that are no UTF-8 (Tomcat's handling of those is not reproduced).
fn tomcat_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = |c: u8| (c as char).to_digit(16);
                let hi = hex(*b.get(i + 1)?)?;
                let lo = hex(*b.get(i + 2)?)?;
                out.push((hi * 16 + lo) as u8);
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// `URLEncoder.encode(s, UTF-8)`.
fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &c in s.as_bytes() {
        match c {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-' | b'*' | b'_' => {
                out.push(c as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{c:02X}")),
        }
    }
    out
}

/// `DefaultLinkService#getParametersString`: every parameter but `page` and `pageSize`, names in
/// the order of the `HashMap` that `getParameterValuesMap` collects them into, values in request
/// order, form-encoded. `None` where Tomcat's parsing is not reproduced.
fn parameters_string(query: Option<&str>) -> Option<String> {
    let mut params: Vec<(String, Vec<String>)> = Vec::new();
    for part in query.unwrap_or("").split('&') {
        if part.is_empty() {
            continue;
        }
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        let name = tomcat_decode(name)?;
        let value = tomcat_decode(value)?;
        if name.is_empty() {
            return None;
        }
        match params.iter_mut().find(|(n, _)| *n == name) {
            Some((_, vs)) => vs.push(value),
            None => params.push((name, vec![value])),
        }
    }
    let order = dhis_core_model::java::hash::hash_set_order(
        params.iter().map(|(n, _)| n.as_str()),
        dhis_core_model::java::hash::Construction::Default,
    )?;
    let mut out = String::new();
    for name in order {
        if name == "page" || name == "pageSize" {
            continue;
        }
        let (_, values) = params.iter().find(|(n, _)| n == name)?;
        for v in values {
            if !out.is_empty() {
                out.push('&');
            }
            out.push_str(&url_encode(name));
            out.push('=');
            out.push_str(&url_encode(v));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pager_like_java() {
        // measured: /api/constants?fields=id,name&pageSize=2&page=2&query=Corpus (60 matches)
        let e = "http://localhost:8081/api/constants";
        let p = parameters_string(Some("fields=id,name&pageSize=2&page=2&query=Corpus")).unwrap();
        assert_eq!(p, "query=Corpus&fields=id%2Cname");
        assert_eq!(
            pager_json(2, 60, 2, Some(e), &p),
            "{\"page\":2,\"total\":60,\"pageSize\":2,\
             \"nextPage\":\"http://localhost:8081/api/constants?page=3&pageSize=2&query=Corpus&fields=id%2Cname\",\
             \"prevPage\":\"http://localhost:8081/api/constants?pageSize=2&query=Corpus&fields=id%2Cname\",\
             \"pageCount\":30}"
        );
        assert_eq!(
            pager_json(99, 60, 2, Some(e), &p),
            "{\"page\":30,\"total\":60,\"pageSize\":2,\
             \"prevPage\":\"http://localhost:8081/api/constants?page=29&pageSize=2&query=Corpus&fields=id%2Cname\",\
             \"pageCount\":30}"
        );
        assert_eq!(
            pager_json(1, 0, 2, Some(e), ""),
            "{\"page\":1,\"total\":0,\"pageSize\":2,\"pageCount\":0}"
        );
    }

    #[test]
    fn pages_like_pager_utils() {
        let ids = [1, 2, 3];
        assert_eq!(page_of(&ids, 0, 2), [1, 2]);
        assert_eq!(page_of(&ids, 2, 2), [3]);
        assert_eq!(page_of(&ids, 50, 2), [3]);
        assert!(page_of(&[], 50, 2).is_empty());
    }

    #[test]
    fn parameters_like_tomcat_and_url_encoder() {
        assert_eq!(
            parameters_string(Some("filter=name:like:a+b&filter=x%2Ay&q")).unwrap(),
            "filter=name%3Alike%3Aa+b&filter=x*y&q="
        );
        assert!(parameters_string(Some("x=%zz")).is_none());
        assert_eq!(content_type_suffix("/api/constants.json"), ".json");
        assert_eq!(content_type_suffix("/api/constants"), "");
    }
}
