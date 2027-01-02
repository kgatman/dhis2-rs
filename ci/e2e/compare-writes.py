#!/usr/bin/env python3
"""Compares creating, replacing and deleting metadata through the gateway with Java.

    compare-writes.py <java url> <gateway url> <db container> <gateway container> [<audit log>]

Each scenario of corpus/writes/*.json runs twice on the same database: once with its request sent
to Java, once to the gateway, everything else (preparing, cleaning up) with Java. Compared are the
answer, the database row, and what Java itself says about the object afterwards, as an object and
in a list: Java must notice what Rust has written (ADR 0010).

A scenario says who has to answer (`"by"`: `rust`, the default, or `java`), checked in the
gateway's log: an equal answer that Java gave proves nothing about Rust.

    {"name": "...", "type": "constants", "table": "constant", "uid": "...",
     "given": {payload created first} | null, "warm": true,
     "method": "PUT", "path": "/api/constants/...", "user": "admin", "headers": {}, "body": {...}}

With the path of Java's `dhis-audit.log`, which is for a Java server with `audit.database` on, the
audits of the write are compared as well: the rows in the table `audit` and the lines in the log.

Scenarios run side by side, so each needs a uid and names of its own.

`ONLY=<text>` runs those with the text in their type or name, `PART="writes 2/5"` the second
fifth of them, `PART=other` only makes the objects and the user that the other comparisons need, too.

`warm` lets Java read (and cache) the object and the list before the write.
"""
import base64, collections, datetime, difflib, glob, gzip, http.client, json, os, random, re, subprocess, sys, threading, time
from concurrent.futures import ThreadPoolExecutor
from urllib.parse import urlsplit

java, gateway = urlsplit(sys.argv[1]), urlsplit(sys.argv[2])
db, gateway_container = sys.argv[3], sys.argv[4]
audit_log = sys.argv[5] if len(sys.argv) > 5 else None
# the types of which Java takes the time of creation and that of the update separately
# sets of enum values, in an order of its own each time Java starts
ENUM_SETS = ("programRuleActionEvaluationEnvironments", "blockedSearchOperators")
TWO_TIMES = ("options", "documents", "organisationUnits", "userGroups")
PASSWORDS = {"admin": "district"}
# objects of corpus/phase2/setup.sh to sort the written one among
NEIGHBOURS = "Crp0Cnst001,Crp0Cnst002"
IGNORED_HEADERS = {"date", "set-cookie", "transfer-encoding", "connection", "keep-alive"}


def request(base, method, *args):
    """Scenarios running at the same time share members, which Java's deletions update one by one in
    no particular order; and it fails to load an object that is deleted meanwhile, with Java alone
    too. What ends in either has changed nothing and can be sent again.

    Where Java loads that object by reflection, its answer is a 500 without the reason. Only a
    deletion sent to Java itself is repeated for that: a 500 of the gateway is a result, and so is
    one that stays or that has deleted the object."""
    failed = None
    for _ in range(10):
        answer = send_request(base, method, *args)
        if failed and answer[0] == 404:
            return failed
        if base is java and method == "DELETE" and answer[0] == 500:
            failed = answer
        elif answer[0] != 409 or not re.search("deadlock detected|Unable to find [\\w.]+ with id", answer[2]):
            break
        time.sleep(random.uniform(0.1, 0.5))
    return answer


def send_request(base, method, path, body=None, user="admin", headers=None):
    c = http.client.HTTPConnection(base.hostname, base.port, timeout=60)
    login = base64.b64encode(f"{user}:{PASSWORDS.get(user, 'Corpus123!')}".encode()).decode()
    h = {"Host": "localhost", "Authorization": "Basic " + login, "Accept": "application/json"}
    if body is not None:
        h["Content-Type"] = "application/json"
        body = body if isinstance(body, str) else json.dumps(body)
    c.request(method, path, None if body is None else body.encode(), h | (headers or {}))
    r = c.getresponse()
    text = r.read().decode()
    c.close()
    return r.status, {k.lower(): v for k, v in r.getheaders() if k.lower() not in IGNORED_HEADERS}, text


def sql(query):
    p = subprocess.run(["docker", "exec", db, "psql", "-U", "dhis", "-d", "dhis", "-tAc", query],
                       capture_output=True, text=True, check=True)
    return p.stdout.strip()


