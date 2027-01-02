#!/usr/bin/env python3
"""Compares totals of data elements through the gateway and with Java, on the stack of
compare-writes.sh. Java imports the data and makes the analytics tables first; all of it is
removed at the end.

    compare-analytics.py <java url> <gateway url> <db container> <gateway container>

A case can name why it may be left to Java. Any other request Rust has to answer itself. The
order of rows, and of names in an object, is that of hash tables: it is counted, not required.
Nor is that of the members of the answer, which Java changes when it starts.
"""
import base64, http.client, itertools, json, re, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor
from urllib.parse import quote, urlsplit

java, gateway = urlsplit(sys.argv[1]), urlsplit(sys.argv[2])
database, container = sys.argv[3], sys.argv[4]
PASSWORD = "Corpus123!"
sessions = {}
IGNORED = {"date", "set-cookie", "x-request-id", "connection", "keep-alive", "transfer-encoding", "content-length"}


def request(base, method, path, body=None, user="admin", kind="application/json"):
    c = http.client.HTTPConnection(base.hostname, base.port, timeout=60)
    password = "district" if user == "admin" else PASSWORD
    h = {"Cookie": sessions[user]} if user in sessions else {"Authorization": "Basic " + base64.b64encode(f"{user}:{password}".encode()).decode()}
    if body is not None:
        h["Content-Type"], body = kind, (body if isinstance(body, str) else json.dumps(body, ensure_ascii=False)).encode()
    c.request(method, path, body, h)
    r = c.getresponse()
    text = r.read().decode()
    for k, v in r.getheaders():
        if k.lower() == "set-cookie" and v.startswith("JSESSIONID"):
            sessions[user] = v.split(";")[0]
    c.close()
    return r.status, sorted((k.lower(), v) for k, v in r.getheaders() if k.lower() not in IGNORED), text


def sql(query):
    return subprocess.run(["docker", "exec", database, "psql", "-U", "dhis", "-d", "dhis", "-v", "ON_ERROR_STOP=1", "-tAc", query], capture_output=True, text=True, check=True).stdout.strip()


def uid(kind, n):
    return f"CrpAna{kind}{n}"


LAND, TWO, THREE, FOUR = UNITS = [f"Crp0OrgU00{n}" for n in range(1, 5)]
READ, NONE = "r-------", "--------"


def element(n, value_type="NUMBER", aggregation="SUM", public=READ, **more):
    return {"id": uid("DEl0", n), "name": f"Corpus analytics {n}", "shortName": f"Corpus an. {n}", "domainType": "AGGREGATE", "valueType": value_type, "aggregationType": aggregation, "sharing": {"public": public}} | more


FRENCH = {"translations": [{"locale": "fr", "property": "NAME", "value": "Élément \"6\" 😀"}, {"locale": "fr", "property": "SHORT_NAME", "value": "É6"}]}
ELEMENTS = [element(1), element(2, "INTEGER"), element(3, aggregation="AVERAGE"), element(4, "INTEGER_POSITIVE", "COUNT"), element(5, aggregation="MAX"), element(6, "PERCENTAGE", "MIN", **FRENCH),
            element(7, public=NONE), element(8, aggregation="AVERAGE"), element(9, aggregation="AVERAGE_SUM_ORG_UNIT")]
COMBO = sql("select cc.uid from categorycombo cc join categorycombos_optioncombos x using (categorycomboid) where cc.name <> 'default' and cc.datadimensiontype = 'DISAGGREGATION' group by cc.uid order by count(*) desc, cc.uid limit 1")
assert COMBO, "no category combination"
ELEMENTS[1]["categoryCombo"] = {"id": COMBO}
SETS = [{"id": uid("DSet", n), "name": f"Corpus analytics set {n}", "shortName": f"Corpus analytics set {n}", "periodType": p, "openFuturePeriods": 24, "organisationUnits": [{"id": u} for u in UNITS],
         "dataSetElements": [{"dataElement": {"id": uid("DEl0", e)}} | more for e, more in elements]}
        for n, p, elements in ((1, "Monthly", [(e, {"categoryCombo": {"id": COMBO}} if e == 5 else {}) for e in (1, 2, 3, 4, 5, 6, 7, 9)]), (2, "Quarterly", [(8, {})]))]
# name: (superuser, capture, data view, highest number of the level)
USERS = {"crpasuper": (1, [LAND], [], None), "crpaview": (0, [TWO], [TWO, THREE], None), "crpacapture": (0, [LAND], [], None), "crpalevel": (0, [LAND], [LAND], 1), "crpanowhere": (0, [], [], None)}
NUMBERS = {name: n for n, name in enumerate(USERS, 1)}
MONTHS = [f"{y}{m:02}" for y in (2024, 2025) for m in (1, 2, 3, 4, 7, 12)]


