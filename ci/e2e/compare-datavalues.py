#!/usr/bin/env python3
"""Compares the entry of data values (/api/dataValues) through the gateway with Java, on the stack of compare-writes.sh.

    compare-datavalues.py <java url> <gateway url> <db container> <gateway container> <audit log> [<text>]

It imports the metadata it needs. With a text, only the cases with it in their name.

Each case starts with the same values, sends one request to Java or to the gateway, and compares the
answer with its headers, the values, their history, the periods, the audits (rows and log lines) and
what Java answers about the value afterwards. The gateway's log tells whether Rust has answered; a
case that has to be Java's says so.
"""
import base64, datetime, difflib, gzip, http.client, json, re, subprocess, sys, time
from urllib.parse import quote, urlsplit

java, gateway = urlsplit(sys.argv[1]), urlsplit(sys.argv[2])
db, gateway_container, audit_log = sys.argv[3:6]
only = sys.argv[6] if len(sys.argv) > 6 else ""
USERS = {"admin": "district", "corpusentry": "Corpus123!", "corpusreader": "Corpus123!"}
IGNORED = {"date", "set-cookie", "transfer-encoding", "connection", "keep-alive", "x-request-id"}
ROOT = "/api/dataValues"

psql = subprocess.Popen(["docker", "exec", "-i", db, "psql", "-U", "dhis", "-d", "dhis", "-qtA", "-v", "ON_ERROR_STOP=1"],
                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)


def sql(q):
    psql.stdin.write(q + ";\n\\echo <end>\n")
    psql.stdin.flush()
    lines = []
    while (line := psql.stdout.readline()) != "<end>\n":
        assert line, "psql has ended: " + q
        lines.append(line)
    return "".join(lines).strip()


def login(user):
    return {"Authorization": "Basic " + base64.b64encode(f"{user}:{USERS[user]}".encode()).decode()}


def session():
    """Of admin in Java, for what is not compared: a login takes longer than everything else."""
    c = http.client.HTTPConnection(java.hostname, java.port, timeout=60)
    c.request("GET", "/api/me?fields=id", headers=login("admin"))
    r = c.getresponse()
    assert r.status == 200, r.read()
    cookies = "; ".join(v.split(";")[0] for k, v in r.getheaders() if k.lower() == "set-cookie")
    c.close()
    return {"Cookie": cookies}


def request(base, method, path, body=None, user="admin", headers={}, identity=None):
    c = http.client.HTTPConnection(base.hostname, base.port, timeout=60)
    h = identity or login(user)
    if body is not None:
        h["Content-Type"] = "application/json"
        body = (body if isinstance(body, str) else json.dumps(body)).encode()
    c.request(method, path, body, h | headers)
    r = c.getresponse()
    text = r.read().decode()
    c.close()
    return r.status, sorted((k.lower(), v) for k, v in r.getheaders() if k.lower() not in IGNORED), text


def fallbacks(since):
    r = subprocess.run(["docker", "logs", "--since", f"{since:.6f}", gateway_container], capture_output=True, text=True)
    return re.findall(r'fallback to Java.*?reason="?([^"\n]*)', re.sub(r"\x1b\[[0-9;]*m", "", r.stdout + r.stderr))


# --- metadata ---
ref = lambda uid: {"id": uid}
TYPES = ["NUMBER", "INTEGER", "INTEGER_POSITIVE", "INTEGER_NEGATIVE", "INTEGER_ZERO_OR_POSITIVE", "PERCENTAGE", "UNIT_INTERVAL",
         "TEXT", "LONG_TEXT", "LETTER", "BOOLEAN", "TRUE_ONLY", "DATE", "DATETIME", "TIME", "EMAIL", "PHONE_NUMBER", "URL", "COORDINATE"]
