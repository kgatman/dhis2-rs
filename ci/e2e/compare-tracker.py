#!/usr/bin/env python3
"""Compares reading tracker data through the gateway and with Java, on the stack of
compare-writes.sh. Java imports the data first, and deletes it at the end.

    compare-tracker.py <java url> <gateway url> <gateway container>

A case can name why it may be left to Java. Any other request Rust has to answer itself. Java
changes the order of members of an object when it starts: that is not compared.
"""
import base64, http.client, json, re, subprocess, sys, time
from urllib.parse import urlsplit

java, gateway = urlsplit(sys.argv[1]), urlsplit(sys.argv[2])
container = sys.argv[3]
PASSWORD = "Corpus123!"
sessions = {}
IGNORED = {"date", "set-cookie", "x-request-id", "connection", "keep-alive", "transfer-encoding", "content-length"}


def request(base, method, path, body=None, user="admin"):
    c = http.client.HTTPConnection(base.hostname, base.port, timeout=60)
    password = "district" if user == "admin" else PASSWORD
    h = {"Cookie": sessions[user]} if user in sessions else {"Authorization": "Basic " + base64.b64encode(f"{user}:{password}".encode()).decode()}
    if body is not None:
        h["Content-Type"], body = "application/json", json.dumps(body, ensure_ascii=False).encode()
    c.request(method, path, body, h)
    r = c.getresponse()
    # the address of an array
    text = re.sub(r"String;@[0-9a-f]+", "String;@", r.read().decode())
    for k, v in r.getheaders():
        if k.lower() == "set-cookie" and v.startswith("JSESSIONID"):
            sessions[user] = v.split(";")[0]
    c.close()
    return r.status, sorted((k.lower(), v) for k, v in r.getheaders() if k.lower() not in IGNORED), text


def uid(kind, n):
    return f"CrpT{kind}{n:0{7 - len(kind)}}"


def ref(kind, n):
    return {"id": uid(kind, n)}


LAND, TWO, THREE, FOUR = (f"Crp0OrgU00{n}" for n in range(1, 5))
NUMBER, PRIVATE = "Crp0DEl0000", "Crp0DEl0001"
ALL, NONE = "rwrw----", "--------"
# name: (superuser, capture, search)
USERS = {"crptsuper": (1, [LAND], []), "crptcapture": (0, [TWO], []), "crptsearch": (0, [THREE], [FOUR]), "crptgroup": (0, [LAND], []), "crptnowhere": (0, [], [])}
NUMBERS = {name: n for n, name in enumerate(USERS, 1)}


def program(n, access="OPEN", public=ALL, **more):
    sharing = {"public": public} | more.get("sharing", {})
    return ({"id": uid("Prog", n), "name": f"Corpus T program {n}", "shortName": f"Corpus T program {n}", "code": f"CRPT{n}", "accessLevel": access,
             "programType": "WITHOUT_REGISTRATION", "organisationUnits": [{"id": u} for u in (LAND, TWO, THREE, FOUR)], "programStages": [ref("Stag", n)],
             "sharing": sharing} | more.get("program", {}),
            {"id": uid("Stag", n), "name": f"Corpus T stage {n}", "program": ref("Prog", n), "featureType": more.get("feature", "POINT"), "enableUserAssignment": True,
             "programStageDataElements": [{"dataElement": {"id": d}} for d in (NUMBER, PRIVATE)], "sharing": sharing})


TO_USER = {"sharing": {"users": {uid("User", 2): {"id": uid("User", 2), "access": "rwrw----"}}}}
TO_GROUP = {"sharing": {"userGroups": {uid("Grou", 1): {"id": uid("Grou", 1), "access": "r-r-----"}}}}
PROGRAMS = [program(1), program(2, "PROTECTED"), program(3, "CLOSED", feature="POLYGON"), program(4, "AUDITED", feature="MULTI_POLYGON"), program(5, public="rw------"),
            program(6), program(7), program(14), program(8, public=NONE, **TO_USER), program(9, public=NONE, **TO_GROUP),
            program(10, program={"categoryCombo": ref("Ccom", 1)}),
            program(11, program={"programType": "WITH_REGISTRATION", "trackedEntityType": ref("Type", 1)}),
            program(12, public="---w----"), program(13, public="r-------"), program(15, public="--r-----")]