def data_values():
    combos = sql(f"select string_agg(o.uid, ' ' order by o.uid) from categorycombo cc join categorycombos_optioncombos x using (categorycomboid) join categoryoptioncombo o using (categoryoptioncomboid) where cc.uid = '{COMBO}'").split()
    for e in range(1, 10):
        for (i, period), (j, unit) in itertools.product(enumerate(MONTHS if e != 8 else ["2024Q1", "2025Q1", "2025Q2"]), enumerate(UNITS)):
            if (i * 5 + j * 3 + e) % 7 == 0:  # some are missing
                continue
            for k, combo in enumerate(combos if e in (2, 5) else [None]):
                number = (i + 1) * (j + 2) * (e + 1) + k
                v = {2: number, 4: number, 6: number % 100}.get(e, round(number * 1.337 - (40 if e == 3 else 0), 3))
                yield {"dataElement": uid("DEl0", e), "period": period, "orgUnit": unit, "value": str(v)} | ({"categoryOptionCombo": combo} if combo else {})
    yield {"dataElement": uid("DEl0", 1), "period": "202505", "orgUnit": TWO, "value": "12345678.905"}
    yield {"dataElement": uid("DEl0", 1), "period": "202505", "orgUnit": THREE, "value": "-98765432.125"}
    yield {"dataElement": uid("DEl0", 1), "period": "202505", "orgUnit": FOUR, "value": "-0.001"}


def expect(answer, *statuses):
    assert answer[0] in statuses, (answer[0], answer[2][:2000])


def make():
    expect(request(java, "POST", "/api/userRoles", {"id": uid("Role", 1), "name": "Corpus A role", "authorities": ["F_EXPORT_DATA"]}), 201)
    for name, (superuser, capture, view, level) in USERS.items():
        expect(request(java, "POST", "/api/users", {"id": uid("User", NUMBERS[name]), "username": name, "password": PASSWORD, "firstName": "Corpus", "surname": name, "dataViewMaxOrganisationUnitLevel": level,
                       "userRoles": [{"id": "yrB6vc5Ip3r" if superuser else uid("Role", 1)}], "organisationUnits": [{"id": u} for u in capture], "dataViewOrganisationUnits": [{"id": u} for u in view]}), 201)
    expect(request(java, "POST", "/api/metadata", {"dataElements": ELEMENTS, "dataSets": SETS}), 200)
    for n in (1, 2):
        of_set = {"dataSet": uid("DSet", n), "dataValues": [v for v in data_values() if (v["dataElement"] == uid("DEl0", 8)) == (n == 2)]}
        answer = request(java, "POST", "/api/dataValueSets?async=false&force=true", of_set, "crpasuper")
        expect(answer, 200)
        assert json.loads(answer[2])["response"]["importCount"]["ignored"] == 0, answer[2][:2000]
    done = "select value from systemsetting where name = 'keyLastSuccessfulAnalyticsTablesUpdate'"
    before, start = sql(done), time.time()
    expect(request(java, "POST", "/api/resourceTables/analytics?skipEvents=true&skipEnrollment=true&skipTrackedEntities=true&skipOrgUnitOwnership=true&skipValidationResult=true"), 200)
    while sql(done) == before:
        assert time.time() - start < 120, "no analytics tables"
        time.sleep(1)
    print(f"analytics tables after {time.time() - start:.0f} s")


def remove():
    left = [f"/api/dataSets/{uid('DSet', n)}" for n in (1, 2)]
    for path in left + [f"/api/maintenance/dataPruning/dataElements/{e['id']}" for e in ELEMENTS] + [f"/api/dataElements/{e['id']}" for e in ELEMENTS] + \
            [f"/api/users/{uid('User', n)}" for n in NUMBERS.values()] + [f"/api/userRoles/{uid('Role', 1)}"]:
        answer = request(java, "POST" if "maintenance" in path else "DELETE", path)
        if answer[0] not in (200, 204, 404) and "does not exist" not in answer[2]:
            print("not removed:", path, answer[0], answer[2][:600])
    for key in sql("select string_agg(name, ' ') from systemsetting where name like 'keyLastSuccessful%TablesUpdate%' or name like 'keyLastSuccessfulAnalytics%'").split():
        request(java, "DELETE", "/api/systemSettings/" + key)
    for table in sql("select string_agg(table_name, ' ' order by table_name) from information_schema.tables where table_name ~ '^analytics_?[0-9a-z]*$' and table_name !~ '^analytics_rs_'").split():
        sql(f'drop table if exists "{table}" cascade')


def dims(dx, pe, ou, filters="", order="dx pe ou"):
    values = {"dx": dx, "pe": pe, "ou": ou}
    return "&".join(f"{'filter' if d in filters.split() else 'dimension'}={d}:{values[d]}" for d in order.split())


