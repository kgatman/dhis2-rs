#!/usr/bin/env python3
"""Compares what all endpoints share, through the gateway and with Java, on the stack of
compare-writes.sh: characters outside the BMP, `If-None-Match` and `Accept`.

    compare-http.py <java url> <gateway url>

Only answers are compared: what Rust leaves to Java is equal anyway.
"""
import base64, http.client, json, sys
from urllib.parse import quote, urlsplit

java, gateway = urlsplit(sys.argv[1]), urlsplit(sys.argv[2])
UID, TEXT = "crpEmoji001", "x😀é\u2028𝄞"
KEY, OTHER = quote("k😀"), quote("no😀")
session = {}


def request(base, method, path, body=None, headers={}):
    c = http.client.HTTPConnection(base.hostname, base.port, timeout=30)
    h = dict(session) or {"Authorization": "Basic " + base64.b64encode(b"admin:district").decode()}
    if body is not None:
        h["Content-Type"] = "text/plain;charset=UTF-8" if isinstance(body, str) else "application/json"
        body = (body if isinstance(body, str) else json.dumps(body, ensure_ascii=False)).encode()
    c.request(method, path, body, h | headers)
    r = c.getresponse()
    text = r.read().decode().replace(f"{base.hostname}:{base.port}", "<host>")
    for k, v in r.getheaders():
        if k.lower() == "set-cookie" and v.startswith("JSESSIONID"):
            session["Cookie"] = v.split(";")[0]
    c.close()
    # an ETag of an answer with links in it has the port in it
    return r.status, r.getheader("content-type"), "<host>" in text or r.getheader("etag"), text


PATHS = [f"/api/constants/{UID}", f"/api/constants/{UID}?fields=name,displayName", f"/api/constants/{UID}/name",
         f"/api/constants?filter=id:eq:{UID}&fields=:all", f"/api/constants/gist?filter=id:eq:{UID}&fields=*", f"/api/constants/{UID}/gist",
         f"/api/constants/gist?headless=true&filter=id:eq:{UID}", f"/api/constants?filter=name:eq:{OTHER}", "/api/dataStore/crpemoji",
         "/api/dataStore/crpemoji?fields=a", f"/api/dataStore/crpemoji/{KEY}", f"/api/dataStore/crpemoji/{OTHER}", "/api/userDataStore/crpemoji",
         f"/api/userDataStore/crpemoji/{KEY}", f"/api/sharing?type=constant&id={UID}", "/api/sharing/search?key=" + OTHER,
         "/api/me?fields=settings", "/api/me?fields=settings[keyStyle]", "/api/me?fields=id,settings~size", "/api/me?fields=settings~rename(s),name",
         "/api/me?fields=settings~isNotEmpty", "/api/me?fields=settings~keyBy(a)", "/api/me?fields=*", "/api/me", "/api/me/settings", "/api/me/settings/keyStyle", "/api/me/settings?key=" + KEY,
         "/api/userSettings", "/api/userSettings?useFallback=false", "/api/userSettings/keyStyle", "/api/systemSettings?key=" + KEY,
         "/api/systemSettings/" + KEY, "/api/systemSettings/keyFlag", "/api/systemSettings", "/api/loginConfig", "/api/loginConfig?locale=xx"]
HEADERS = [{"If-None-Match": "*"}, {"If-None-Match": '"zz", *'}] + [
    {"Accept": a} for a in ("text/*", "image/*", "application/*", "text/*, */*", "application/json, text/*", "application/xml", "text/csv")]
WITH_HEADERS = ["/api/userSettings", "/api/userSettings/keyStyle", f"/api/constants/{UID}", "/api/constants?fields=id", "/api/constants/gist", "/api/schemas/constant",
                "/api/system/uid", "/api/dataStore", "/api/me?fields=id", "/api/me/authorities", "/api/loginConfig", "/api/systemSettings/keyFlag"]
WRITES = [("PUT", f"/api/constants/{UID}", {"name": TEXT + "2", "shortName": TEXT, "value": 1}),
          ("POST", "/api/constants", {"id": UID, "name": TEXT, "shortName": TEXT, "value": 1}),
          ("PUT", f"/api/dataStore/crpemoji/{KEY}", {"a": TEXT}), ("POST", f"/api/dataStore/crpemoji/{KEY}", {"a": TEXT}),
          ("PUT", f"/api/userDataStore/crpemoji/{KEY}", {"a": TEXT})]
MADE = [f"/api/constants/{UID}", "/api/dataStore/crpemoji", "/api/userDataStore/crpemoji", "/api/userSettings/keyStyle", "/api/systemSettings/keyFlag"]


def same(case, a, b):
    """The random uid aside, and the order of what Java has in sets: settings, authorities, the
    members of a write report and the lists of a schema. The characters are always compared."""
    if a == b:
        return True
    method, path = case[0], case[1]
    if path == "/api/system/uid":
        return a[:2] == b[:2] and len(a[3]) == len(b[3])
    unordered = method != "GET" or any(path.startswith(p) for p in ("/api/schemas", "/api/me", "/api/systemSettings", "/api/userSettings"))
    return unordered and a[:2] == b[:2] and bool(a[2]) == bool(b[2]) and sorted(a[3]) == sorted(b[3])


bad = count = 0
request(gateway, "GET", "/api/me?fields=id")
try:
    for method, path, body in [("POST", "/api/constants", {"id": UID, "name": TEXT, "shortName": TEXT, "description": TEXT, "code": TEXT, "value": 1}),
                               ("POST", f"/api/dataStore/crpemoji/{KEY}", {"a": TEXT}), ("POST", f"/api/userDataStore/crpemoji/{KEY}", {"a": TEXT}),
                               ("POST", "/api/userSettings/keyStyle", TEXT), ("POST", "/api/systemSettings/keyFlag", TEXT)]:
        answer = request(java, method, path, body)
        assert answer[0] in (200, 201), (path, answer)
    cases = [("GET", p, None, {}) for p in PATHS] + [("GET", p, None, h) for h in HEADERS for p in WITH_HEADERS] + [(*w, {}) for w in WRITES]
    for case in cases:
        a, b = request(java, *case), request(gateway, *case)
        count += 1
        if not same(case, a, b):
            bad += 1
            print("FAIL", *case, "\n    java   ", ascii(a)[:700], "\n    gateway", ascii(b)[:700])
finally:
    for path in MADE:
        request(java, "DELETE", path)
print(f"http: {count - bad} of {count} equal")
sys.exit(bool(bad))