STAGES = {6: "rw------", 7: "--rw----", 12: "r--w----", 14: "--------", 15: ALL}
OPTIONS = [(1, {"public": ALL}), (2, {"public": "rw------"}), (3, {"public": NONE, **TO_USER["sharing"]}), (4, {"public": NONE, **TO_GROUP["sharing"]})]
METADATA = {
    "categoryOptions": [{"id": uid("Copt", n), "name": f"Corpus T option {n}", "shortName": f"Corpus T option {n}", "sharing": s} for n, s in OPTIONS],
    "categories": [{"id": uid("Cate", 1), "name": "Corpus T category", "shortName": "Corpus T category", "dataDimensionType": "ATTRIBUTE", "categoryOptions": [ref("Copt", n) for n, _ in OPTIONS], "sharing": {"public": ALL}}],
    "categoryCombos": [{"id": uid("Ccom", 1), "name": "Corpus T combo", "dataDimensionType": "ATTRIBUTE", "categories": [ref("Cate", 1)], "sharing": {"public": "rw------"}}],
    "trackedEntityTypes": [{"id": uid("Type", 1), "name": "Corpus T type", "shortName": "Corpus T type", "sharing": {"public": ALL}}],
    "programs": [p for p, _ in PROGRAMS], "programStages": [s for _, s in PROGRAMS],
    "relationshipTypes": [{"id": uid("Rtyp", 1), "name": "Corpus T relationship", "fromToName": "to", "bidirectional": False, "sharing": {"public": ALL},
                           **{side: {"relationshipEntity": "PROGRAM_STAGE_INSTANCE", "programStage": ref("Stag", 1)} for side in ("fromConstraint", "toConstraint")}}],
}


def value(element, v, **more):
    return {"dataElement": element, "value": v} | more


RING = [[28.0, -29.5], [28.125, -29.5], [28.1, -30.000000000000004], [28.0, -29.5]]
HOLE = [[28.01, -29.6], [28.02, -29.6], [28.02, -29.61], [28.01, -29.6]]
EVENTS = [
    (1, 1, TWO, {"status": "COMPLETED", "createdAtClient": "2026-05-04T09:00:00", "updatedAtClient": "2026-05-04T09:30:00.5", "assignedUser": {"uid": uid("User", 2)},
                 "geometry": {"type": "Point", "coordinates": [28, -0.00001]}, "dataValues": [value(NUMBER, "1.50"), value(PRIVATE, "7", providedElsewhere=True)],
                 "notes": [{"note": uid("Note", n), "value": v} for n, v in ((1, "né 😀 \"x\"\n\u2028"), (2, "zwei"))]}),
    (2, 1, FOUR, {"dataValues": [value(PRIVATE, "3")]}), (3, 1, LAND, {"status": "ACTIVE"}), (4, 1, THREE, {"occurredAt": "1999-12-31"}),
    (5, 2, TWO, {}), (6, 2, FOUR, {}), (7, 3, TWO, {"geometry": {"type": "Polygon", "coordinates": [RING, HOLE]}}), (8, 3, FOUR, {}),
    (9, 4, FOUR, {"geometry": {"type": "MultiPolygon", "coordinates": [[RING, HOLE], [RING]]}}), (10, 5, TWO, {}), (11, 6, TWO, {}), (12, 7, TWO, {}), (13, 8, TWO, {}),
    (14, 9, TWO, {}), (15, 12, TWO, {}), (16, 13, TWO, {}), (17, 14, TWO, {}), (18, 15, TWO, {})] + [(20 + n, 10, TWO, {"attributeCategoryOptions": uid("Copt", n)}) for n, _ in OPTIONS] + [
    (30, 1, TWO, {}), (31, 1, TWO, {}), (32, 1, TWO, {})]
TRACKER = {
    "events": [{"event": uid("Even", n), "program": uid("Prog", p), "programStage": uid("Stag", p), "orgUnit": u, "occurredAt": "2026-05-04T10:20:30.123"} | more for n, p, u, more in EVENTS],
    "trackedEntities": [{"trackedEntity": uid("Enti", 1), "trackedEntityType": uid("Type", 1), "orgUnit": TWO, "enrollments": [
        {"enrollment": uid("Enro", 1), "program": uid("Prog", 11), "orgUnit": TWO, "enrolledAt": "2026-05-01", "occurredAt": "2026-05-01", "events": [
            {"event": uid("Even", 40), "program": uid("Prog", 11), "programStage": uid("Stag", 11), "orgUnit": TWO, "occurredAt": "2026-05-04"}]}]}],
    "relationships": [{"relationship": uid("Rela", 1), "relationshipType": uid("Rtyp", 1), "from": {"event": {"event": uid("Even", 31)}}, "to": {"event": {"event": uid("Even", 32)}}}],
}
DELETED = uid("Even", 30)


