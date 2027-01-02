#!/usr/bin/env python3
"""Compares lists, objects and single properties as CSV and single properties as JSON, through the
gateway and with Java, for every metadata type whose lists are in Rust; and subscribing to objects
of the types where that is refused. Nothing is changed.

    compare-csv.py <java url> <gateway url> <gateway container>

Requests that Rust leaves to Java are counted by their reason.
"""
import base64, collections, csv, http.client, io, json, pathlib, re, subprocess, sys, threading, time
from concurrent.futures import ThreadPoolExecutor
from urllib.parse import quote, urlsplit

java, gateway, container = urlsplit(sys.argv[1]), urlsplit(sys.argv[2]), sys.argv[3]
IGNORED = {"date", "set-cookie", "x-request-id", "connection", "keep-alive", "transfer-encoding", "content-length"}
USERS = {"admin": "district", "corpuseditor": "Corpus123!"}
sessions, local = {}, threading.local()


def request(base, path, user="admin", accept=None, method="GET"):
    c = getattr(local, base.netloc, None)
    if c is None:
        c = http.client.HTTPConnection(base.hostname, base.port, timeout=60)
        setattr(local, base.netloc, c)
    h = {"Cookie": sessions[user]} if user in sessions else {"Authorization": "Basic " + base64.b64encode(f"{user}:{USERS[user]}".encode()).decode()}
    if accept:
        h["Accept"] = accept
    c.request(method, quote(path, safe="/?&=*:,[]()!~;%"), None, h)
    r = c.getresponse()
    text = r.read().decode().replace(base.netloc, "<host>")
    for k, v in r.getheaders():
        if k.lower() == "set-cookie" and v.startswith("JSESSIONID"):
            sessions[user] = v.split(";")[0]
    headers = {k.lower(): v for k, v in r.getheaders() if k.lower() not in IGNORED}
    if "<host>" in text:
        headers.pop("etag", None)
    return r.status, headers, text


def unordered(value):
    """Java has most lists of objects as sets, and orders them in ways of its own."""
    if isinstance(value, dict):
        return {k: unordered(v) for k, v in value.items()}
    if isinstance(value, list):
        return sorted((unordered(v) for v in value), key=lambda v: json.dumps(v, sort_keys=True))
    return value


def table(text, separator, headless):
    """The rows without the order of columns (the properties of a class: Java changes it when it
    starts) and of the ids in a cell."""
    rows = [[sorted(re.split("[;|]", c)) for c in r] for r in csv.reader(io.StringIO(text), delimiter=separator)]
    if headless or not rows:
        return [sorted(r) for r in rows]
    return [sorted(zip(rows[0], r), key=str) if len(r) == len(rows[0]) else r for r in rows]


def same(path, a, b):
    """Apart from orders, the characters have to be the same ones."""
    if a == b:
        return True
    if a[0] != b[0] or {**a[1], "etag": ""} != {**b[1], "etag": ""} or sorted(a[2]) != sorted(b[2]):
        return False
    if "json" in a[1].get("content-type", ""):
        return unordered(json.loads(a[2])) == unordered(json.loads(b[2]))
    separator = ";" if "separator=;" in path else "\t" if "%09" in path else ","
    headless = "headless=true" in path or "skipHeader=true" in path
    return table(a[2], separator, headless) == table(b[2], separator, headless)


routes = (pathlib.Path(__file__).parents[2] / "config/routes.toml").read_text()
TYPES = re.findall(r'path = "/api/(\w+)/\{uid\}/\{property\}"\nbackend = "rust"\nnote = "\w+#getObjectProperty"', routes)
assert len(TYPES) >= 60
for user in USERS:
    request(gateway, "/api/me?fields=id", user)
schemas = {}
for schema in json.loads(request(java, "/api/schemas")[2])["schemas"]:
    for name in (schema.get("plural"), schema.get("collectionName"), (schema.get("relativeApiEndpoint") or "/")[1:]):
        schemas[name] = schema
# other handlers
SKIPPED = {("dataSets", "version")}


