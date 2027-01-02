#!/usr/bin/env python3
"""Compares /api/userDataStore and /api/dataStore through the gateway with Java, on the stack of compare-writes.sh.

    compare-datastore.py <java url> <gateway url> <db container> <gateway container> [<text>]

It needs `corpuseditor`, whom compare-writes.py creates. With a text, only the cases with it in
their method and path.

Each case starts with the same entries, sends one request to Java or to the gateway, and compares
the answer with its headers, the rows, and what Java says about the entries afterwards: it has read
them all before, so it must notice what Rust has written (ADR 0010). The gateway's log tells
whether Rust has answered; a case that has to be Java's says so.
"""
import base64, collections, difflib, http.client, itertools, json, re, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor
from urllib.parse import quote, urlsplit

java, gateway = urlsplit(sys.argv[1]), urlsplit(sys.argv[2])
db, gateway_container = sys.argv[3], sys.argv[4]
NS = "crpuds"
STORES = {"/api/userDataStore": ("userkeyjsonvalue", "userkey"), "/api/dataStore": ("keyjsonvalue", "namespacekey")}
ROOT, (TABLE, KEY) = next(iter(STORES.items()))
USERS = {"admin": "district", "corpuseditor": "Corpus123!"}
IGNORED = {"date", "set-cookie", "transfer-encoding", "connection", "keep-alive", "x-request-id"}
START = {"obj": '{"b": 1, "a": [1, 2.50, 1e2], "z": "é\\u00e9<"}', "list": "[1, 2]", "nul": "null", "num": "5",
         "deep": '{"n": {"l": [1, 2]}, "x": null, "s": "t", "b": true}', "keys": '"named keys"'}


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


def request(base, method, path, body=None, user="admin", headers={}):
    c = http.client.HTTPConnection(base.hostname, base.port, timeout=60)
    h = {"Authorization": "Basic " + base64.b64encode(f"{user}:{USERS[user]}".encode()).decode()}
    if method in ("POST", "PUT"):
        h["Content-Type"] = "application/json"
    c.request(method, ROOT + path, body if body is None else body.encode(), h | headers)
    r = c.getresponse()
    text = r.read().decode()
    c.close()
    return r.status, sorted((k.lower(), v) for k, v in r.getheaders() if k.lower() not in IGNORED), text


sessions = {}


def prepare(method, path, body=None, user="admin"):
    """A request to Java that is not compared, in one session for each user: a login takes longer
    than everything else."""
    if user not in sessions:
        c = http.client.HTTPConnection(java.hostname, java.port, timeout=60)
        c.request("GET", "/api/me?fields=id", headers={
            "Authorization": "Basic " + base64.b64encode(f"{user}:{USERS[user]}".encode()).decode()})
        r = c.getresponse()
        r.read()
        assert r.status == 200, (user, r.status)
        sessions[user] = "; ".join(v.split(";")[0] for k, v in r.getheaders() if k.lower() == "set-cookie")
    c = http.client.HTTPConnection(java.hostname, java.port, timeout=60)
    c.request(method, ROOT + path, body if body is None else body.encode(), {"Cookie": sessions[user], "Content-Type": "application/json"})
    r = c.getresponse()
    text = r.read().decode()
    c.close()
    return r.status, text


def fallbacks(since):
    r = subprocess.run(["docker", "logs", "--since", f"{since:.6f}", gateway_container], capture_output=True, text=True)
    return re.findall(r'fallback to Java.*?reason="?([^"\n]*)', re.sub(r"\x1b\[[0-9;]*m", "", r.stdout + r.stderr))


CASES = []


def case(method, path, body=None, by="rust", **more):
    CASES.append({"method": method, "path": path, "body": body, "by": by} | more)


N = f"/{NS}"
for m in ("GET", "HEAD"):
    for p in ("", "?username=", "?username=corpuseditor", N, N + "/keys", N + "?username=corpuseditor", "/crpnone", "/crpnone/keys",
              N + "/obj", N + "/list", N + "/nul", N + "/num", N + "/none", "/crpnone/none", N + "/obj.json", N + "/obj?username=corpuseditor"):
        case(m, p)