OF_TYPE = {t: f"CrpDvTyp{i:03}" for i, t in enumerate(TYPES)}
OPTION, MULTI, COMMENT, BY_CATEGORY, TWICE, NOWHERE = (f"CrpDvElm{i:03}" for i in range(6))
OPEN, CLOSED, FAR, OTHER = (f"CrpDvUni{i:03}" for i in range(4))
MONTHLY, DAILY, WEEKLY, ATTRIBUTE, EXPIRING, FUTURE, INPUT, PRIVATE, YEARLY = (f"CrpDvSet{i:03}" for i in range(9))
IN_SET = {s: f"CrpDvOnl{i:03}" for i, s in enumerate((DAILY, WEEKLY, ATTRIBUTE, EXPIRING, FUTURE, INPUT, PRIVATE, YEARLY))}
OPTIONS = [f"CrpDvCop{i:03}" for i in range(6)]  # 0, 1: category; 2, 3: attribute; 4: dates; 5: units
COMBOS = [f"CrpDvCoc{i:03}" for i in range(6)]
NUMBER = OF_TYPE["NUMBER"]
today = datetime.date.today()
month = lambda n: f"{(today.year * 12 + today.month - 1 + n) // 12}{(today.year * 12 + today.month - 1 + n) % 12 + 1:02}"