def cases_of(kind):
    properties = schemas[kind]["properties"]
    names = [p.get("collectionName") or p["name"] if p["collection"] else p["name"] for p in properties]
    simple = [n for n, p in zip(names, properties) if p["simple"]]
    lists = [n for n, p in zip(names, properties) if p["collection"] and p.get("itemPropertyType") == "REFERENCE"]
    answer = json.loads(request(java, f"/api/{kind}?fields=id&pageSize=3&order=id")[2])
    ids = [o["id"] for o in next((v for v in answer.values() if isinstance(v, list)), [])]
    base = f"/api/{kind}"
    out = [f"{base}/gist.csv", f"{base}/gist.csv?fields=*&pageSize=4&total=true", f"{base}/gist.csv?headless=true&pageSize=2&page=2", f"{base}/gist.csv?fields=id,name&filter=name:like:a&order=name:desc",
           f"{base}/gist.csv?fields=id,access,attributeValues&pageSize=5", f"{base}/gist.csv?fields=name", f"{base}/gist.csv?references=false&absoluteUrls=true&pageSize=3",
           f"{base}.csv", f"{base}.csv?pageSize=3&page=2&skipHeader=true", f"{base}.csv?fields=*", f"{base}.csv?paging=false&fields=name,id,nope,sharing,user[id]&order=name:asc", f"{base}.csv?fields=id,name,lastUpdated&separator=;&arraySeparator=|"]
    out += [f"{base}.csv?fields=id,{n}" for n in simple + lists] + [f"{base}.csv?fields={','.join(simple[i:i + 8])}&separator=%09" for i in range(0, len(simple), 8)]
    out += [f"{base}/gist.csv?fields=id,{n}&pageSize=10" for n in names]
    out += [f"{base}/gist.csv?fields=id,{n}~ids,{n}[id,name]&pageSize=10" for n in lists]
    for o in ids[:1]:
        out += [f"{base}/{o}/gist.csv"] + [f"{base}/{o}/{n}/gist.csv" for n in names]
    for i, o in enumerate(ids[:2]):
        out += [f"{base}/{o}/{n}" for n in names if (kind, n) not in SKIPPED] + ([] if i else [f"{base}/{o}/{n}?fields=id,name" for n in names if n not in simple and (kind, n) not in SKIPPED] + [f"{base}/{o}/nope"])
    return [("admin", p, None) for p in out] + [("corpuseditor", p, None) for p in out[:12]] + [("admin", f"{base}{p}", a) for p in ("", "/gist") for a in ("text/csv", "text/csv, application/json", "application/json, text/csv")]


def compare(case):
    user, path, accept, *method = case
    a = request(java, path, user, accept, *method)
    b = request(gateway, path, user, accept, *method)
    return case, a, b, same(path, a, b)


began = time.time()
with ThreadPoolExecutor(6) as pool:
    cases = [c for cs in pool.map(cases_of, TYPES) for c in cs]
    paths = re.findall(r'path = "(/api/\S+/subscriber)"\nbackend = "rust"', routes)
    assert len(paths) >= 76
    cases += [(user, path.replace("{uid}", uid), None, method) for path in paths for uid in ("abcdefghij1", "nope") for user in USERS for method in ("POST", "DELETE")]
    results = list(pool.map(compare, cases))
# some objects are printed with their identity, which differs each time
failed = [r for r in results if not r[3] and not ("@" in r[1][2] and re.sub(r"@[0-9a-f]+", "@", r[1][2]) == re.sub(r"@[0-9a-f]+", "@", r[2][2]))]
for (user, path, *more), a, b, _ in failed:
    print("FAIL", user, path, *(m for m in more if m))
    print("    java   ", a[0], a[1], ascii(a[2])[:400])
    print("    gateway", b[0], b[1], ascii(b[2])[:400])
time.sleep(1)
log = subprocess.run(["docker", "logs", "--since", f"{began:.6f}", container], capture_output=True, text=True)
reasons = collections.Counter(re.findall(r'fallback to Java.*?reason="?([^"\n]*)', re.sub(r"\x1b\[[0-9;]*m", "", log.stdout + log.stderr)))
left = sum(reasons.values())
print("left to Java:", dict(reasons.most_common()))
print("answers by status:", dict(collections.Counter(r[1][0] for r in results)), "answered by Rust:", len(cases) - left)
print(f"csv: {len(cases) - len(failed)} of {len(cases)} equal")
sys.exit(bool(failed) or left > len(cases) / 2)