def expect(answer, *statuses):
    assert answer[0] in statuses, (answer[0], answer[2][:2000])


def make():
    expect(request(java, "POST", "/api/userRoles", {"id": uid("Role", 1), "name": "Corpus T role", "authorities": ["F_EXPORT_DATA"]}), 201)
    for name, (superuser, capture, search) in USERS.items():
        expect(request(java, "POST", "/api/users", {"id": uid("User", NUMBERS[name]), "username": name, "password": PASSWORD, "firstName": "Corpus", "surname": name,
                       "userRoles": [{"id": "yrB6vc5Ip3r" if superuser else uid("Role", 1)}], "organisationUnits": [{"id": u} for u in capture],
                       "teiSearchOrganisationUnits": [{"id": u} for u in search]}), 201)
    expect(request(java, "POST", "/api/userGroups", {"id": uid("Grou", 1), "name": "Corpus T group", "users": [ref("User", 4)]}), 201)
    expect(request(java, "POST", "/api/metadata", METADATA), 200)
    expect(request(java, "POST", "/api/maintenance/categoryOptionComboUpdate"), 200, 204)
    # the import gives the stage of an event program the sharing of its program
    for n, public in STAGES.items():
        expect(request(java, "PUT", f"/api/sharing?type=programStage&id={uid('Stag', n)}", {"object": {"publicAccess": public}}), 200)
    answer = request(java, "POST", "/api/tracker?async=false", TRACKER, "crptsuper")
    assert answer[0] == 200, json.dumps(json.loads(answer[2])["validationReport"], indent=1)[:3000]
    expect(request(java, "POST", "/api/tracker?async=false&importStrategy=DELETE", {"events": [{"event": DELETED}]}, "crptsuper"), 200)


def remove():
    gone = {"events": [{"event": uid("Even", e[0])} for e in EVENTS if uid("Even", e[0]) != DELETED],
            "trackedEntities": [{"trackedEntity": uid("Enti", 1)}]}
    answers = [request(java, "POST", "/api/tracker?async=false&importStrategy=DELETE", gone, "crptsuper")]
    # what was deleted is only marked, and keeps the programs
    for kind in ("Relationship", "Event", "Enrollment", "TrackedEntity"):
        answers.append(request(java, "POST", f"/api/maintenance?softDeleted{kind}Removal=true"))
    combos = json.loads(request(java, "GET", f"/api/categoryOptionCombos?paging=false&fields=id&filter=categoryCombo.id:eq:{uid('Ccom', 1)}")[2])
    metadata = [f"{kind}/{o['id']}" for kind in ("relationshipTypes", "programStages", "programs", "trackedEntityTypes") for o in METADATA[kind]]
    metadata += [f"categoryOptionCombos/{o['id']}" for o in combos["categoryOptionCombos"]]
    metadata += [f"{kind}/{o['id']}" for kind in ("categoryCombos", "categories", "categoryOptions") for o in METADATA[kind]]
    for path in metadata + [f"userGroups/{uid('Grou', 1)}"] + [f"users/{uid('User', n)}" for n in NUMBERS.values()] + [f"userRoles/{uid('Role', 1)}"]:
        answers.append(request(java, "DELETE", "/api/" + path))
    for answer in answers:
        if answer[0] not in (200, 204):
            print("not removed:", answer[0], answer[2][:600])