case("GET", "", user="corpuseditor")
case("GET", N, user="corpuseditor")
case("GET", N + "/obj", user="corpuseditor")
case("GET", N + "?lastUpdated=")
case("GET", N + "/keys?lastUpdated=2020-01-01", by="java", only="/api/dataStore")
case("GET", N + "?lastUpdated=2020-01-01", by="java", only="/api/dataStore")
case("GET", N + "?lastUpdated=2020-01-01", only="/api/userDataStore")
case("GET", "/protections", by="java", only="/api/dataStore")
case("GET", "/protections?namespace=capture", by="java", only="/api/dataStore")
for namespace in ("METADATASTORE", "capture", "sms-config", "DHIS2_MAPS_APP_CORE"):  # protected
    for m in ("GET", "DELETE"):
        case(m, f"/{namespace}/crpnone", only="/api/dataStore")
        case(m, f"/{namespace}/crpnone", by="java", only="/api/dataStore", user="corpuseditor")
case("GET", N + "?username=admin", by="java", user="corpuseditor")
case("GET", N + "/obj?username=crpnobody", by="java")
case("GET", N + "/obj", by="java", headers={"Accept": "application/xml"})
case("GET", N + "/obj", headers={"Accept": "application/json"})
for v in ('"s"', "true", "null", ' {"a": 1} ', '{"a":1,"a":2}', "[]", '"é€😀"', '"\\ud83d\\ude00"', "1.10", "-0", "1E5", '{"b":1,"aa":2,"c":{"z":1}}', "123456789012345678901234567890.123"):
    case("POST", N + "/new", v)
for v in ("", "nope", "1 2", "[1,]", "{'a':1}", "01", '"\\u0000"', "[1", "\ufeff1"):
    case("POST", N + "/new", v, by="java")
case("POST", N + "/obj", "1", by="java")
case("POST", N + "/new?username=corpuseditor", "1")
case("POST", N + "/new?username=corpuseditor", "1", by="java", user="corpuseditor")
case("POST", N + "/new", "1", user="corpuseditor")
case("POST", N + "/new?encrypt=true", "1", by="java")
case("POST", N + "/new?encrypt=false", "1")
case("POST", N + "/new", "1", by="java", headers={"Content-Type": "text/plain"})
case("POST", N + "/new", "1", headers={"Content-Type": "application/json;charset=UTF-8"})
case("POST", N + "/" + "k" * 255, "1")
case("POST", N + "/" + "k" * 256, "1", by="java")
case("POST", "/crpuds%C3%A9%20x/k%27%22", "1")
case("POST", N + "/new.json", "1")
for k in ("obj", "none"):
    case("PUT", f"{N}/{k}", '{"r": 1}')
    case("PUT", f"{N}/{k}", None)
    case("PUT", f"{N}/{k}?path=", "[3]")
    case("PUT", f"{N}/{k}?username=corpuseditor", "1")
    case("PUT", f"{N}/{k}", "bad", by="java")
    case("PUT", f"{N}/{k}", "7", user="corpuseditor")
case("PUT", N + "/none?path=a&roll=2", "1")
for p in ("n", "n.l", "n.l[0]", "n.l.[1]", "n.l[7]", "x", "s", "nope", "nope.deeper", "[0]", "n.l[-1]"):
    by = "java" if p == "[0]" else "rust"  # `{,0}`, which PostgreSQL does not read
    case("PUT", f"{N}/deep?path={p}", '{"v": [1]}', by=by)
    case("PUT", f"{N}/deep?path={p}", None, by=by)
    for roll in (-1, 0, 2, 3):
        case("PUT", f"{N}/deep?path={p}&roll={roll}", '"rolled"', by=by)
for k in ("list", "nul", "num", "obj"):
    for roll in (-1, 0, 2, 3):
        case("PUT", f"{N}/{k}?roll={roll}", "9")