def metadata():
    everyone = {"public": "rwrw----", "users": {}, "userGroups": {}}
    default = json.loads(request(java, "GET", "/api/categoryCombos?filter=name:eq:default&fields=id")[2])["categoryCombos"][0]
    element = lambda uid, value_type="NUMBER", **more: {
        "id": uid, "name": "Data value " + uid, "shortName": uid, "valueType": value_type, "domainType": "AGGREGATE", "aggregationType": "NONE",
        "categoryCombo": default, "sharing": everyone} | more
    elements = [element(uid, t) for t, uid in OF_TYPE.items()] + [element(uid) for uid in (*IN_SET.values(), TWICE, NOWHERE)] + [
        element(OPTION, "TEXT", optionSet=ref("CrpDvOps001")), element(MULTI, "MULTI_TEXT", optionSet=ref("CrpDvOps002")),
        element(COMMENT, "TEXT", commentOptionSet=ref("CrpDvOps001")), element(BY_CATEGORY, categoryCombo=ref("CrpDvCco001"))]
    data_set = lambda uid, period, members, **more: {
        "id": uid, "name": "Data value " + uid, "shortName": uid, "periodType": period, "categoryCombo": default, "sharing": everyone,
        "openFuturePeriods": 0, "expiryDays": 0, "organisationUnits": [ref(OPEN), ref(CLOSED), ref(FAR)],
        "dataSetElements": [{"dataSet": ref(uid), "dataElement": ref(m)} for m in members]} | more
    one = lambda uid, period, **more: data_set(uid, period, [IN_SET[uid]] + ([TWICE] if uid in (DAILY, WEEKLY) else []), **more)
    category = lambda n, options, kind: {
        "id": f"CrpDvCat00{n}", "name": f"Data value category {n}", "shortName": f"Data value category {n}", "dataDimensionType": kind,
        "sharing": everyone, "categoryOptions": [ref(o) for o in options]}
    combo = lambda n, combos, kind: {
        "id": f"CrpDvCco00{n}", "name": f"Data value combo {n}", "dataDimensionType": kind, "sharing": everyone, "categories": [ref(f"CrpDvCat00{n}")],
        "categoryOptionCombos": [ref(c) for c in combos]}
    own = lambda uid, n: {"id": uid, "name": f"Data value option {n}", "categoryCombo": ref("CrpDvCco001" if n < 2 else "CrpDvCco002"),
                          "categoryOptions": [ref(OPTIONS[n])]}
    options = [{"id": f"CrpDvOpt00{i}", "name": f"Data value {c}", "code": c, "sortOrder": i % 3 + 1, "optionSet": ref(f"CrpDvOps00{1 + i // 3}")}
               for i, c in enumerate(("one", "two", "a,b", "red", "blue", "green"))]
    top = json.loads(request(java, "GET", "/api/organisationUnits?level=1&fields=id&pageSize=1")[2])["organisationUnits"][0]
    unit = lambda uid, **more: {"id": uid, "name": "Data value " + uid, "shortName": uid, "openingDate": "2010-01-01", "parent": top} | more
    user = lambda n, name, authorities, units: (
        {"id": f"CrpDvRol00{n}", "name": f"Data value role {n}", "authorities": authorities},
        {"id": f"CrpDvUsr00{n}", "username": name, "password": "Corpus123!", "firstName": "Data", "surname": "Values",
         "userRoles": [ref(f"CrpDvRol00{n}")], "organisationUnits": [ref(u) for u in units], "dataViewOrganisationUnits": []})
    users = [user(1, "corpusentry", ["F_DATAVALUE_ADD"], [OPEN, CLOSED]), user(2, "corpusreader", ["F_DATAELEMENT_PUBLIC_ADD"], [OPEN])]
    period = lambda n, **more: {"period": {"id": month(n)}} | more
    body = {
        "options": options,
        "optionSets": [{"id": f"CrpDvOps00{i + 1}", "name": f"Data value options {i}", "valueType": ("TEXT", "MULTI_TEXT")[i], "sharing": everyone,
                        "options": [ref(o["id"]) for o in options[3 * i:3 * i + 3]]} for i in range(2)],
        "categoryOptions": [{"id": o, "name": f"Data value option {i}", "shortName": f"Data value option {i}", "sharing": everyone if i != 3 else everyone | {"public": "r-------"}}
                            | ({"startDate": "2024-02-10T00:00:00.000", "endDate": "2024-04-10T00:00:00.000"} if i == 4 else {})
                            | ({"organisationUnits": [ref(FAR)]} if i == 5 else {}) for i, o in enumerate(OPTIONS)],
        "categories": [category(1, OPTIONS[:2], "DISAGGREGATION"), category(2, OPTIONS[2:], "ATTRIBUTE")],
        "categoryCombos": [combo(1, COMBOS[:2], "DISAGGREGATION"), combo(2, COMBOS[2:], "ATTRIBUTE")],
        "categoryOptionCombos": [own(c, n) for n, c in enumerate(COMBOS)],
        "organisationUnits": [unit(OPEN), unit(CLOSED, closedDate="2024-02-15T00:00:00.000"), unit(FAR), unit(OTHER)],
        "dataElements": elements,
        "dataSets": [data_set(MONTHLY, "Monthly", [*OF_TYPE.values(), OPTION, MULTI, COMMENT, BY_CATEGORY]), one(DAILY, "Daily"), one(WEEKLY, "Weekly"),
                     one(ATTRIBUTE, "Monthly", categoryCombo=ref("CrpDvCco002")), one(EXPIRING, "Monthly", expiryDays=3), one(FUTURE, "Monthly", openFuturePeriods=3),
                     one(INPUT, "Monthly", dataInputPeriods=[period(-1), period(-2, openingDate="2020-01-01", closingDate="2099-01-01"),
                                                             period(-3, openingDate="2020-01-01", closingDate="2020-02-01"), period(0, openingDate="2099-01-01")]),
                     one(PRIVATE, "Monthly", sharing=everyone | {"public": "rwr-----"}), one(YEARLY, "Yearly")],
        "userRoles": [r for r, _ in users], "users": [u for _, u in users]}
    # in Java's order of types within one import, the combos of options would come too late
    for part in (("options", "optionSets"), ("organisationUnits",), ("categoryOptions", "categories", "categoryCombos", "categoryOptionCombos"),
                 ("dataElements",), ("dataSets",), ("userRoles",), ("users",)):
        status, _, text = request(java, "POST", "/api/metadata?importStrategy=CREATE_AND_UPDATE&skipSharing=false", {k: body[k] for k in part})
        assert status == 200, (part, status, text[:3000])


# --- cases ---
DEFAULT = None
CASES = []


def case(name, method, query=None, body=None, by="rust", path="", form=None, **more):
    url = ROOT + path + ("?" + "&".join(f"{k}={quote(str(v), safe='')}" for k, v in query.items()) if query else "")
    if form is not None:
        body = "&".join(f"{k}={quote(str(v), safe='')}" for k, v in form.items())
        more["headers"] = {"Content-Type": "application/x-www-form-urlencoded"}
    CASES.append({"name": name, "method": method, "url": url, "body": body, "by": by} | more)


