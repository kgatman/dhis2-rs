//! `DefaultDataEntryService` and `HibernateDataEntryStore`: data values of one data set.
//!
//! Only what Java stores completely is stored here (ADR 0011). What Java refuses, or stores in
//! part, is [`Refused`]: Java then says why.

use std::collections::HashSet;

use dhis_core_model::java::time::{SYSTEM_TZ, SYSTEM_TZ_ID};
use jiff::Timestamp;
use sqlx::{AssertSqlSafe, PgConnection};

use crate::period::Period;
use crate::value_type::{is_valid, length, normalized};

const DAY: f64 = 86_400_000.0;
const MAX_COMMENT: usize = 5000;

/// Why Java has to answer.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused(pub &'static str);

type Result<T> = std::result::Result<T, Refused>;

fn db(e: sqlx::Error) -> Refused {
    tracing::warn!(error = %e, "data entry query failed");
    Refused("database")
}

/// What the rules ask about the user.
#[derive(Debug)]
pub struct User<'a> {
    pub username: &'a str,
    pub uid: &'a str,
    pub group_uids: &'a [String],
    pub is_super: bool,
    /// `F_EDIT_EXPIRED`
    pub may_edit_expired: bool,
}

/// `DataEntryValue`, its ids decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Value {
    pub data_element: String,
    pub org_unit: String,
    pub category_option_combo: String,
    pub attribute_option_combo: String,
    pub period: Period,
    pub value: Option<String>,
    pub comment: Option<String>,
    pub follow_up: Option<bool>,
    pub deleted: Option<bool>,
}

impl Value {
    fn is_deleted(&self) -> bool {
        self.deleted == Some(true)
    }

    fn key(&self) -> [&str; 5] {
        [
            &self.data_element,
            &self.org_unit,
            &self.category_option_combo,
            &self.attribute_option_combo,
            &self.period.iso,
        ]
    }

    /// `DataValueKey#toDeletedValue`
    pub fn to_deleted(mut self) -> Self {
        (self.value, self.comment, self.follow_up) = (None, None, None);
        self.deleted = Some(true);
        self
    }
}

pub async fn default_option_combo(db_: &mut PgConnection) -> Result<String> {
    sqlx::query_scalar("select uid from categoryoptioncombo where name = 'default'")
        .fetch_one(db_)
        .await
        .map_err(db)
}

/// `getCategoryComboAocIdMapping`: the combo with exactly these options.
pub async fn option_combo(
    db_: &mut PgConnection,
    category_combo: &str,
    options: &[String],
) -> Result<String> {
    let found: Vec<String> = sqlx::query_scalar(
        "select coc.uid from categorycombo cc \
         join categorycombos_optioncombos using (categorycomboid) \
         join categoryoptioncombo coc using (categoryoptioncomboid) \
         join categoryoptioncombos_categoryoptions using (categoryoptioncomboid) \
         join categoryoption co using (categoryoptionid) \
         where cc.uid = $1 group by coc.uid \
         having array_agg(distinct co.uid::text order by co.uid::text) \
              = (select array_agg(o order by o) from unnest($2::text[]) o)",
    )
    .bind(category_combo)
    .bind(options)
    .fetch_all(db_)
    .await
    .map_err(db)?;
    match <[String; 1]>::try_from(found) {
        Ok([uid]) => Ok(uid),
        Err(_) => Err(Refused("data value: category options")),
    }
}