case("PUT", N + "/list?roll=", "9")
case("PUT", N + "/list?roll=x", "9", by="java")
case("PUT", N + "/deep?path=a}b", "9", by="java")
case("PUT", N + "/deep?path=n&path=l", "9", by="java")
for k in ("obj", "none", "keys"):
    case("DELETE", f"{N}/{k}")
case("DELETE", N)
case("DELETE", N + "?username=corpuseditor")
case("DELETE", N, user="corpuseditor")
case("DELETE", "/crpnone")
case("DELETE", N + "?username=admin", by="java", user="corpuseditor")


def unordered(text):
    """Java lists namespaces and keys as the database happens to store them, each time anew."""
    if re.fullmatch(r'\["[^{}]*"\]', text) and all(isinstance(k, str) for k in json.loads(text)):
        return sorted(json.loads(text))
    return text


def shared():
    return ROOT == "/api/dataStore"


def answered_by(c):
    """Of the shared data store, only superusers' requests are Rust's; it has no `username`."""
    if shared() and c.get("user", "admin") != "admin":
        return "java"
    return "rust" if shared() and "username=crpnobody" in c["path"] else c["by"]


def views():
    """What Java says about everything there, which also makes it remember it."""
    keys = sql(f"select distinct namespace || '/' || {KEY} from {TABLE} where namespace like '{NS}%' order by 1").splitlines()
    paths = ["", N, *(f"{N}/{k}" for k in [*START, "new", "none"])]
    answers = [(u, p, *prepare("GET", p, user=u)) for u in USERS for p in paths]
    return [(u, p, status, unordered(text)) for u, p, status, text in answers] + keys


def run(c, base):
    sql(f"delete from {TABLE} where namespace like '{NS}%'")
    for key, value in START.items():
        assert prepare("POST", f"{N}/{key}", value)[0] == 201, key
    if not shared():
        assert prepare("POST", f"{N}/obj", '"of the editor"', "corpuseditor")[0] == 201
    # With old statistics PostgreSQL reads the table or its index, which differs from connection to
    # connection: Java alone then lists the same keys in two orders.
    sql(f"analyze {TABLE}")
    views()
    started = time.time()
    ask = lambda to: request(to, c["method"], c["path"], c["body"], c.get("user", "admin"), c.get("headers", {}))
    status, headers, text = answer = ask(base)
    at_once = c["method"] != "GET" or base is java or answer == ask(java)  # the same rows: the same order
    if text.startswith('["'):  # its tag depends on the order
        headers = [h for h in headers if h[0] != "etag"]
    answer = status, headers, unordered(text), at_once
    reasons = fallbacks(started) if base is gateway else []
    rows = sql("select jsonb_pretty(jsonb_agg(to_jsonb(t) - '" + TABLE + "id' - 'uid' - 'created' - 'lastupdated' - 'encrypted_value' || jsonb_build_object("
               "'text', jbvalue::text, 'has encrypted value', encrypted_value is not null, 'same time', created = lastupdated, 'uid', length(uid), 'recent', now() at time zone 'utc' - created < '1 minute') "
               f"order by userid, {KEY})) from {TABLE} t where namespace like '{NS}%'")
    return {"answer": answer, "rows": json.loads(rows) if rows else None, "java": views()}, reasons


# --- queries: they only read, so the same entries serve them all ---
Q = "crpqry"
ENTRIES = {
    "a": '{"n": 1, "s": "Abc", "o": {"x": [1, {"y": 2.50}], "w": {"v": 1}}, "e": "", "b": true}',
    "b": '{"n": 10, "s": "abd", "z": null, "b": false}', "c": '{"n": "9", "s": "B*c%_\\\\d", "e": []}', "d": '"text"', "e1": "5", "f": "null",
    "g": '{"n": 2.5, "e": {}, "s": "5", "x-y_z": "[1,2]"}', "h": '{"n": 2147483647, "s": "É\u00e9\\"q", "o": {"x": []}}', "i": "[1, [2, 3], {\"n\": 4}]",
    "jK": '{"n": -3, "s": "a,b:c", "o": "flat"}', "k5": "true", "l": '""', "m": '{"n": 1.0, "s": "null"}'}