key = lambda de=NUMBER, pe="202401", ou=OPEN, **more: {"de": de, "pe": pe, "ou": ou} | more
PRESENT, GONE, NEW, PLAIN = key(), key(pe="202402"), key(pe="202310"), key(OF_TYPE["TEXT"])
# what is there when a case begins: key, value, comment, follow-up, deleted
START = [(PRESENT, "1", "a comment", True, False), (GONE, None, "old comment", None, True), (PLAIN, "x\"é", None, False, False),
         (key(BY_CATEGORY, coc=COMBOS[0]), "5", None, None, False), (key(IN_SET[ATTRIBUTE], aoc=COMBOS[2]), "6", None, None, False),
         (key(IN_SET[ATTRIBUTE], aoc=COMBOS[3]), "7", None, None, False), (key(COMMENT), None, "one", None, False), (key(ou=FAR), "8", None, None, False)]


def cases():
    for name, k in (("new", NEW), ("present", PRESENT), ("deleted", GONE), ("plain", PLAIN)):
        empty = "rust" if name in ("present", "plain") else "java"
        case(f"{name}: value", "POST", k | {"value": "12"})
        case(f"{name}: value and comment", "POST", k | {"value": "12", "comment": "why é\"?"})
        case(f"{name}: value, follow-up", "POST", k | {"value": "12", "followUp": "true"})
        case(f"{name}: value, no follow-up", "POST", k | {"value": "12", "followUp": "false"})
        case(f"{name}: comment", "POST", k | {"comment": "only"})
        case(f"{name}: empty comment", "POST", k | {"comment": ""}, by="java" if name == "new" else "rust")
        case(f"{name}: follow-up only", "POST", k | {"followUp": "true"}, by="java" if name == "new" else "rust")
        case(f"{name}: nothing", "POST", k, by="java" if name == "new" else "rust")
        case(f"{name}: empty value", "POST", k | {"value": ""}, by="java" if name == "new" else "rust")
        case(f"{name}: empty value with a comment", "POST", k | {"value": "", "comment": "c"})
        case(f"{name}: empty value, follow-up", "POST", k | {"value": "", "followUp": "true"}, by="java" if name in ("new", "plain") else "rust")
        case(f"{name}: delete", "DELETE", k, by="java" if name == "new" else "rust")
        case(f"{name}: delete, force", "DELETE", k | {"force": "true"}, by="java" if name == "new" else "rust")
        case(f"{name}: value, force", "POST", k | {"value": "12", "force": "true"})
        case(f"{name}: with its data set", "POST", k | {"value": "12", "ds": MONTHLY})
        case(f"{name}: another data set", "POST", k | {"value": "12", "ds": DAILY}, by="java")
        case(f"{name}: form", "POST", form=k | {"value": "1 2+é" if name == "plain" else "12"})
        case(f"{name}: form and parameters", "POST", k, form={"value": "12"})
        case(f"{name}: get", "GET", k, by=empty)
        case(f"{name}: head", "HEAD", k, by=empty)
        for user in ("corpusentry", "corpusreader"):
            case(f"{name}: value by {user}", "POST", k | {"value": "12"}, user=user, by="rust" if user == "corpusentry" else "java")
            case(f"{name}: get by {user}", "GET", k, user=user, by=empty)
            case(f"{name}: delete by {user}", "DELETE", k, user=user, by="rust" if user == "corpusentry" and name != "new" else "java")
            case(f"{name}: follow-up by {user}", "PUT", body=body_of(k) | {"followup": True}, path="/followup", user=user,
                 by="rust" if name != "new" else "java")
        for on in (True, False, None):
            case(f"{name}: follow-up {on}", "PUT", body=body_of(k) | {"followup": on}, path="/followup",
                 by="java" if name == "new" or on is None else "rust")
        json_body = body_of(k)
        case(f"{name}: json", "POST", body=json_body | {"value": "12"})
        case(f"{name}: json, a number", "POST", body=json.dumps(json_body | {"value": 0}).replace(": 0}", ": 1.50}"))
        case(f"{name}: json, everything", "POST", body=json_body | {
            "value": "12", "comment": "c", "followUp": True, "force": True, "dataSet": MONTHLY, "storedBy": "me", "unknown": [1]})
        case(f"{name}: json, no value", "POST", body=json_body, by="java" if name == "new" else "rust")
        case(f"{name}: json, empty value", "POST", body=json_body | {"value": ""}, by="java" if name == "new" else "rust")
        case(f"{name}: json, dates", "POST", body=json_body | {"value": "12", "created": "2024-01-01"}, by="java")
    values = {
        "NUMBER": ["0", "-0", "1.5", "-12.25", "007", "1e3", "1,5", "x", " ", "1."], "INTEGER": ["5", "5.0", "-5", "5.5", "2147483648", "-0"],
        "INTEGER_POSITIVE": ["1", "0"], "INTEGER_NEGATIVE": ["-1", "1"], "INTEGER_ZERO_OR_POSITIVE": ["0", "-1"], "PERCENTAGE": ["100", "101"],
        "UNIT_INTERVAL": ["0.5", "2"], "TEXT": ["é €😀 <b>&\"'\\", "a\nb", "x" * 50000, "x" * 50001], "LONG_TEXT": ["a\tb"], "LETTER": ["a", "ab"],
        "BOOLEAN": ["true", "True", "yes", "N", "0", "f", "2", "maybe"], "TRUE_ONLY": ["true", "1", "false"], "DATE": ["2024-02-29", "2024-02-30", "x"]}
    wrong = {("NUMBER", v) for v in ("007", "1e3", "1,5", "x", "1.")} | {("INTEGER", v) for v in ("5.5", "2147483648", "-0")} | {
        ("INTEGER_POSITIVE", "0"), ("INTEGER_NEGATIVE", "1"), ("INTEGER_ZERO_OR_POSITIVE", "-1"), ("PERCENTAGE", "101"), ("UNIT_INTERVAL", "2"),
        ("TEXT", "x" * 50001), ("LETTER", "ab"), ("BOOLEAN", "2"), ("BOOLEAN", "maybe"), ("TRUE_ONLY", "false"), ("DATE", "2024-02-30"), ("DATE", "x")}
    for value_type, given in values.items():
        for v in given:
            case(f"{value_type}: {v[:30]!r} ({len(v)})", "POST", form=key(OF_TYPE[value_type], "202310", value=v), by="java" if (value_type, v) in wrong else "rust")
    for value_type, v in (("DATETIME", "2024-01-01T10:00"), ("TIME", "10:30"), ("EMAIL", "a@b.org"), ("PHONE_NUMBER", "+27821234567"), ("URL", "http://a.org"), ("COORDINATE", "[1.5,2.5]")):
        case(f"{value_type}: {v}", "POST", key(OF_TYPE[value_type], "202310", value=v), by="java")
    for de, v, by in ((OPTION, "one", "rust"), (OPTION, "a,b", "rust"), (OPTION, "three", "java"), (OPTION, "one,two", "java"), (MULTI, "red", "rust"),
                      (MULTI, "red,blue", "rust"), (MULTI, "red,pink", "java"), (MULTI, "red,", "java")):
        case(f"option {de}: {v}", "POST", key(de, "202310", value=v), by=by)
    case("comment of its options", "POST", key(COMMENT, "202310", value="v", comment="two"))
    case("comment not of its options", "POST", key(COMMENT, "202310", value="v", comment="three"), by="java")
    case("comment alone, of its options", "POST", key(COMMENT, comment="two"))
    case("comment alone: get", "GET", key(COMMENT), by="java")
    case("comment alone: json", "POST", body=body_of(key(COMMENT)))
    case("comment alone: follow-up", "PUT", body=body_of(key(COMMENT)) | {"followup": True}, path="/followup", by="java")
    case("longest comment", "POST", form=NEW | {"value": "1", "comment": "é" * 5000})
    case("comment too long", "POST", form=NEW | {"value": "1", "comment": "é" * 5001}, by="java")
    for co in (*COMBOS[:3], "default"):
        co_ = DEFAULT if co == "default" else co
        by = "rust" if co in COMBOS[:2] else "java"
        for user in ("admin", "corpusentry"):
            case(f"category option combo {co}, {user}", "POST", key(BY_CATEGORY, co=co_, value="3"), by=by, user=user)
        case(f"category option combo {co}: get", "GET", key(BY_CATEGORY, co=co_), by="rust" if co == COMBOS[0] else "java")
        case(f"category option combo {co}: delete", "DELETE", key(BY_CATEGORY, co=co_), by="rust" if co == COMBOS[0] else "java")
    case("category option combo missing", "POST", key(BY_CATEGORY, value="3"), by="java")
    case("default combo named", "POST", NEW | {"co": DEFAULT, "value": "3"})
    attribute = IN_SET[ATTRIBUTE]
    for n in range(2, 6):
        pe, ou = ("202403", OPEN)
        options = {"cc": "CrpDvCco002", "cp": OPTIONS[n]}
        for user in ("admin", "corpusentry"):
            by = "java" if n == 5 or n == 3 and user == "corpusentry" else "rust"
            case(f"attribute option {n}, {user}", "POST", key(attribute, pe, ou, value="4") | options, by=by, user=user)
            case(f"attribute option {n}, {user}: json", "POST", user=user, by=by, body=body_of(key(attribute, pe, ou)) | {
                "value": "4", "attribute": {"combo": "CrpDvCco002", "options": [OPTIONS[n]]}})
            case(f"attribute option {n}, {user}: get", "GET", key(attribute) | options, user=user,
                 by="rust" if n == 2 or n == 3 and user == "admin" else "java")
        case(f"attribute option {n}: delete", "DELETE", key(attribute) | options, by="rust" if n in (2, 3) else "java")
        case(f"attribute option {n}: follow-up", "PUT", path="/followup", by="rust" if n in (2, 3) else "java", body=body_of(key(attribute)) | {
            "followup": True, "attributeOptionCombo": COMBOS[n]})
    for pe, by in (("202401", "java"), ("202402", "rust"), ("202404", "rust"), ("202405", "java")):
        case(f"attribute option with dates in {pe}", "POST", key(attribute, pe, value="4", cc="CrpDvCco002", cp=OPTIONS[4]), by=by)
    case("attribute option of a unit", "POST", key(attribute, ou=FAR, value="4", cc="CrpDvCco002", cp=OPTIONS[5]))
    case("attribute option combo missing", "POST", key(attribute, value="4"), by="java")
    case("attribute options without a combo", "POST", NEW | {"value": "4", "cp": OPTIONS[2]})
    case("attribute combo without options", "POST", key(attribute, value="4", cc="CrpDvCco002"), by="java")
    case("two attribute options of one", "POST", key(attribute, value="4", cc="CrpDvCco002", cp=f"{OPTIONS[2]};{OPTIONS[3]}"), by="java")
    for de, periods in (
            (IN_SET[DAILY], {"20240101": "rust", "2024-01-02": "rust", "20240230": "java", "202401": "java"}),
            (IN_SET[WEEKLY], {"2024W1": "rust", "2024W01": "rust", "2020W53": "rust", "2024W53": "java", "2024SunW1": "java"}),
            (IN_SET[YEARLY], {"2024": "rust", "2024April": "java"}), (NUMBER, {"2023-11": "rust", "202313": "java", "x": "java", "2024Q1": "java", month(-1): "rust", month(0): "java", month(1): "java"}),
            (IN_SET[FUTURE], {month(0): "rust", month(2): "rust", month(3): "java"}), (IN_SET[EXPIRING], {"202401": "rust"}),
            (IN_SET[INPUT], {month(-1): "rust", month(-2): "rust", month(-3): "java", month(-4): "java", month(0): "java"})):
        for pe, by in periods.items():
            for user in ("admin", "corpusentry"):
                by_ = "java" if de == IN_SET[EXPIRING] and user == "corpusentry" else by
                case(f"period {pe} of {de}, {user}", "POST", key(de, pe, value="1"), by=by_, user=user)
    case("closed period, force", "POST", key(IN_SET[INPUT], month(-4), value="1", force="true"))
    case("closed period, force, by corpusentry", "POST", key(IN_SET[INPUT], month(-4), value="1", force="true"), by="java", user="corpusentry")
    for pe, by in (("202401", "rust"), ("202402", "rust"), ("202403", "java"), ("200912", "java")):
        case(f"closed unit in {pe}", "POST", key(pe=pe, ou=CLOSED, value="1"), by=by)
        case(f"closed unit in {pe}, force", "POST", key(pe=pe, ou=CLOSED, value="1", force="true"))
    for user in ("admin", "corpusentry"):
        by = "rust" if user == "admin" else "java"
        case(f"unit of others, {user}", "POST", key(ou=FAR, value="1"), by=by, user=user)
        case(f"unit of others, {user}: get", "GET", key(ou=FAR), by=by, user=user)
        case(f"unit not of the set, {user}", "POST", key(ou=OTHER, value="1"), by="java", user=user)
        case(f"private data set, {user}", "POST", key(IN_SET[PRIVATE], value="1"), by=by, user=user)
    case("element of two sets", "POST", key(TWICE, "20240101", value="1"), by="java")
    case("element of two sets, one named", "POST", key(TWICE, "20240101", value="1", ds=DAILY))
    case("element of no set", "POST", key(NOWHERE, value="1"), by="java")
    for name, change in {"no element": {"de": ""}, "unknown element": {"de": "CrpDvNone01"}, "no uid": {"de": "x"}, "unknown unit": {"ou": "CrpDvNone01"},
                         "no period": {"pe": ""}, "unknown combo": {"co": "CrpDvNone01"}, "unknown set": {"ds": "CrpDvNone01"}}.items():
        case(name, "POST", NEW | {"value": "1"} | change, by="java")
    case("force: 1", "POST", NEW | {"value": "1", "force": "1"}, by="java")
    case("xml wanted", "GET", PRESENT, by="java", headers={"Accept": "application/xml"})
    both = [body_of(k) | {"followup": f} for k, f in ((PRESENT, False), (PLAIN, True))]
    case("follow-ups", "PUT", path="/followups", body={"values": both})
    case("follow-ups by corpusentry", "PUT", path="/followups", body={"values": both}, user="corpusentry")
    case("follow-ups, one deleted", "PUT", path="/followups", body={"values": both + [body_of(GONE) | {"followup": True}]})
    case("follow-ups, one not there", "PUT", path="/followups", body={"values": both + [body_of(NEW) | {"followup": True}]}, by="java")
    case("follow-ups, one twice", "PUT", path="/followups", body={"values": both + both[:1]}, by="java")
    case("follow-ups: none", "PUT", path="/followups", body={"values": []}, by="java")
    case("follow-ups: null", "PUT", path="/followups", body={"values": None}, by="java")