/// `decodeGroupKeepUnspecified`: what is not given stays as it is.
pub async fn keep_unspecified(db_: &mut PgConnection, v: &mut Value) -> Result<()> {
    type Stored = (Option<String>, Option<String>, Option<bool>, bool);
    let stored: Option<Stored> = sqlx::query_as(
        "select value, comment, followup, deleted from datavalue \
         where dataelementid = (select dataelementid from dataelement where uid = $1) \
           and sourceid = (select organisationunitid from organisationunit where uid = $2) \
           and categoryoptioncomboid = (select categoryoptioncomboid from categoryoptioncombo where uid = $3) \
           and attributeoptioncomboid = (select categoryoptioncomboid from categoryoptioncombo where uid = $4) \
           and periodid = (select periodid from period where iso = $5) for update",
    )
    .bind(&v.data_element)
    .bind(&v.org_unit)
    .bind(&v.category_option_combo)
    .bind(&v.attribute_option_combo)
    .bind(&v.period.iso)
    .fetch_optional(db_)
    .await
    .map_err(db)?;
    if let Some((value, comment, follow_up, deleted)) = stored {
        v.value = v.value.take().or(value);
        v.comment = v.comment.take().or(comment);
        v.follow_up = v.follow_up.or(follow_up);
        if v.value.is_none() {
            v.deleted = v.deleted.or(Some(deleted));
        }
    }
    Ok(())
}

/// The values by column, as the queries take them.
struct Columns<'a> {
    data_elements: Vec<&'a str>,
    org_units: Vec<&'a str>,
    category: Vec<&'a str>,
    attribute: Vec<&'a str>,
    periods: Vec<&'a str>,
    starts: Vec<String>,
    ends: Vec<String>,
}

impl<'a> Columns<'a> {
    fn of(values: &'a [Value]) -> Self {
        let column = |f: fn(&Value) -> &str| values.iter().map(f).collect();
        Self {
            data_elements: column(|v| &v.data_element),
            org_units: column(|v| &v.org_unit),
            category: column(|v| &v.category_option_combo),
            attribute: column(|v| &v.attribute_option_combo),
            periods: column(|v| &v.period.iso),
            starts: values.iter().map(|v| v.period.start.to_string()).collect(),
            ends: values.iter().map(|v| v.period.end.to_string()).collect(),
        }
    }
}

/// `generateNullSafeSQlQueryForSharingCheck`, with the user's uid as `$1`, the ids of their
/// groups as `$2` and the access as `$3`.
pub fn sharing_sql(s: &str) -> String {
    format!(
        "coalesce({s}->>'owner' is null or {s}->>'owner' = $1 \
         or {s}->>'public' like $3 or {s}->>'public' is null \
         or (jsonb_has_user_id({s}, $1) = true and jsonb_check_user_access({s}, $1, $3) = true) \
         or ($2 <> '{{}}' and jsonb_has_user_group_ids({s}, $2) = true \
             and jsonb_check_user_groups_access({s}, $3, $2) = true), false)"
    )
}

/// The user's groups as `sharing_sql` takes them.
pub fn group_array(group_uids: &[String]) -> String {
    format!("{{{}}}", group_uids.join(","))
}

/// Everything `upsertGroup` and `deleteValue` do but the audit. The values are those stored then.
/// The data set is found if all data elements are in the same one only.
pub async fn store(
    tx: &mut PgConnection,
    user: &User<'_>,
    force: bool,
    data_set: Option<&str>,
    values: &[Value],
) -> Result<Vec<Value>> {
    if values.is_empty() {
        return Err(Refused("data values: none"));
    }
    let columns = Columns::of(values);
    let data_set = match data_set {
        Some(uid) => uid.to_string(),
        None => only_data_set(tx, &columns).await?,
    };
    if !user.is_super {
        check_access(tx, user, &data_set, &columns).await?;
    }
    let only_deletions = values.iter().all(Value::is_deleted);
    let skips = force && user.is_super;
    if !skips || !only_deletions {
        check_keys(tx, &data_set, values, &columns).await?;
    }
    if !skips {
        check_time(tx, user, &data_set, values, &columns).await?;
    }
    let values = check_values(tx, values).await?;
    write(tx, user, &values).await?;
    Ok(values)
}