def elements(*numbers):
    return ";".join(uid("DEl0", n) for n in numbers)


def cases():
    """(user, query, whether Java may have answered)"""
    everything = dims(elements(1, 2, 3, 4, 5, 6), ";".join(MONTHS), ";".join(UNITS))
    one = dims(elements(1), "202501", LAND)
    periods = ["202501", "202505", "2025Q1", "2024Q1;2025Q1", "2025S1", "2025S2;202501", "2025", "2024;2025;2025Q4;2024S1;202412", "202601", "202506", "1999", ";".join(MONTHS)]
    for user in [*USERS, "admin"]:
        for dx, ou in itertools.product([(1,), (3,), (1, 2, 3, 4, 5, 6)], [LAND, TWO, f"{TWO};{THREE}", ";".join(UNITS), f"{FOUR};{LAND}"]):
            for filters in ("", "pe", "ou", "pe ou"):
                # what the user may not see is refused by Java
                visible, level = USERS.get(user, (1, [], [], None))[2:]
                refused = bool(visible) and (not set(ou.split(";")) <= {LAND: set(UNITS)}.get(visible[0], set(visible)) or level == 1 and ou != LAND)
                yield user, dims(elements(*dx), "202501;2025Q1", ou, filters), refused
        for hidden in (elements(7), elements(1, 7)):
            yield user, dims(hidden, "2025", LAND), user not in ("crpasuper", "admin")
    for user in ("crpasuper", "crpacapture"):
        for pe, filters in itertools.product(periods, ("", "pe", "ou", "pe ou")):
            for n in range(1, 7):
                yield user, dims(elements(n), pe, f"{LAND};{THREE}", filters), False
            yield user, dims(elements(6, 1, 4, 3), pe, f"{TWO};{FOUR};{LAND}", filters), False
        for order in itertools.permutations(("dx", "pe", "ou")):
            for filters in ("", "pe", "ou", "pe ou"):
                yield user, dims(elements(2, 1), "202502;202501", f"{THREE};{TWO}", filters, " ".join(order)), False
        for more in ["skipMeta=true", "skipData=true", "skipMeta=true&skipData=true", "skipMeta=false&skipData=false", "displayProperty=SHORTNAME", "displayProperty=NAME", "ignoreLimit=true", "displayProperty=SHORTNAME&skipData=true"]:
            yield user, f"{everything}&{more}", False
            yield user, f"{one}&{more}", False
    yield "crpasuper", everything, False
    yield "crpasuper", dims(elements(1), "202501;202501", f"{TWO};{TWO}"), False
    yield "crpasuper", f"{one}&dimension=dx:{elements(1)}", False
    for more in ["order=ASC", "includeNumDen=true", "includeMetadataDetails=true", "hierarchyMeta=true", "showHierarchy=true", "skipRounding=true", "aggregationType=MAX", "measureCriteria=GT:10", "startDate=2025-01-01", "outputIdScheme=CODE",
                 "columns=dx&rows=ou", "skipMeta=yes", "skipMeta=", "displayProperty=nothing", "displayProperty=", "nothing=1", "locale=fr", "relativePeriodDate=2025-01-01", "userOrgUnit=" + TWO, "filter=co:x", "dimension=ao", "dimension=co"]:
        yield "crpasuper", f"{one}&{more}", True
    for query in ["", "dimension=dx", "dimension=dx:", "dimension=pe:202501", dims(elements(1), "LAST_12_MONTHS", LAND), dims(elements(1), "202501", "USER_ORGUNIT"), dims(elements(1), "202501", "LEVEL-2"), dims(elements(1), "2025W1;202501", LAND),
                  dims(elements(8), "202501", LAND), dims(elements(8), "2025Q1", LAND), dims(elements(3, 8), "2025", LAND), dims(elements(9), "2025Q1", LAND), dims("Crp0DEl0002", "2025", LAND), dims("CrpNothing1", "2025", LAND),
                  dims(elements(1) + ";CrpNothing1", "2025", LAND), dims(elements(1), "2025", "CrpNothing1"), dims(elements(1, 1), "2025", LAND), dims(elements(1) + ".HllvX50cXC0", "2025", LAND), dims(elements(1), "2025", LAND, "dx"),
                  f"dimension=dx:{elements(1)},pe:2025,ou:{LAND}", f"dimension=dx:{elements(1)}&dimension=pe:2025", f"dimension=dx:{elements(1)}&dimension=ou:{LAND}"]:
        yield "crpasuper", query, True


def read(text):
    """What has to be the same, and the orders that Java does not define"""
    try:
        answer = json.loads(text)
        rows, metadata = answer["rows"], answer["metaData"]
    except (ValueError, KeyError, TypeError):
        return text, None, None
    names = list(metadata.get("items", ()))
    rows_sorted = sorted(rows)
    if "dimensions" in metadata:
        metadata["dimensions"]["co"] = sorted(metadata["dimensions"]["co"])
    return {**answer, "rows": rows_sorted}, names, rows