def body_of(k):
    names = {"de": "dataElement", "pe": "period", "ou": "orgUnit", "co": "categoryOptionCombo"}
    return {names[n]: v for n, v in k.items()}


def prepare():
    sql("delete from datavalue")
    literal = lambda v: "null" if v is None else str(v).lower() if isinstance(v, bool) else "'" + v.replace("'", "''") + "'"
    rows = ",".join("(" + ",".join(literal(v) for v in (k["de"], k["pe"], k["ou"], k.get("coc", DEFAULT), k.get("aoc", DEFAULT), *values)) + ")"
                    for k, *values in START)
    sql("select set_config('dhis2.user', 'someone', false)")
    sql("insert into datavalue (dataelementid, periodid, sourceid, categoryoptioncomboid, attributeoptioncomboid, value, comment, followup, deleted, created, lastupdated) "
        "select de.dataelementid, pe.periodid, ou.organisationunitid, c.categoryoptioncomboid, a.categoryoptioncomboid, v.value, v.comment, v.followup::bool, v.deleted, '2024-06-01', '2024-06-02' "
        f"from (values {rows}) v(de, pe, ou, coc, aoc, value, comment, followup, deleted) join dataelement de on de.uid = v.de join period pe on pe.iso = v.pe "
        "join organisationunit ou on ou.uid = v.ou join categoryoptioncombo c on c.uid = v.coc join categoryoptioncombo a on a.uid = v.aoc")
    sql("delete from datavalueaudit")
    sql("delete from period where iso = '202310'")  # no one else uses it
    sql("delete from audit where auditscope = 'AGGREGATE'")