/// `autoTargetDataSet`
async fn only_data_set(tx: &mut PgConnection, columns: &Columns<'_>) -> Result<String> {
    let found: Vec<String> = sqlx::query_scalar(
        "select distinct ds.uid from dataelement de join datasetelement using (dataelementid) \
         join dataset ds using (datasetid) where de.uid = any($1) limit 2",
    )
    .bind(&columns.data_elements)
    .fetch_all(tx)
    .await
    .map_err(db)?;
    match <[String; 1]>::try_from(found) {
        Ok([uid]) => Ok(uid),
        Err(_) => Err(Refused("data value: which data set")),
    }
}

/// `validateUserAccess`
async fn check_access(
    tx: &mut PgConnection,
    user: &User<'_>,
    data_set: &str,
    columns: &Columns<'_>,
) -> Result<()> {
    let sql = format!(
        "select exists (select 1 from dataset ds where ds.uid = $4 and {}) \
         and not exists (select 1 from organisationunit ou where ou.uid = any($5) and not exists ( \
             select 1 from usermembership join userinfo u using (userinfoid) \
             join organisationunit own using (organisationunitid) \
             where u.uid = $1 and (ou.path = own.path or ou.path like own.path || '/%'))) \
         and not exists (select 1 from categoryoptioncombo coc \
             join categoryoptioncombos_categoryoptions using (categoryoptioncomboid) \
             join categoryoption co using (categoryoptionid) \
             where coc.uid = any($6) and not {})",
        sharing_sql("ds.sharing"),
        sharing_sql("co.sharing"),
    );
    let combos: Vec<&str> = [&columns.category[..], &columns.attribute[..]].concat();
    let may: bool = sqlx::query_scalar(AssertSqlSafe(sql))
        .bind(user.uid)
        .bind(group_array(user.group_uids))
        .bind("___w____")
        .bind(data_set)
        .bind(&columns.org_units)
        .bind(combos)
        .fetch_one(tx)
        .await
        .map_err(db)?;
    may.then_some(()).ok_or(Refused("data value: access"))
}

/// `validateKeyConsistency`
async fn check_keys(
    tx: &mut PgConnection,
    data_set: &str,
    values: &[Value],
    columns: &Columns<'_>,
) -> Result<()> {
    let row: Option<(String, bool)> = sqlx::query_as(
        "with ds as (select * from dataset where uid = $1), \
         v as (select distinct * from unnest($2::text[], $3::text[], $4::text[], $5::text[]) v(de, ou, coc, aoc)) \
         select pt.name, not exists (select 1 from v where \
           not exists (select 1 from dataelement de \
             join datasetelement dse on dse.dataelementid = de.dataelementid and dse.datasetid = ds.datasetid \
             join categorycombos_optioncombos l on l.categorycomboid = coalesce(dse.categorycomboid, de.categorycomboid) \
             join categoryoptioncombo coc using (categoryoptioncomboid) \
             where de.uid = v.de and coc.uid = v.coc) \
           or not exists (select 1 from datasetsource s join organisationunit ou on ou.organisationunitid = s.sourceid \
             where s.datasetid = ds.datasetid and ou.uid = v.ou) \
           or not exists (select 1 from categoryoptioncombo aoc \
             join categorycombos_optioncombos l using (categoryoptioncomboid) \
             join categorycombo cc using (categorycomboid) \
             where aoc.uid = v.aoc and cc.categorycomboid = ds.categorycomboid \
               and (cc.name <> 'default' or aoc.name = 'default')) \
           or exists (select 1 from categoryoptioncombo aoc \
             join categoryoptioncombos_categoryoptions o using (categoryoptioncomboid) \
             where aoc.uid = v.aoc \
               and exists (select 1 from categoryoption_organisationunits r where r.categoryoptionid = o.categoryoptionid) \
               and not exists (select 1 from categoryoption_organisationunits r \
                 join organisationunit root using (organisationunitid), organisationunit ou \
                 where r.categoryoptionid = o.categoryoptionid and ou.uid = v.ou and root.uid = any(ou.patharray)))) \
         from ds join periodtype pt using (periodtypeid)",
    )
    .bind(data_set)
    .bind(&columns.data_elements)
    .bind(&columns.org_units)
    .bind(&columns.category)
    .bind(&columns.attribute)
    .fetch_optional(tx)
    .await
    .map_err(db)?;
    let Some((period_type, true)) = row else {
        return Err(Refused("data value: not of the data set"));
    };
    if values.iter().any(|v| v.period.kind.name != period_type) {
        return Err(Refused("data value: period type"));
    }
    Ok(())
}

