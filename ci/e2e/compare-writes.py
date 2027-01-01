#!/usr/bin/env python3
"""Compares creating, replacing and deleting metadata through the gateway with Java.

    compare-writes.py <java url> <gateway url> <db container> <gateway container>

Each scenario of corpus/writes/*.json runs twice on the same database: once with its request sent
to Java, once to the gateway, everything else (preparing, cleaning up) with Java. Compared are the
answer, the database row, and what Java itself says about the object afterwards, as an object and
in a list: Java must notice what Rust has written (ADR 0010).

A scenario says who has to answer (`"by"`: `rust`, the default, or `java`), checked in the
gateway's log: an equal answer that Java gave proves nothing about Rust.

    {"name": "...", "type": "constants", "table": "constant", "uid": "...",
     "given": {payload created first} | null, "warm": true,
     "method": "PUT", "path": "/api/constants/...", "user": "admin", "headers": {}, "body": {...}}

Scenarios run side by side, so each needs a uid and names of its own.

`warm` lets Java read (and cache) the object and the list before the write.
"""
import base64, datetime, difflib, glob, http.client, json, os, re, subprocess, sys, threading, time
from concurrent.futures import ThreadPoolExecutor
from urllib.parse import urlsplit

java, gateway = urlsplit(sys.argv[1]), urlsplit(sys.argv[2])
db, gateway_container = sys.argv[3], sys.argv[4]
PASSWORDS = {"admin": "district"}
# objects of corpus/phase2/setup.sh to sort the written one among
NEIGHBOURS = "Crp0Cnst001,Crp0Cnst002"
IGNORED_HEADERS = {"date", "set-cookie", "transfer-encoding", "connection", "keep-alive"}


def request(base, method, path, body=None, user="admin", headers=None):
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


def fallbacks(since):
    log = subprocess.run(["docker", "logs", "--since", f"{since:.3f}", gateway_container],
                         capture_output=True, text=True)
    lines = re.sub(r"\x1b\[[0-9;]*m", "", log.stdout + log.stderr).splitlines()
    return [m[1] for l in lines if (m := re.search(r'fallback to Java.*reason="?([^"]*)', l))]


def fresh(text, started):
    """Database ids and times of this run, replaced by what has to hold for them."""
    def when(m):
        t = datetime.datetime.fromisoformat(m[0]).replace(tzinfo=datetime.timezone.utc).timestamp()
        return "<now>" if started - 2 <= t <= time.time() + 2 else m[0]
    text = re.sub(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?", when, text)
    return text


def row(s, uid):
    text = sql(f"select to_jsonb(t) from {s['table']} t where uid = '{uid}'")
    if not text:
        return None
    r = json.loads(text)
    r["created = lastupdated"] = r["created"] == r["lastupdated"]
    r.pop(s["table"] + "id")
    if isinstance(r.get("translations"), list):  # a set
        r["translations"].sort(key=json.dumps)
    return r


def seen_by_java(s, uid):
    out = []
    for path in (f"/api/{s['type']}/{uid}?fields=:owner,access", f"/api/{s['type']}/{uid}",
                 f"/api/{s['type']}?filter=id:eq:{uid}&fields=:owner",
                 f"/api/{s['type']}?filter=id:in:[{uid},{NEIGHBOURS}]&fields=id,name&order=name:asc"):
        status, _, text = request(java, "GET", path)
        body = json.loads(text)
        if isinstance(body.get("translations"), list):
            body["translations"].sort(key=json.dumps)
        out.append((path.replace(uid, "<uid>"), status, body))
    return out


def run(s, send):
    uid = s["uid"]
    request(java, "DELETE", f"/api/{s['type']}/{uid}")
    if s.get("given") is not None:
        status, _, text = request(java, "POST", f"/api/{s['type']}", {"id": uid} | s["given"],
                                  s.get("given by", "admin"))
        assert status == 201, (s["name"], status, text)
        for statement in s.get("sql", []):
            sql(statement)
    if s.get("warm"):
        seen_by_java(s, uid)
    started = time.time()
    status, headers, text = send(s["method"], s["path"], s.get("body"),
                                 s.get("user", "admin"), s.get("headers"))
    generated = None
    if s.get("generated id"):
        generated = json.loads(text)["response"]["uid"]
        assert re.fullmatch("[a-zA-Z][a-zA-Z0-9]{10}", generated), generated
    try:
        # Java orders the members of its reports differently after a restart (by reflection)
        text = json.loads(text)
    except ValueError:
        pass
    target = generated or uid
    out = {"status": status, "headers": headers, "body": text, "row": row(s, target),
           "java": seen_by_java(s, target)}
    request(java, "DELETE", f"/api/{s['type']}/{target}")
    out = fresh(json.dumps(out, sort_keys=True, indent=1), started)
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
    return run(s, send), reasons


def compare(s):
    expected = run(s, lambda *args: request(java, *args))
    actual, reasons = through_gateway(s)
    problems = []
    if expected != actual:
        problems += difflib.unified_diff(expected.splitlines(), actual.splitlines(), "java", "gateway",
                                         n=1, lineterm="")
    if bool(reasons) != (s.get("by", "rust") == "java"):
        problems.append(f"answered by {'Java: ' + str(reasons) if reasons else 'Rust'}")
    return problems, reasons


root = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../corpus/writes")
scenarios = [s for f in sorted(glob.glob(root + "/*.json")) for s in json.load(open(f))]
assert len({s["uid"] for s in scenarios}) == len(scenarios), "a uid is used twice"
failed = 0
with ThreadPoolExecutor(8) as pool:
    for s, (problems, reasons) in zip(scenarios, pool.map(compare, scenarios)):
        failed += bool(problems)
        print("FAIL" if problems else "PASS", s["name"], f"({reasons[0]})" if reasons else "")
        for p in problems[:40]:
            print("    " + p[:600])
print(f"writes: {len(scenarios) - failed} of {len(scenarios)} equal")
sys.exit(failed > 0)