def cases():
    """(user, path, whether Java may have answered)"""
    one = "/api/tracker/events/" + uid("Even", 1)
    for user in [*USERS, "admin"]:
        for e in EVENTS:
            yield user, "/api/tracker/events/" + uid("Even", e[0]), False
        yield user, "/api/tracker/events/CrpTNothing", False
        yield user, "/api/tracker/events/" + uid("Even", 40), True
    for q in ["*", ":all", "*,!relationships", "!event", "event", "event,event", "event,!event", "!event,*", "event,dataValues", "dataValues[value]", "dataValues[!value]", "dataValues[*]", "dataValues[:all,!createdBy]",
              "dataValues[createdBy[uid]]", "dataValues[createdBy[!uid]]", "*,dataValues[value]", "*,!dataValues[value]", "!dataValues[value],event", "dataValues(value)", "dataValues[value", "dataValues[value],status",
              "dataValues[]", "dataValues[,]", "dataValues[nothing]", "nothing", "nothing[a]", "", ",", "event,,status", "event;status", "event!status", "!", "!*", "!:all", "event , status", "ev ent", "notes[note,createdBy]",
              "notes[createdBy[displayName]],assignedUser", "assignedUser[displayName,name]", "geometry[type]", "geometry[nothing]", "createdAt[x]", "event[x]", "relationships", "relationships[relationship]", "trackedEntity,enrollment,scheduledAt",
              "followUp,deleted", "Event", "event.status", "dataValues.value", "*,*", "dataValues[value],dataValues[dataElement]", "dataValues,dataValues[value]", "dataValues[value],dataValues", "event:x", "a:all",
              "createdBy[uid,username],updatedBy[:all]", "attributeOptionCombo,attributeCategoryOptions", "completedBy,completedAt"]:
        for user in ("crptsuper", "crptcapture"):
            yield user, f"{one}?fields={q.replace(' ', '%20')}", False
    for q in ["event]", "[event]", "event~rename(e)", "dataValues~size", "dataValues~keyBy(dataElement)", "dataValues~pluck(value)", "event::size", "event|rename(e)", "event~nothing", ":simple", "*,dataValues[:simple]", ":owner", "dataValues~isEmpty", "event~rename"]:
        yield "crptsuper", f"{one}?fields={q}", True
    yield "crptsuper", one + "?fields=event&fields=status", False
    yield "crptsuper", one + "?fields=&fields=status", False
    for q in ["idScheme=UID", "idScheme=UID&programIdScheme=UID", "nothing=x", "includeDeleted=true", "locale=fr"]:
        yield "crptsuper", f"{one}?{q}", False
    for q in ["idScheme=CODE", "idScheme=NAME", "dataElementIdScheme=NAME", "programIdScheme=CODE", "idScheme=ATTRIBUTE:CrpTAttr001", "idScheme=nothing", "idScheme=", "idScheme=uid", "programIdScheme=CODE&programIdScheme=UID"]:
        yield "crptsuper", f"{one}?{q}", True
    for path in ["/api/tracker/events/short", "/api/tracker/events/1rpTEven001", "/api/tracker/events/" + uid("Even", 31) + "?fields=*", "/api/tracker/events/" + uid("Even", 32) + "?fields=relationships",
                 one + "/", one + ".csv", one + ".xml", "/api/tracker/events", one + "/changeLogs"]:
        yield "crptsuper", path, True
    yield "crptsuper", "/api/tracker/events/" + uid("Even", 31), False
    for path in (one + ".json", "/api/42/tracker/events/" + uid("Even", 1)):
        yield "crptsuper", path, False


def same(a, b):
    if a == b or a[0] != b[0]:
        return a == b
    try:
        equal = json.loads(a[2]) == json.loads(b[2]) and sorted(a[2]) == sorted(b[2])
    except ValueError:
        return False
    # the tag is that of the bytes
    return equal and all([h for h in a[1] if h[0] != "etag"] == [h for h in x[1] if h[0] != "etag"] for x in (a, b))


def fallbacks(since):
    r = subprocess.run(["docker", "logs", "--since", f"{since:.6f}", container], capture_output=True, text=True)
    return re.findall(r'fallback to Java.*?path=(\S+).*?reason="?([^"\n]*)', re.sub(r"\x1b\[[0-9;]*m", "", r.stdout + r.stderr))


bad = count = rust = 0
statuses, read = {}, {}
try:
    make()
    for user in [*USERS, "admin"]:  # the gateway knows a session by its login
        sessions.pop(user, None)
        expect(request(gateway, "GET", "/api/me?fields=id", user=user), 200)
    for user, path, may_be_java in cases():
        start = time.time()
        a, b = request(java, "GET", path, user=user), request(gateway, "GET", path, user=user)
        left = [] if may_be_java else fallbacks(start)
        count += 1
        statuses[a[0]] = statuses.get(a[0], 0) + 1
        rust += not may_be_java
        if a[0] == 200 and "?" not in path and path[-3:].isdigit():
            read.setdefault(user, set()).add(int(path[-3:]))
        if not same(a, b) or left:
            bad += 1
            print("FAIL", user, path, left and f"left to Java: {left}")
            if not same(a, b):
                print("  java   ", a, "\n  gateway", b)
finally:
    remove()
print("events read:", {user: sorted(events) for user, events in read.items()})
print("answers by status:", dict(sorted(statuses.items())), "answered by Rust:", rust)
print(f"tracker: {count - bad} of {count} equal")
sys.exit(bad > 0)