/// `validateEntryTimeliness`, without the periods that category options may stay open longer.
async fn check_time(
    tx: &mut PgConnection,
    user: &User<'_>,
    data_set: &str,
    values: &[Value],
    columns: &Columns<'_>,
) -> Result<()> {
    let now = Timestamp::now();
    let here = now.to_zoned(SYSTEM_TZ.clone());
    type Row = (bool, bool, bool, Option<f64>, Option<i32>, Vec<String>);
    let row: Option<Row> = sqlx::query_as(
        "with ds as (select * from dataset where uid = $1), \
         v as (select distinct * from unnest($2::text[], $3::text[], $4::text[], $5::text[]::date[], $6::text[]::date[]) \
           v(ou, aoc, iso, first, last)) \
         select \
           not exists (select 1 from v join organisationunit ou on ou.uid = v.ou \
             where ou.openingdate > v.last or ou.closeddate < v.first or ou.openingdate > ou.closeddate) \
           and not exists (select 1 from v join categoryoptioncombo aoc on aoc.uid = v.aoc \
             join categoryoptioncombos_categoryoptions using (categoryoptioncomboid) \
             join categoryoption co using (categoryoptionid) \
             group by v.ou, v.aoc, v.iso, v.first, v.last \
             having max(co.startdate) > v.last or min(co.enddate) < v.first or max(co.startdate) > min(co.enddate)) \
           and not exists (select 1 from v join categoryoptioncombo aoc on aoc.uid = v.aoc \
             join dataapproval da on da.attributeoptioncomboid = aoc.categoryoptioncomboid \
               and da.workflowid = ds.workflowid \
             join period pe on pe.periodid = da.periodid and pe.iso = v.iso \
             join organisationunit at using (organisationunitid) \
             join organisationunit ou on ou.uid = v.ou \
             where at.uid = ou.uid or at.uid = any(ou.patharray)), \
           exists (select 1 from datainputperiod ip where ip.datasetid = ds.datasetid), \
           not exists (select 1 from v where not exists (select 1 from datainputperiod ip \
             join period pe using (periodid) where ip.datasetid = ds.datasetid and pe.iso = v.iso \
               and (ip.openingdate is null or ip.openingdate <= $7::timestamp) \
               and (ip.closingdate is null or ip.closingdate >= $7::timestamp))), \
           ds.expirydays, ds.openfutureperiods, \
           array(select ou.uid || ' ' || pe.iso from lockexception ex \
             join organisationunit ou using (organisationunitid) join period pe using (periodid) \
             where ex.datasetid = ds.datasetid) \
         from ds",
    )
    .bind(data_set)
    .bind(&columns.org_units)
    .bind(&columns.attribute)
    .bind(&columns.periods)
    .bind(&columns.starts)
    .bind(&columns.ends)
    .bind(here.strftime("%Y-%m-%d %H:%M:%S%.3f").to_string())
    .fetch_optional(tx)
    .await
    .map_err(db)?;
    let Some((valid, has_input_periods, listed, expiry_days, open, exceptions)) = row else {
        return Err(Refused("data value: data set"));
    };
    if !valid {
        return Err(Refused("data value: closed or approved"));
    }
    if has_input_periods {
        return (listed.then_some(())).ok_or(Refused("data value: input period"));
    }
    let expiry_days = expiry_days.unwrap_or(0.0);
    if expiry_days != 0.0 && !user.may_edit_expired {
        let exceptions: HashSet<&str> = exceptions.iter().map(String::as_str).collect();
        for v in values {
            let last = v.period.end.to_zoned(SYSTEM_TZ.clone());
            let last = last.map_err(|_| Refused("data value: period"))?;
            #[expect(clippy::cast_possible_truncation, reason = "`Math.round` does, too")]
            let open_for = (DAY * (expiry_days + 1.0)).round() as i64;
            let expired =
                now.as_millisecond() > last.timestamp().as_millisecond().saturating_add(open_for);
            let id = format!("{} {}", v.org_unit, v.period.iso);
            if expired && !exceptions.contains(&*id) {
                return Err(Refused("data value: expired"));
            }
        }
    }
    let last_open = (values[0].period.kind).end_of_open_periods(here.date(), open.unwrap_or(0));
    let last_open = last_open.ok_or(Refused("data value: open periods"))?;
    if values.iter().any(|v| v.period.end > last_open) {
        return Err(Refused("data value: period not open yet"));
    }
    Ok(())
}