OPERATORS = ["null", "!null", "empty", "!empty", "in", "!in", "eq", "!eq", "neq", "ne", "lt", "lte", "le", "gt", "gte", "ge", "like", "!like", "$like",
             "!$like", "like$", "!like$", "ieq", "ilike", "!ilike", "$ilike", "!$ilike", "startswith", "!startswith", "ilike$", "!ilike$", "endswith", "!endswith"]
VALUES = ["", "1", "10", "2.5", "1.", "99999999999", "-3", "true", "null", "abc", "Abc", "A", "'5'", "a*", "%", "_", "\\", "text", "5", "a", "É", "[a,b]",
          "[Abc,5,]", "[]", "[1,2]", "{}", '{"v":1}', " ", "a:b", "'", "1" * 400]


def queries():
    for operator, value in itertools.product(OPERATORS, VALUES):
        for path in ("n", "s", "_", "."):
            yield {"filter": f"{path}:{operator}:{value}"}
    for path, operator in itertools.product(("o", "o.x", "e", "z", "b", "x-y_z", "o.x[1].y", "o.w.v", "nope"), ("null", "!null", "empty", "!empty", "eq:true", "!eq:null", "eq:null", "gt:1", "in:[1,2]")):
        yield {"filter": f"{path}:{operator}"}
    for f in ("n:eq:1,s:eq:Abc", "n:eq:1,s:eq:abd", "e:empty,n:eq:1", "n:eq:10,e:empty", "s:in:[Abc,abd],n:gt:1", "n:eq:1,", ",n:eq:1", "n", "n:foo:1", "n~eq~1", "n@eq@1", "n::eq::1",
              "n:EQ:1", "a b:eq:1", "a.b.c.d.e.f.g:eq:1", "s:eq:a,b:c", "s:eq:(a,b)", "s:in:(Abc,abd)", ""):
        for junction in (None, "AND", "OR", "or", "x"):
            yield {"filter": f} | ({"rootJunction": junction} if junction else {})
    for f in ("", "n", "n,s", "s,n", "n,n", "o.x", "o[x]", "o[x,w]", "o[x,w[v]],n", "o.x[1]", "o[x[1[y]]]", "o(x)", "n~hoist(num)", "n~hoist(a.b),s~hoist(a.c)", "o[x~hoist(y)]", "n~hoist()",
              "n~hoist(a\"b)", "n~foo(a)", "n~hoist(", "~hoist(a)", "_", "nope", "n,nope", ",n,", "a b", "a_b", "n!", "a..b", "a.b.c.d.e.f", "a.b.c.d.e.f.g", "é", "n]", "n],s", "o[x]w", "o[x],o[w]", "o,o[x]",
              "o[x],n,o[w]", ".,n", "n,.", "o[.]", "[n]", "z", "b"):
        for more in ({}, {"includeAll": "true"}, {"headless": "true"}):
            yield {"fields": f} | more
    for path, way in itertools.product(("_", ".", "n", "s", "o", "o.x", "nope", "e"), ("", ":asc", ":desc", ":nasc", ":ndesc", ":DESC", "~desc", "::desc", ":", ":bad", ":asc:x")):
        yield {"order": path + way, "pageSize": "20"}
        yield {"order": path + way, "filter": "n:gt:0", "fields": "n"}
    for page, size in itertools.product(("1", "2", "0", "-1", "99", "2147483647", "", "x", "2147483648"), ("3", "0", "-1", "99999", "2147483647", "", "x")):
        yield {"page": page, "pageSize": size}
    for name, value in itertools.product(("paging", "headless", "includeAll"), ("true", "false", "TRUE", "1", "0", "yes", "on", "Off", "no", " true ", "", "x")):
        yield {name: value, "pageSize": "3"}
    yield {"order": ""}