def fallbacks(since):
    r = subprocess.run(["docker", "logs", "--since", f"{since:.6f}", container], capture_output=True, text=True)
    return re.findall(r'fallback to Java.*?path=(\S+).*?reason="?([^"\n]*)', re.sub(r"\x1b\[[0-9;]*m", "", r.stdout + r.stderr))


bad = count = rust = with_rows = same_names = same_rows = 0
statuses = {}


def ask(case):
    user, query, _ = case
    path = "/api/analytics" + (query and "?" + quote(query, safe="=&:;,-."))
    return request(java, "GET", path, user=user), request(gateway, "GET", path, user=user)


def judge(case, answers, left=()):
    global bad, count, rust, with_rows, same_names, same_rows
    user, query, may_be_java = case
    a, b = answers
    (said, names, rows), (answered, rust_names, rust_rows) = read(a[2]), read(b[2])
    # the tag is that of the bytes
    headers = [[h for h in x[1] if h[0] != "etag" or a[2] == b[2]] for x in (a, b)]
    count += 1
    statuses[a[0]] = statuses.get(a[0], 0) + 1
    if not may_be_java and a[0] == 200:
        rust += 1
        with_rows += bool(rows)
        same_names += names == rust_names
        same_rows += rows == rust_rows
    if (a[0], headers[0], said) != (b[0], headers[1], answered) or left:
        bad += 1
        print("FAIL", user, query, left and f"left to Java: {left}")
        if bad <= 12:
            for name, x, parts in (("java", a, said), ("gateway", b, answered)):
                print(f"  {name:8}", x[0], x[2][:1500] if isinstance(parts, str) else json.dumps({k: v for k, v in parts.items() if k != "headers"}, ensure_ascii=False)[:1500])


def compare(user, query, may_be_java):
    case, start = (user, query, may_be_java), time.time()
    answers = ask(case)
    judge(case, answers, () if may_be_java else fallbacks(start))


def compare_all(cases):
    """Side by side; the gateway's log is read once, and again for each request if it needs to be."""
    for may_be_java in (False, True):
        chosen, start = [c for c in cases if c[2] == may_be_java], time.time()
        with ThreadPoolExecutor(6) as pool:
            answers = list(pool.map(ask, chosen))
        if not may_be_java and fallbacks(start):
            for case in chosen:
                compare(*case)
        else:
            for case, answer in zip(chosen, answers):
                judge(case, answer)


def with_setting(key, value, query, may_be_java, user="crpasuper"):
    expect(request(java, "POST", f"/api/systemSettings/{key}?value={value}"), 200)
    try:
        compare(user, query, may_be_java)
    finally:
        request(java, "DELETE", "/api/systemSettings/" + key)


try:
    remove()
    make()
    for user in [*USERS, "admin"]:  # the gateway knows a session by its login
        sessions.pop(user, None)
        expect(request(gateway, "GET", "/api/me?fields=id", user=user), 200)
    compare_all(list(cases()))
    some = dims(elements(1, 6), "202501;202502", f"{LAND};{TWO}")
    for strategy in ("NO_CACHE", "CACHE_5_MINUTES", "CACHE_10_MINUTES", "CACHE_15_MINUTES", "CACHE_30_MINUTES", "CACHE_1_HOUR", "CACHE_TWO_WEEKS"):
        with_setting("keyCacheStrategy", strategy, some, False)
    with_setting("keyCacheability", "PRIVATE", some, False)
    with_setting("keyAnalyticsCacheTtlMode", "PROGRESSIVE", some, True)
    with_setting("keyIgnoreAnalyticsApprovalYearThreshold", "0", some, True, "crpacapture")
    with_setting("keyAnalyticsMaxLimit", "3", some, True)
    with_setting("keyAnalyticsMaxLimit", "3", some + "&ignoreLimit=true", False)
    # the session has the settings of its login
    for key, value, may_be_java in (("keyDbLocale", "fr", False), ("keyUiLocale", "fr", True)):
        expect(request(java, "POST", f"/api/userSettings/{key}?value={value}", user="crpacapture"), 200)
        sessions.pop("crpacapture")
        expect(request(gateway, "GET", "/api/me?fields=id", user="crpacapture"), 200)
        for more in ("", "&displayProperty=SHORTNAME"):
            compare("crpacapture", some + more, may_be_java)
finally:
    remove()
print("answers by status:", dict(sorted(statuses.items())), f"answered by Rust: {rust}, {with_rows} of them with rows; names in Java's order: {same_names}, rows: {same_rows}")
print(f"analytics: {count - bad} of {count} equal")
sys.exit(bad > 0)