/// `validateValues`, which must find nothing.
async fn check_values(tx: &mut PgConnection, values: &[Value]) -> Result<Vec<Value>> {
    let keys: HashSet<[&str; 5]> = values.iter().map(Value::key).collect();
    if keys.len() != values.len() {
        return Err(Refused("data value: given twice"));
    }
    if values.iter().all(Value::is_deleted) {
        return Ok(values.to_vec());
    }
    type Row = (
        String,
        String,
        Option<Vec<Option<String>>>,
        Option<Vec<Option<String>>>,
    );
    let elements: Vec<&str> = values.iter().map(|v| &*v.data_element).collect();
    let rows: Vec<Row> = sqlx::query_as(
        "select uid, valuetype, \
           (select array_agg(o.code::text) from optionvalue o where o.optionsetid = de.optionsetid), \
           (select array_agg(o.code::text) from optionvalue o where o.optionsetid = de.commentoptionsetid) \
         from dataelement de where uid = any($1)",
    )
    .bind(elements)
    .fetch_all(tx)
    .await
    .map_err(db)?;
    let codes = |codes: Option<Vec<Option<String>>>| -> Result<Option<HashSet<String>>> {
        let codes = codes.map(|codes| codes.into_iter().collect::<Option<HashSet<_>>>());
        match codes {
            Some(None) => Err(Refused("data value: option without a code")),
            Some(codes) => Ok(codes),
            None => Ok(None),
        }
    };
    let mut types = std::collections::HashMap::new();
    for (uid, value_type, options, comment_options) in rows {
        types.insert(uid, (value_type, codes(options)?, codes(comment_options)?));
    }
    let mut checked = values.to_vec();
    for v in &mut checked {
        let Some((value_type, options, comment_options)) = types.get(&v.data_element) else {
            return Err(Refused("data value: data element"));
        };
        let value = v.value.as_deref().map(|text| normalized(text, value_type));
        let comment = v.comment.as_deref().filter(|c| !c.is_empty());
        match value.as_deref().filter(|text| !text.is_empty()) {
            None if v.deleted != Some(true) && comment.is_none() => {
                return Err(Refused("data value: neither value nor comment"));
            }
            None => {}
            Some(text) => {
                if !is_valid(text, value_type) {
                    return Err(Refused("data value: not of its type"));
                }
                let is_option = |options: &HashSet<String>| {
                    options.contains(text)
                        || (value_type == "MULTI_TEXT"
                            && !text.ends_with(',')
                            && text.split(',').all(|one| options.contains(one)))
                };
                if !options.as_ref().is_none_or(is_option) {
                    return Err(Refused("data value: not an option"));
                }
            }
        }
        if let (Some(comment), Some(options)) = (comment, comment_options)
            && !options.contains(comment)
        {
            return Err(Refused("data value: comment not an option"));
        }
        if comment.is_some_and(|c| length(c) > MAX_COMMENT) {
            return Err(Refused("data value: comment too long"));
        }
        v.value = value;
    }
    Ok(checked)
}

