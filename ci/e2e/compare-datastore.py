#!/usr/bin/env python3
"""Compares /api/userDataStore through the gateway with Java, on the stack of compare-writes.sh.

    compare-datastore.py <java url> <gateway url> <db container> <gateway container> [<text>]

It needs `corpuseditor`, whom compare-writes.py creates. With a text, only the cases with it in
their method and path.

Each case starts with the same entries, sends one request to Java or to the gateway, and compares
the answer with its headers, the rows, and what Java says about the entries afterwards: it has read
them all before, so it must notice what Rust has written (ADR 0010). The gateway's log tells
whether Rust has answered; a case that has to be Java's says so.
"""
import base64, difflib, http.client, json, re, subprocess, sys, time
from urllib.parse import urlsplit

java, gateway = urlsplit(sys.argv[1]), urlsplit(sys.argv[2])
db, gateway_container = sys.argv[3], sys.argv[4]
NS, ROOT = "crpuds", "/api/userDataStore"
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
        sessions[user] = c, "; ".join(v.split(";")[0] for k, v in r.getheaders() if k.lower() == "set-cookie")
    c, cookie = sessions[user]
    c.request(method, ROOT + path, body if body is None else body.encode(), {"Cookie": cookie, "Content-Type": "application/json"})
    r = c.getresponse()
    return r.status, r.read().decode()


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
case("GET", N + "?username=admin", by="java", user="corpuseditor")
case("GET", N + "/obj?username=crpnobody", by="java")
case("GET", N + "?fields=a", by="java")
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


def views():
    """What Java says about everything there, which also makes it remember it."""
    keys = sql(f"select distinct namespace || '/' || userkey from userkeyjsonvalue where namespace like '{NS}%' order by 1").splitlines()
    paths = ["", N, *(f"{N}/{k}" for k in [*START, "new", "none"])]
    answers = [(u, p, *prepare("GET", p, user=u)) for u in USERS for p in paths]
    return [(u, p, status, unordered(text)) for u, p, status, text in answers] + keys


def run(c, base):
    sql(f"delete from userkeyjsonvalue where namespace like '{NS}%'")
    for key, value in START.items():
        assert prepare("POST", f"{N}/{key}", value)[0] == 201, key
    assert prepare("POST", f"{N}/obj", '"of the editor"', "corpuseditor")[0] == 201
    # With old statistics PostgreSQL reads the table or its index, which differs from connection to
    # connection: Java alone then lists the same keys in two orders.
    sql("analyze userkeyjsonvalue")
    views()
    started = time.time()
    ask = lambda to: request(to, c["method"], c["path"], c["body"], c.get("user", "admin"), c.get("headers", {}))
    status, headers, text = answer = ask(base)
    at_once = c["method"] != "GET" or base is java or answer == ask(java)  # the same rows: the same order
    if text.startswith('["'):  # its tag depends on the order
        headers = [h for h in headers if h[0] != "etag"]
    answer = status, headers, unordered(text), at_once
    reasons = fallbacks(started) if base is gateway else []
    rows = sql("select jsonb_pretty(jsonb_agg(to_jsonb(t) - 'userkeyjsonvalueid' - 'uid' - 'created' - 'lastupdated' - 'encrypted_value' || jsonb_build_object("
               "'text', jbvalue::text, 'has encrypted value', encrypted_value is not null, 'same time', created = lastupdated, 'uid', length(uid), 'recent', now() at time zone 'utc' - created < '1 minute') "
               f"order by userid, userkey)) from userkeyjsonvalue t where namespace like '{NS}%'")
    return {"answer": answer, "rows": json.loads(rows) if rows else None, "java": views()}, reasons


failed = 0
only = sys.argv[5] if len(sys.argv) > 5 else ""
chosen = [c for c in CASES if only in f"{c['method']} {c['path']}"]
for c in chosen:
    (a, _), (b, reasons) = run(c, java), run(c, gateway)
    title = f"{c['method']} {c['path'][:80]} {(c['body'] or '')[:40]!r} {c.get('user', '')}"
    wrong_server = bool(reasons) != (c["by"] == "java")
    ok = a == b and not wrong_server
    failed += not ok
    print("PASS" if ok else "FAIL", title, reasons or "", flush=True)
    if a != b:
        text = [json.dumps(x, indent=1, ensure_ascii=False).splitlines() for x in (a, b)]
        print("\n".join("    " + line for line in list(difflib.unified_diff(*text, "java", "gateway", "", "", 1))[:30]))
sql(f"delete from userkeyjsonvalue where namespace like '{NS}%'")
print(f"data store: {len(chosen) - failed} of {len(chosen)} equal")
sys.exit(bool(failed))