# Java deletes their form with them
FORM_COLUMNS = {"dataSets": "dataentryform", "programStages": "dataentryformid", "programs": "dataentryformid"}
# Java answers 200 to their deletion, but saves them again with what they are part of
KEPT = {"programStageSections": ("programstagesection", ["_dataelements", "_programindicators"])}


def delete_kept(s, uid):
    table, lists = KEPT[s["type"]]
    for name in [table + more for more in lists] + [table]:
        sql(f"delete from {name} where {table}id in (select {table}id from {table} where uid = '{uid}')")


def fallbacks(since):
    log = subprocess.run(["docker", "logs", "--since", f"{since:.3f}", gateway_container],
                         capture_output=True, text=True)
    lines = re.sub(r"\x1b\[[0-9;]*m", "", log.stdout + log.stderr).splitlines()
    return [m[1] for l in lines if (m := re.search(r'fallback to Java.*reason="?([^"]*)', l))]


def fresh(text, prepared, started):
    """Times of this run, replaced by what they belong to: creating the given object, or the write
    that is compared. However long a slow machine takes for either."""
    def when(m):
        t = datetime.datetime.fromisoformat(m[0]).replace(tzinfo=datetime.timezone.utc).timestamp()
        if t > time.time() + 2 or t < prepared - 0.01:
            return m[0]
        return "<now>" if t >= started - 0.002 else "<given>"
    return re.sub(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d([.,]\d+)?", when, text)


EXPRESSIONS = {"leftSide": "leftexpressionid", "rightSide": "rightexpressionid",
               "generator": "generatorexpressionid", "sampleSkipTest": "skiptestexpressionid",
               "fromConstraint": "from_relationshipconstraintid", "toConstraint": "to_relationshipconstraintid"}


def row(s, uid):
    text = sql(f"select to_jsonb(t) from {s['table']} t where uid = '{uid}'")
    if not text:
        return None
    r = json.loads(text)
    if s["type"] not in TWO_TIMES:  # Java takes the two times separately: equal or not by chance
        r["created = lastupdated"] = r["created"] == r["lastupdated"]
    r.pop({"optionvalue": "optionvalueid", "dataapprovalworkflow": "workflowid"}.get(s["table"], s["table"] + "id"))
    (r.get("environments") or []).sort()  # a set
    (r.get("blockedsearchoperators") or []).sort()  # so is this
    if s["table"] == "usergroup":  # made up
        r["uuid"] = bool(r["uuid"])
    if s["table"] == "section":  # created anew for each run
        r["datasetid"] = sql(f"select uid from dataset where datasetid = {r['datasetid']}")
    if s["table"] == "programstagesection" and r["programstageid"]:  # so is this
        r["programstageid"] = sql(f"select uid from programstage where programstageid = {r['programstageid']}")
    if s["table"] == "programstage" and r["programid"]:
        r["programid"] = sql(f"select uid from program where programid = {r['programid']}")
    if r.get("optionsetid"):
        r["optionsetid"] = sql(f"select uid from optionset where optionsetid = {r['optionsetid']}")
    if isinstance(r.get("translations"), list):  # a set
        r["translations"].sort(key=json.dumps)
    for side in EXPRESSIONS.values():  # an expression belongs to one object
        if r.get(side):
            table = "relationshipconstraint" if "constraint" in side else "expression"
            r[side] = json.loads(sql(f"select to_jsonb(e) - '{table}id' from {table} e where {table}id = {r[side]}"))
    if "members table" in s:  # [table, key column, element column, index column]
        table, key, element, *index = s["members table"]
        where = f"{key} = (select {s.get('id column', key)} from {s['table']} where uid = '{uid}')"
        order = ", ".join(index) or element
        if table == "periodboundary":  # Java creates them in any order, some a millisecond later
            order = f"boundarytarget, analyticsperiodboundarytype, offsetperiods, offsetperiodtypeid, {order}"
        if table == "optionvalue":  # several can have the same position
            order += ", optionvalueid"
        r["members"] = json.loads(sql(
            f"select coalesce(json_agg({element} order by {order}), '[]') from {table} where {where}"))
        if s.get("method") == "DELETE" and s.get("others") and s["path"].endswith(uid):  # created for this scenario, each time anew
            other = s["others"][0]["table"]
            r["members"] = [sql(f"select uid from {other} where {other}id = {m}") for m in r["members"]]
        if index:
            r["positions"] = sql(f"select string_agg({index[0]}::text, ',' order by {index[0]}) from {table} where {where}")
    return r


def audits(s, uid, started, last):
    """The audits since `started`, once the one of type `last` is there: Java writes them some time
    after its answer, in order."""
    since = datetime.datetime.fromtimestamp(started, datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%f")
    query = ("select coalesce(json_agg(to_jsonb(a) - 'auditid' - 'data' || jsonb_build_object('data', "
             f"encode(data, 'hex')) order by auditid), '[]') from audit a where uid = '{uid}' and createdat >= '{since}'")
    for _ in range(50):
        rows = json.loads(sql(query))
        if not last or any(r["audittype"] == last for r in rows):
            break
        time.sleep(0.2)
    else:
        raise AssertionError(f"no {last} audit of {uid}")
    for r in rows:
        data = gzip.decompress(bytes.fromhex(r["data"]))
        try:
            r["data"] = json.loads(data)
        except ValueError:  # Java cannot audit a program it has not loaded
            if r["audittype"] != "DELETE" or s["type"] != "relationshipTypes":
                raise
            r["data"] = {"cut off": True}
    lines = []
    with open(audit_log, "rb") as f:
        f.seek(log.start)
        text = f.read().decode(errors="replace")  # the first line may be cut
    for line in re.findall(r".*\n", text):
        if f'"uid":"{uid}"' not in line:
            continue
        m = re.fullmatch(r"(\* INFO  \d{4}-\d\d-\d\dT\d\d:\d\d:\d\d,\d{3}) (\{.*\}) (\(AbstractAuditConsumer.java \[.*\]\))\n", line)
        entry = json.loads(m[2])
        if entry["auditType"] == "DELETE" and s["type"] == "relationshipTypes":
            entry.setdefault("data", {"cut off": True})
        if entry["createdAt"] >= since:
            # the members of `attributes` and `data` are in the order of a hash map
            lines.append({"members": list(entry), **entry})
    for entry in [r["data"] for r in rows] + [l["data"] for l in lines]:
        for side, column in EXPRESSIONS.items():
            if isinstance(entry.get(side), dict) and set(entry[side]) == {"id"}:
                now = sql(f"select {column} from {s['table']} where uid = '{uid}'")
                entry[side]["id"] = "its present row" if str(entry[side]["id"]) == now else "another row"
        entry.get("translations", []).sort(key=json.dumps)
        for name, value in entry.items():
            if name in s.get("sets", []) or name in ENUM_SETS:
                value.sort(key=json.dumps)
        # a PUT's audit shows a `created` of its own
        if s["type"] not in TWO_TIMES and "cut off" not in entry:
            entry["created = lastUpdated"] = entry["created"] == entry["lastUpdated"]
    return {"rows": rows, "lines": lines}


def recorded_deletion(uid):
    """What /api/deletedObjects lists."""
    text = sql(f"select to_jsonb(d) - 'deletedobjectid' from deletedobject d where uid = '{uid}'")
    return json.loads(text) if text else None


def seen_by_java(s, uid, made_up=None, written_by_java=True):
    """`made_up` gets the ids nobody gave, by name."""
    out = []
    made_up = [] if made_up is None else made_up
    # the other side of a collection, which Java caches with each element
    inverse = [f"/api/{path}" for path in s.get("inverse", [])]
    for path in (*inverse, f"/api/{s['type']}/{uid}?fields=:owner,access", f"/api/{s['type']}/{uid}",
                 f"/api/{s['type']}?filter=id:eq:{uid}&fields=:owner",
                 f"/api/{s['type']}?filter=id:in:[{uid},{NEIGHBOURS}]&fields=id,name&order=name:asc"):
        for _ in range(10):
            status, _, text = request(java, "GET", path)
            # For a moment Java's cache names a set that another scenario has just deleted: 2 % of
            # the reads with Java alone. An entry that stays is a finding.
            if path not in inverse or "Unable to find" not in text:
                break
            time.sleep(0.2)
        body = json.loads(text)
        if path not in inverse and isinstance(body.get("translations"), list):
            body["translations"].sort(key=json.dumps)
        if path in inverse:
            # others change the same elements meanwhile
            body = json.dumps(body).count(f'"{uid}"')
            if path.startswith("/api/dataElements/") and s["type"] == "dataSets":
                # Java alone leaves its list of an element's sets as it was: what counts is that Java
                # does not miss what Rust has written
                listed = sql("select count(*) from datasetelement join dataset s using (datasetid) join dataelement e using (dataelementid) "
                             f"where s.uid = '{uid}' and e.uid = '{path.split('/')[3].split('?')[0]}'")
                body = written_by_java or str(body) == listed
        else:
            for role in (body, *body.get("userRoles", [])):  # sets, in an order that depends on how Java loaded them
                for texts in ("authorities", "restrictions"):
                    role.get(texts, []).sort()
            for template in (body, *body.get("dataSetNotificationTemplates", [])):  # a set
                template.get("deliveryChannels", []).sort()
            for attribute in (body, *body.get("trackedEntityAttributes", [])):
                if isinstance(attribute, dict):
                    attribute.get("blockedSearchOperators", []).sort()
            for legend_set in (body, *body.get("legendSets", [])):  # a set
                if "legends" in legend_set:
                    legend_set["legends"].sort(key=lambda v: (v.get("name", ""), v["id"]))
                    if s.get("random ids"):
                        made_up.extend(v["id"] for v in legend_set["legends"] if v["id"] not in made_up)
            for rule in (body, *body.get("validationRules", [])):
                if all(isinstance(v, int) for v in rule.get("organisationUnitLevels", [])):
                    # a set: Java lists 2, 4 when it has just read them and 4, 2 from its cache
                    rule.get("organisationUnitLevels", []).sort()
            for indicator in (body, *body.get("programIndicators", [])):
                boundaries = indicator.get("analyticsPeriodBoundaries", [])
                time_of = ("boundaryTarget", "analyticsPeriodBoundaryType", "offsetPeriodType", "offsetPeriods")
                boundaries.sort(key=lambda v: ([str(v.get(k)) for k in time_of], v.get("id", "")))
                if s.get("random ids"):
                    made_up.extend(v["id"] for v in boundaries if "id" in v and v["id"] not in made_up)
            for stage in (body, *body.get("programStages", [])):  # a set
                stage_elements = stage.get("programStageDataElements", [])
                stage_elements.sort(key=lambda v: (v.get("dataElement", {}).get("id", ""), v.get("id", "")))
                if s.get("random ids"):
                    made_up.extend(v["id"] for v in stage_elements if "id" in v and v["id"] not in made_up)
            if s.get("random ids"):
                made_up.extend(v["id"] for v in body.get("dashboardItems", []) if "id" in v and v["id"] not in made_up)
                made_up.extend(v["id"] for v in body.get("programTrackedEntityAttributes", []) if "id" in v and v["id"] not in made_up)
                made_up.extend(v["id"] for v in body.get("trackedEntityTypeAttributes", []) if "id" in v and v["id"] not in made_up)
            # Java makes up their ids; row() has their names
            for combo in (body, *body.get("categoryCombos", [])):
                if "categoryOptionCombos" in combo:
                    combo["categoryOptionCombos"] = len(combo["categoryOptionCombos"])
            if s.get("sets"):
                sort_references(body)
                for data_set in (body, *body.get("dataSets", [])):
                    for element in data_set.get("dataSetElements", []):
                        # there when Java has read the element from the database, not from its cache
                        if element.get("dataSet") == {"id": uid}:
                            del element["dataSet"]
                    data_set.get("dataSetElements", []).sort(key=json.dumps)
                body.pop("aggregationType", None)  # of a group: that of its first member
        out.append((path.replace(uid, "<uid>"), status, body))
    return out


def option_combos(uid):
    """Of a category combo, as stored and as Java sees them. Java makes up their ids: to compare,
    they are replaced by their names."""
    stored = json.loads(sql(
        "select coalesce(json_agg(to_jsonb(o) - 'categoryoptioncomboid' || jsonb_build_object('options', (select json_agg(p.uid order by p.uid) "
        "from categoryoptioncombos_categoryoptions q join categoryoption p using (categoryoptionid) "
        "where q.categoryoptioncomboid = o.categoryoptioncomboid)) order by o.name), '[]') "
        "from categoryoptioncombo o join categorycombos_optioncombos using (categoryoptioncomboid) "
        f"join categorycombo c using (categorycomboid) where c.uid = '{uid}'"))
    ids = {o["uid"]: o["name"] for o in stored}
    answer = json.loads(request(java, "GET", f"/api/categoryCombos/{uid}?fields=categoryOptionCombos[:owner]")[2])
    seen = answer.get("categoryOptionCombos", [])
    for combo in seen:
        combo["categoryOptions"].sort(key=lambda o: o["id"])
    seen.sort(key=lambda o: o.get("name", ""))
    # the other side, which Java caches with each option
    options = {}
    for option in sorted({o for combo in stored for o in combo["options"] or []}):
        text = request(java, "GET", f"/api/categoryOptions/{option}?fields=categoryOptionCombos[id]")[2]
        options[option] = sorted(name for i, name in ids.items() if i in text)
    return ids, {"stored": stored, "seen": seen, "of options": options}


def run(s, send, by_java=True):
    uid = s["uid"]
    prepared = time.time()
    if audit_log:
        log.start = os.path.getsize(audit_log)

    def delete_users():  # those of the object, which it cannot be deleted before
        for path, body in s.get("after", []) if s.get("used") else []:
            status, _, text = request(java, "DELETE", f"{path}/{body['id']}")
            assert status in (200, 404), (s["name"], body["id"], status, text[:300])
        if s["type"] == "dataApprovalWorkflows":  # Java deletes none that has levels
            sql("delete from dataapprovalworkflowlevels where workflowid = "
                f"(select workflowid from dataapprovalworkflow where uid = '{uid}')")
    for statement in s.get("sql afterwards", []):  # of a run that was interrupted
        sql(statement)
    delete_users()
    if s["type"] in KEPT:
        delete_kept(s, uid)
    if request(java, "DELETE", f"/api/{s['type']}/{uid}")[0] == 200:  # so is this
        sql(f"delete from deletedobject where uid = '{uid}'")
    # objects around it, which the write may change too
    others = s.get("others", [])
    for other in others:
        request(java, "DELETE", f"/api/{other['type']}/{other['uid']}")
    for path, body in s.get("before", []) + s.get("after", []):
        request(java, "DELETE", f"{path}/{body['id']}")
    for path, body in s.get("before", []):
        status, _, text = request(java, "POST", path, body)
        assert status == 201, (s["name"], status, text)
    if s.get("given") is not None:
        status, _, text = request(java, "POST", f"/api/{s['type']}", {"id": uid} | s["given"],
                                  s.get("given by", "admin"))
        assert status == 201, (s["name"], status, text)
        for path, body in s.get("after", []):
            status, _, text = request(java, "POST", path, body)
            assert status == 201, (s["name"], status, text)
        for statement in s.get("sql", []):
            sql(statement)
        if s.get("sql"):
            # Java may hold the object as it was
            assert request(java, "POST", "/api/maintenance?cacheClear=true")[0] in (200, 204)
    if s.get("warm"):
        seen_by_java(s, uid)
        for other in others:
            seen_by_java(other, other["uid"])
    if audit_log and s.get("given") is not None:
        audits(s, uid, prepared, "CREATE")
    if audit_log and others:
        # the last of these is that of an option put into its set
        for other in others:
            audits(other, other["uid"], prepared, "CREATE")
        time.sleep(0.3)
    combos = option_combos(uid)[0] if s["type"] == "categoryCombos" and s.get("given") is not None else {}
    for combo in combos if audit_log else ():
        audits({"type": "options"}, combo, prepared, "CREATE")
    started = time.time()
    body = s.get("body")
    if s.get("echo"):  # the whole object as Java shows it, which apps change and send back
        status, _, text = request(java, "GET", f"/api/{s['type']}/{uid}")
        assert status == 200, (s["name"], status, text[:300])
        body = json.loads(text) | body
    status, headers, text = send(s["method"], s["path"], body,
                                 s.get("user", "admin"), s.get("headers"))
    generated = None
    if s.get("generated id"):
        generated = json.loads(text)["response"]["uid"]
        assert re.fullmatch("[a-zA-Z][a-zA-Z0-9]{10}", generated), generated
    # of a constraint's message: ids and times
    masked = re.sub(r"Failing row contains \([^)]*\)", "Failing row contains (…)", text)
    masked = re.sub(r"(\((?:datasetid, dataelementid|programid, trackedentityattributeid)\))=\(\d+", r"\1=(…", masked)
    if masked != text:  # as long as those are
        text = masked
        headers.pop("content-length", None)
    try:
        # Java orders the members of its reports differently after a restart (by reflection)
        text = json.loads(text)
    except ValueError:
        pass
    target = generated or uid
    made_up = []
    out = {"status": status, "headers": headers, "body": text, "row": row(s, target),
           "constraints left over": s["type"] == "relationshipTypes" and sql(
               "select count(*) from relationshipconstraint where relationshipconstraintid not in "
               "(select unnest(array[from_relationshipconstraintid, to_relationshipconstraintid]) from relationshiptype)"),
           # of the types that have expressions: those that belong to nothing any more
           "left over": s["type"] in ("validationRules", "predictors") and sql(
               "select count(*) from expression where expressionid not in (select unnest(array[leftexpressionid, rightexpressionid]) "
               "from validationrule union select unnest(array[generatorexpressionid, coalesce(skiptestexpressionid, 0)]) from predictor)"),
           "deletion": recorded_deletion(target), "java": seen_by_java(s, target, made_up, by_java)}
    if audit_log and others:
        audits(s, target, started, s.get("audited"))
        time.sleep(0.3)
    out["others"] = [{"row": row(other, other["uid"]), "java": seen_by_java(other, other["uid"]),
                      "audits": audits(other, other["uid"], started, None) if audit_log else None} for other in others]
    if s["type"] == "categoryCombos":
        now, out["option combos"] = option_combos(target)
        out["option combos"]["deleted"] = {name: recorded_deletion(i) for i, name in combos.items() if i not in now}
        combos |= now
    for statement in s.get("sql afterwards", []):
        sql(statement)
    delete_users()
    if s["type"] in KEPT:
        time.sleep(0.7)  # for the audits, of which none is known to be the last
        delete_kept(s, target)
    cleaned = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%f")
    if s["type"] in FORM_COLUMNS and (out["row"] or {}).get(FORM_COLUMNS[s["type"]]):
        # which Java would delete as well
        detached = request(java, "PATCH", f"/api/{s['type']}/{target}", [{"op": "remove", "path": "/dataEntryForm"}],
                           "admin", {"Content-Type": "application/json-patch+json"})
        assert detached[0] == 200, (s["name"], "form detached", detached)
    cleanup, _, answer = request(java, "DELETE", f"/api/{s['type']}/{target}")
    # Java deletes a data set, but cannot audit it if any set has one of its elements with a category
    # combo: that depends on the scenarios at the same time
    unaudited = s["type"] == "dataSets" and "CategoryCombo" in answer and "no Session" in answer
    assert cleanup in (200, 404) or unaudited, (s["name"], "deleted afterwards", cleanup, answer[:300])
    deleted = cleanup == 200
    if audit_log:
        last = "DELETE" if deleted or s["method"] == "DELETE" and out["row"] is None else None
        if status == 404 or status == 500 and not deleted:  # Java fails to audit a deletion
            last = None
        out["audits"] = audits(s, target, started, last)
        if s["type"] in FORM_COLUMNS:
            for entries, time_of in ((out["audits"]["rows"], "createdat"), (out["audits"]["lines"], "createdAt")):
                entries[:] = [e for e in entries if e[time_of] < cleaned]
        if made_up:
            for entry in out["audits"]["rows"] + out["audits"]["lines"]:
                for made in ("legends", "analyticsPeriodBoundaries", "programStageDataElements"):
                    entry["data"].get(made, []).sort(key=lambda u: made_up.index(u) if u in made_up else -1)
        for combo, name in combos.items():  # deleted before the category combo
            kind = {"type": "options", "sets": ["categoryOptions"]}  # two times, equal or not by chance
            out["option combos"]["audits of " + name] = audits(
                kind, combo, started, "DELETE" if deleted or combo not in now else None)
    for other in others:  # a set takes its options with it
        status = request(java, "DELETE", f"/api/{other['type']}/{other['uid']}")[0]
        assert status in (200, 404), (s["name"], other["uid"], status)
    for path, body in s.get("before", []) + s.get("after", []):  # what is no longer in a set
        request(java, "DELETE", f"{path}/{body['id']}")
    out = fresh(json.dumps(out, sort_keys=True, indent=1), prepared, started)
    for combo, name in combos.items():
        out = out.replace(combo, f"<option combo {name}>")
    for i, made in enumerate(made_up):
        out = out.replace(made, f"<made up {i}>")
    return out.replace(target, "<uid>") if generated else out


# One request to the gateway at a time: the log does not say which of several fell back.
one_at_a_time = threading.Lock()


def through_gateway(s):
    reasons = []

    def send(*args):
        with one_at_a_time:
            started = time.time()
            answer = request(gateway, *args)
            reasons.extend(fallbacks(started))
        return answer
    return run(s, send, by_java=s.get("by") == "java"), reasons


# what the audit log had when the scenario of this thread began
log = threading.local()


def compare(s):
    try:
        return compared(s)
    except (AssertionError, KeyError, ValueError) as e:  # the others are still worth running
        return [f"stopped: {e!r}"[:600]], []


# Java's audit of an object that it writes while another thread loads the attribute of a value: both are
# null there, though it stores them. Only what Java has written is repeated for it.
LOST_ATTRIBUTE = re.compile(r'"attribute": \{\s*"id": null\s*\},\s*"value": null')


def compared(s):
    expected = run(s, lambda *args: request(java, *args))
    for _ in range(3):
        if not LOST_ATTRIBUTE.search(expected):
            break
        print("again:", s["type"] + ":", s["name"], "(Java's audit lost an attribute)", flush=True)
        expected = run(s, lambda *args: request(java, *args))
    actual, reasons = through_gateway(s)
    for _ in range(3):  # with another scenario: says nothing about this one
        if "database deadlock" not in reasons and not (reasons and LOST_ATTRIBUTE.search(actual)):
            break
        actual, reasons = through_gateway(s)
    problems = []
    if expected != actual:
        problems += difflib.unified_diff(expected.splitlines(), actual.splitlines(), "java", "gateway",
                                         n=1, lineterm="")
    if bool(reasons) != (s.get("by", "rust") == "java"):
        problems.append(f"answered by {'Java: ' + str(reasons) if reasons else 'Rust'}")
    return problems, reasons


def sort_references(value):
    """Java's sets have no order."""
    for v in value.values() if isinstance(value, dict) else value if isinstance(value, list) else ():
        sort_references(v)
    if isinstance(value, list) and value and all(isinstance(v, dict) and set(v) == {"id"} for v in value):
        value.sort(key=json.dumps)


def copy_objects():
    """What the corpus lacks: a third predictor and program indicator, a second indicator type, a public data element
    group, a private organisation unit group, data sets for sections to move between."""
    for path, source, uid, public in (("predictors", "Crp0Pred001", "Crp0Pred003", "r-------"),
                              ("programIndicators", "Crp0PInd001", "Crp0PInd003", "r-------"),
                              ("indicatorTypes", "Crp0IndT001", "Crp0IndT002", "r-------"),
                              ("dataElementGroups", "Crp0DEGr001", "Crp0DEGr009", "r-------"),
                              # an option group can be in one set only
                              ("optionGroups", "Crp0OpGr001", "Crp0OpGr007", "r-------"),
                              ("optionGroups", "Crp0OpGr001", "Crp0OpGr008", "--------"),
                              ("optionGroups", "Crp0OpGr001", "Crp0OpGr009", "--------"),
                              ("organisationUnitGroups", "Crp0OUGr001", "Crp0OUGr009", "--------"),
                              ("dataSets", "Crp0DSet000", "Crp0DSet020", "r-------"),
                              ("dataSets", "Crp0DSet000", "Crp0DSet021", "r-------"),
                              ("legendSets", "Crp0LSet001", "Crp0LSet002", "--------"),
                              ("legendSets", "Crp0LSet001", "Crp0LSet003", "r-------")):
        body = json.loads(request(java, "GET", f"/api/{path}/{source}?fields=:owner")[2])
        body |= {"id": uid, "name": f"Copy {uid}", "shortName": f"Copy {uid}", "sharing": {"public": public}}
        for name in ("code", "analyticsPeriodBoundaries", "legends"):  # with uids of their own
            body.pop(name, None)
        status, _, text = request(java, "POST", f"/api/{path}", body)
        assert status == 201 or status == 409 and "E5000" in text, (status, text)

    # a third organisation unit level, for the lists of a predictor
    status, _, text = request(java, "POST", "/api/organisationUnitLevels", {"id": "Crp0OULv003", "name": "Level Crp0OULv003", "level": 3})
    assert status == 201 or status == 409 and "E5000" in text, (status, text)


def create_attributes():
    """Of indicator groups, by value type; private ones of types the corpus has none for."""
    for uid, value_type, unique, of, public in (
            ("Crp0Attr091", "TEXT", True, "indicatorGroup", "rw------"),
            ("Crp0Attr092", "INTEGER_POSITIVE", False, "indicatorGroup", "rw------"),
            ("Crp0Attr093", "BOOLEAN", False, "indicatorGroup", "rw------"),
            ("Crp0Attr094", "DATE", False, "indicatorGroup", "rw------"),
            ("Crp0Attr095", "TEXT", False, "indicator", "--------"),
            ("Crp0Attr096", "TEXT", False, "categoryOption", "--------"),
            ("Crp0Attr097", "TEXT", False, "dataElement", "--------"),
            ("Crp0Attr098", "TEXT", False, "option", "--------"),
            ("Crp0Attr099", "TEXT", False, "optionSet", "--------"),
            ("Crp0Attr090", "TEXT", False, "category", "--------"),
            ("Crp0Attr085", "TEXT", False, "organisationUnit", "--------"),
            ("Crp0Attr088", "TEXT", False, "sqlView", "--------"),
            ("Crp0Attr087", "TEXT", False, "programIndicator", "--------"),
            ("Crp0Attr086", "TEXT", False, "validationRule", "--------"),
            ("Crp0Attr084", "TEXT", False, "dataSet", "--------"),
            ("Crp0Attr083", "TEXT", False, "programStage", "--------"),
            ("Crp0Attr082", "TEXT", False, "program", "--------"),
            ("Crp0Attr089", "TEXT", False, "legendSet", "--------")):
        status, _, text = request(java, "POST", "/api/attributes", {
            "id": uid, "name": uid, "shortName": uid, "valueType": value_type, "unique": unique, "mandatory": False,
            f"{of}Attribute": True, "sharing": {"public": public}})
        assert status == 201 or status == 409 and "E5000" in text, (status, text)


def create_editor(types):
    """`corpuseditor`, who may create and delete the types but is no superuser."""
    authorities = set()
    for schema in json.loads(request(java, "GET", "/api/schemas?fields=plural,authorities")[2])["schemas"]:
        if schema["plural"] in types:
            authorities.update(a for entry in schema["authorities"] for a in entry["authorities"])
    role = {"id": "Crp0Role090", "name": "corpus editor role", "authorities": sorted(authorities - {"ALL"})}
    status = request(java, "POST", "/api/userRoles", role)[0]
    if status == 409:
        status = request(java, "PUT", "/api/userRoles/Crp0Role090", role)[0]
    assert status in (200, 201), status
    status, _, text = request(java, "POST", "/api/users", {
        "id": "Crp0User090", "username": "corpuseditor", "password": "Corpus123!", "firstName": "Corpus",
        "surname": "Editor", "userRoles": [{"id": "Crp0Role090"}]})
    assert status in (201, 409), (status, text)


root = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../corpus/writes")
scenarios = [s for f in sorted(glob.glob(root + "/*.json")) for s in json.load(open(f))
             if os.environ.get("ONLY", "") in f"{s['type']}: {s['name']}"]
assert scenarios, "no scenarios"
assert len({s["uid"] for s in scenarios}) == len(scenarios), "a uid is used twice"
if part := re.fullmatch(r"writes (\d+)/(\d+)", os.environ.get("PART", "")):
    number, parts = map(int, part.groups())
    assert 1 <= number <= parts
    # what is done by turns stays together
    turns = list(dict.fromkeys(s.get("by turns", s["uid"]) for s in scenarios))
    chosen = set(turns[number - 1::parts])
    scenarios = [s for s in scenarios if s.get("by turns", s["uid"]) in chosen]
copy_objects()
create_attributes()
# without this row, units created at the same time all want to add it
sql("insert into version (versionid, versionkey, versionvalue) values (nextval('hibernate_sequence'), 'organisationUnit', 'x') "
    "on conflict do nothing")
create_editor({o["type"] for s in scenarios for o in [s, *s.get("others", [])]})
if os.environ.get("PART") == "other":
    sys.exit()
failed = 0
# those with the same `by turns` share something: one after the other, in one thread
lanes = collections.defaultdict(list)
for s in scenarios:
    lanes[s.get("by turns", s["uid"])].append(s)
with ThreadPoolExecutor(12) as pool:
    results = {}
    for lane in sorted(lanes.values(), key=len, reverse=True):
        done = pool.submit(lambda lane: {s["uid"]: compare(s) for s in lane}, lane)
        results |= {s["uid"]: done for s in lane}
    for s in scenarios:
        problems, reasons = results[s["uid"]].result()[s["uid"]]
        failed += bool(problems)
        print("FAIL" if problems else "PASS", s["name"], f"({reasons[0]})" if reasons else "")
        if len(problems) > 60:
            problems[50:] = [f"... {len(problems) - 50} more lines"]
        for p in problems:
            print("    " + p[:600])
print(f"writes: {len(scenarios) - failed} of {len(scenarios)} equal")
sys.exit(failed > 0)