def query(raw):
    path = f"/{Q}?{raw}"
    answers = []
    for base in (java, gateway):
        status, headers, text = request(base, "GET", path)
        # Java's message about a value given twice has the address of the array
        masked = re.sub(r"(\[Ljava\.lang\.String;)@[0-9a-f]+", r"\1", text)
        if masked != text:
            headers = [h for h in headers if h[0] != "content-length"]
        answers.append((status, headers, masked))
    return *answers, answers[0][0]


def sent_on(raws):
    """Those of the queries that the gateway leaves to Java."""
    started = time.time()
    with ThreadPoolExecutor(8) as pool:
        list(pool.map(lambda raw: request(gateway, "GET", f"/{Q}?{raw}"), raws))
    if not fallbacks(started):
        return []
    half = len(raws) // 2
    return raws if not half else sent_on(raws[:half]) + sent_on(raws[half:])


def compare_queries():
    """Java has to be asked only for what it refuses. That is counted for all at once: they run side by side."""
    for key, value in ENTRIES.items():
        assert prepare("POST", f"/{Q}/{key}", value)[0] in (201, 409), key
    sql(f"analyze {TABLE}")
    raws = list(dict.fromkeys(
        "&".join(f"{k}={quote(v, safe='')}" for k, v in ({"fields": ".,n"} | q).items()) for q in queries()))
    raws += ["fields=n&fields=s", "fields=n&filter=n:eq:1&filter=s:eq:Abc", "fields=n&order=n&order=s", "fields=n&page=1&page=2", "fields=n&page=2&page=1&pageSize=2&pageSize=x", "fields=n&page=x&page=1",
             "fields=n&headless=true&headless=false", "fields=n&includeAll=true&includeAll=false", "fields=n&includeAll=&includeAll=true",
             "fields=n&rootJunction=OR&rootJunction=AND&filter=n:eq:1,n:eq:10", "fields=.&username=corpuseditor"]
    raws = [r for r in raws if only in "GET /" + Q + "?" + r]
    bad, refused, accepted, started = 0, 0, [], time.time()
    with ThreadPoolExecutor(8) as pool:
        for raw, (a, b, status) in zip(raws, pool.map(query, raws)):
            refused += status != 200
            if status == 200:
                accepted.append(raw)
            if a != b:
                bad += 1
                print("FAIL query", raw[:200], "\n    java   ", a[0], a[2][:300], "\n    gateway", b[0], b[2][:300])
                if a[2] == b[2]:
                    print("    headers", a[1], b[1])
    reasons = fallbacks(started)
    if len(reasons) != refused:
        bad += 1
        print("    reasons", collections.Counter(reasons))
        print(f"FAIL Java refuses {refused} queries, but has been asked for {len(reasons)}:", *sent_on(accepted), sep="\n    ")
    sql(f"delete from {TABLE} where namespace = '{Q}'")
    print(f"queries: {len(raws) - bad} of {len(raws)} equal, {len(raws) - refused} of them answered by Rust")
    return bad


failed = 0
only = sys.argv[5] if len(sys.argv) > 5 else ""
for ROOT, (TABLE, KEY) in STORES.items():
    chosen = [c for c in CASES if only in f"{c['method']} {c['path']}" and c.get("only", ROOT) == ROOT]
    bad = 0
    for c in chosen:
        (a, _), (b, reasons) = run(c, java), run(c, gateway)
        ok = a == b and bool(reasons) == (answered_by(c) == "java")
        bad += not ok
        print("PASS" if ok else "FAIL", ROOT, c["method"], c["path"][:80], repr((c["body"] or "")[:40]), c.get("user", ""), reasons or "", flush=True)
        if a != b:
            text = [json.dumps(x, indent=1, ensure_ascii=False).splitlines() for x in (a, b)]
            print("\n".join("    " + line for line in list(difflib.unified_diff(*text, "java", "gateway", "", "", 1))[:30]))
    sql(f"delete from {TABLE} where namespace like '{NS}%'")
    print(f"{ROOT}: {len(chosen) - bad} of {len(chosen)} equal")
    failed += bad + compare_queries()
sys.exit(bool(failed))