def audits(since, success):
    """Java writes them some time after its answer."""
    query = ("select coalesce(json_agg(to_jsonb(a) - 'auditid' - 'createdat' - 'data' || jsonb_build_object('data', encode(data, 'hex')) order by attributes), '[]') "
             "from audit a where auditscope = 'AGGREGATE'")
    for attempt in range(40):
        rows = json.loads(sql(query))
        with open(audit_log, "rb") as f:
            f.seek(since)
            lines = re.findall(r'(\* INFO  )[-0-9T:,]{23} (.*"auditScope":"AGGREGATE".*) \(AbstractAuditConsumer.java \[', f.read().decode(errors="replace"))
        if not success or rows and len(rows) == len(lines):
            break
        time.sleep(0.05)
    for r in rows:
        r["data"] = gzip.decompress(bytes.fromhex(r["data"])).decode()
    entries = []
    for start, line in lines:
        entry = json.loads(line)
        assert re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?", entry["createdAt"]), entry
        entries.append([start, list(entry), entry | {"createdAt": "now"}])
    return rows, sorted(entries, key=lambda e: json.dumps(e[2], sort_keys=True))


def run(c, base):
    prepare()
    since = subprocess.run(["stat", "-c", "%s", audit_log], capture_output=True, text=True, check=True).stdout
    started = time.time()
    answer = request(base, c["method"], c["url"], c["body"], c.get("user", "admin"), c.get("headers", {}))
    reasons = fallbacks(started) if base is gateway else []
    success = answer[0] < 300 and c["method"] not in ("GET", "HEAD")
    names = "select (to_jsonb(d) - 'created' - 'lastupdated' - 'datavalueauditid' || jsonb_build_object('created', case when d.created > '2024-07-01' then 'now' else d.created::text end"
    rows = sql(f"{names}, 'updated', case when lastupdated > '2024-07-01' then 'now' else lastupdated::text end, 'same', created = lastupdated, "
               "'recent', abs(extract(epoch from now() at time zone 'utc' - greatest(created, lastupdated))) < 60))::text from datavalue d order by dataelementid, periodid, sourceid, categoryoptioncomboid, attributeoptioncomboid")
    history = sql(f"{names}))::text from datavalueaudit d order by datavalueauditid")
    period = sql("select to_jsonb(p) - 'periodid' from period p where iso = '202310'")
    # the period has another id each time
    number = sql("select periodid from period where iso = '202310'")
    masked = lambda text: re.sub(rf'"periodid": {number}\b', '"periodid": "new"', text) if number else text
    then = [request(java, "GET", f"{ROOT}?" + "&".join(f"{k}={v}" for k, v in k_.items() if k != "coc" and k != "aoc"), identity=ADMIN)[::2] for k_ in (PRESENT, GONE, NEW, PLAIN)]
    return {"answer": answer, "values": masked(rows).splitlines(), "history": masked(history).splitlines(), "period": period,
            "audits": audits(int(since), success), "java": then}, reasons


metadata()
ADMIN = session()
DEFAULT = sql("select uid from categoryoptioncombo where name = 'default'")
for pe in ("202401", "202402"):  # which the values at the beginning are of
    request(java, "POST", f"{ROOT}?de={NUMBER}&pe={pe}&ou={OPEN}&value=1")
cases()
chosen = [c for c in CASES if only in c["name"]]
assert len({c["name"] for c in CASES}) == len(CASES), "a name is used twice"
bad = 0
for c in chosen:
    (a, _), (b, reasons) = run(c, java), run(c, gateway)
    ok = a == b and bool(reasons) == (c["by"] == "java")
    bad += not ok
    print("PASS" if ok else "FAIL", c["name"], a["answer"][0], reasons or "", flush=True)
    if not ok and c["by"] == "java" or a["answer"][0] >= 500:
        print("    java: ", a["answer"][2][:300])
    if a != b:
        text = [json.dumps(x, indent=1, ensure_ascii=False).splitlines() for x in (a, b)]
        print("\n".join("    " + line[:400] for line in list(difflib.unified_diff(*text, "java", "gateway", "", "", 1))[:40]))
sql("delete from datavalue")
print(f"data values: {len(chosen) - bad} of {len(chosen)} equal")
sys.exit(bool(bad))