/// `upsertValues`. A trigger of the database writes the history.
async fn write(tx: &mut PgConnection, user: &User<'_>, values: &[Value]) -> Result<()> {
    // `now()` is stored without its zone: that of the connection, which is the server's in Java
    sqlx::query("select set_config('TimeZone', $1, true), set_config('dhis2.user', $2, true)")
        .bind(SYSTEM_TZ_ID.as_str())
        .bind(user.username)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let mut periods: Vec<&Period> = values.iter().map(|v| &v.period).collect();
    periods.sort_by(|a, b| a.iso.cmp(&b.iso));
    periods.dedup();
    let column = |f: fn(&Period) -> String| periods.iter().map(|p| f(p)).collect::<Vec<_>>();
    sqlx::query(
        "insert into period (periodid, periodtypeid, startdate, enddate, iso) \
         select nextval('hibernate_sequence'), pt.periodtypeid, p.first::date, p.last::date, p.iso \
         from unnest($1::text[], $2::text[], $3::text[], $4::text[]) p(iso, kind, first, last) \
         join periodtype pt on pt.name = p.kind \
         where not exists (select 1 from period e where e.iso = p.iso) on conflict do nothing",
    )
    .bind(column(|p| p.iso.clone()))
    .bind(column(|p| p.kind.name.to_string()))
    .bind(column(|p| p.start.to_string()))
    .bind(column(|p| p.end.to_string()))
    .execute(&mut *tx)
    .await
    .map_err(db)?;

    let (deleted, kept): (Vec<Value>, Vec<Value>) =
        values.iter().cloned().partition(Value::is_deleted);
    for (values, sql) in [
        (
            kept,
            "insert into datavalue (dataelementid, periodid, sourceid, categoryoptioncomboid, \
               attributeoptioncomboid, value, comment, followup, deleted) \
             select de, pe, ou, coc, aoc, value, comment, followup, false from v order by n \
             on conflict (dataelementid, periodid, sourceid, categoryoptioncomboid, attributeoptioncomboid) \
             do update set value = excluded.value, comment = excluded.comment, deleted = false, \
               followup = excluded.followup, lastupdated = now(), storedby = current_setting('dhis2.user')",
        ),
        (
            deleted,
            "update datavalue d set value = v.value, \
               comment = case when d.deleted = false then d.comment else v.comment end, \
               deleted = true, followup = v.followup, lastupdated = now(), \
               storedby = current_setting('dhis2.user') \
             from v where d.dataelementid = v.de and d.periodid = v.pe and d.sourceid = v.ou \
               and d.categoryoptioncomboid = v.coc and d.attributeoptioncomboid = v.aoc",
        ),
    ] {
        if values.is_empty() {
            continue;
        }
        let columns = Columns::of(&values);
        let column = |f: fn(&Value) -> Option<&str>| values.iter().map(f).collect::<Vec<_>>();
        let sql = format!(
            "with v as (select de.dataelementid de, pe.periodid pe, ou.organisationunitid ou, \
               coc.categoryoptioncomboid coc, aoc.categoryoptioncomboid aoc, \
               i.value, i.comment, i.followup, i.n \
             from unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::text[], $6::text[], $7::text[], $8::bool[]) \
               with ordinality i(de, pe, ou, coc, aoc, value, comment, followup, n) \
             join dataelement de on de.uid = i.de join period pe on pe.iso = i.pe \
             join organisationunit ou on ou.uid = i.ou \
             join categoryoptioncombo coc on coc.uid = i.coc \
             join categoryoptioncombo aoc on aoc.uid = i.aoc) {sql}"
        );
        let stored = sqlx::query(AssertSqlSafe(sql))
            .bind(&columns.data_elements)
            .bind(&columns.periods)
            .bind(&columns.org_units)
            .bind(&columns.category)
            .bind(&columns.attribute)
            .bind(column(|v| v.value.as_deref()))
            .bind(column(|v| v.comment.as_deref()))
            .bind(values.iter().map(|v| v.follow_up).collect::<Vec<_>>())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        if stored.rows_affected() != values.len() as u64 {
            return Err(Refused("data value: nothing to delete"));
        }
    }
    Ok(())
}
