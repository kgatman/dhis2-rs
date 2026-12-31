#!/usr/bin/env python3
"""Basic auth together with a session cookie: the gateway must answer as Java does (ADR 0009).

Usage: session-switch.py <java base url> <gateway base url>

Needs the fixtures of corpus/phase2/setup.sh. Runs the same steps on a session of its own on each
side and compares status and JSON after every step. Run by ci/e2e/compare-java.sh.
"""
import base64
import http.client
import json
import sys
from urllib.parse import urlsplit

ADMIN = ("admin", "district")
BASIC = ("corpusbasic", "Corpus123!")  # member of "corpus group", shared some constants
OTHER = ("corpusother", "Corpus123!")  # neither: sees public constants only
SUPER = ("corpussuper", "Corpus123!")
MANAGER = ("corpusmanager", "Corpus123!")  # sees users; what `/api/users` compares them with

READS = [
    "/api/constants?fields=id,name&order=id&pageSize=100",  # Gist engine: the session's groups
    "/api/constants?fields=*&order=id&pageSize=100",  # metadata query: the database's groups
    "/api/constants/Crp0Cnst002",  # shared with corpusbasic
    "/api/constants/Crp0Cnst003",  # shared with corpus group
    # the profile: the user, groups and roles as stored now, the settings and user switching of
    # the session
    "/api/me?fields=id,name,access,userGroups,userRoles,programs,dataSets,settings,impersonation,canImpersonate",
]
# Searches relative to the current user: its managed groups, roles and organisation units.
USER_READS = [
    f"/api/users?fields=id&order=id&{q}"
    for q in ("query=corpus", "canManage=true", "authSubset=true", "userOrgUnits=true",
              "orgUnitBoundary=DATA_OUTPUT", "orgUnitBoundary=TEI_SEARCH", "ou=Crp0OrgU001")
]
# Java answers this itself, whatever the gateway serves.
JAVA_ANSWERS = "/api/me/dataApprovalWorkflows"


def call(base, method, path, user=None, cookie=None, body=None):
    u = urlsplit(base)
    c = http.client.HTTPConnection(u.hostname, u.port, timeout=60)
    # the same Host on both sides, as it shows in hrefs
    headers = {"Accept": "application/json", "Host": "localhost"}
    if user:
        headers["Authorization"] = "Basic " + base64.b64encode(":".join(user).encode()).decode()
    if cookie:
        headers["Cookie"] = f"JSESSIONID={cookie}"
    if body is not None:
        headers["Content-Type"] = "application/json"
        body = json.dumps(body)
    c.request(method, path, body=body, headers=headers)
    r = c.getresponse()
    raw = r.read()
    new = None
    for k, v in r.getheaders():
        if k.lower() == "set-cookie" and v.startswith("JSESSIONID="):
            new = v.split(";")[0].split("=", 1)[1]
    c.close()
    try:
        data = json.loads(raw)
    except ValueError:
        data = raw.decode(errors="replace")
    return r.status, data, new


def main():
    java, gateway = sys.argv[1:3]
    failures = []

    def admin(method, path, body=None):
        status, data, _ = call(java, method, path, ADMIN, body=body)
        assert status < 300, (method, path, status, data)

    admin("POST", "/api/metadata", {"users": [{
        "id": "Crp0User009", "username": OTHER[0], "password": OTHER[1],
        "firstName": "Corpus", "surname": "Other", "userRoles": [{"id": "Crp0Role001"}]}]})

    sides = {"java": java, "gateway": gateway}
    cookies = dict.fromkeys(sides)

    def one(step, path, user, with_cookie, method="GET"):
        got, new = {}, {}
        for side, base in sides.items():
            sent = cookies[side] if with_cookie else None
            status, data, cookie = call(base, method, path, user, sent)
            got[side], new[side] = (status, data), cookie is not None
            if cookie:
                cookies[side] = cookie
        ok = got["java"] == got["gateway"] and new["java"] == new["gateway"]
        n = got["java"][1]
        size = len(n["constants"]) if isinstance(n, dict) and "constants" in n else "-"
        if isinstance(n, dict) and "users" in n:
            size = len(n["users"])
        print(f"{'ok  ' if ok else 'FAIL'} {step}: {path[:48]} -> {got['java'][0]} rows={size}")
        if not ok:
            failures.append(step)
            for side in sides:
                print(f"     {side}: new session={new[side]} {str(got[side])[:400]}")
        return got["java"]

    def reads(step, user=None, cookie=True, paths=READS):
        return [one(step, p, user, cookie) for p in paths]

    # A session as the e2e client gets it: from a request Java answers.
    one("log in as basic", JAVA_ANSWERS, BASIC, False)
    basic = reads("basic + own session", BASIC)
    reads("session only")
    other = reads("other user's credentials on the session", OTHER)
    assert basic != other, "the users must see different constants, or this shows nothing"
    after = reads("session only: Java switched its user")
    assert after == other, "Java keeps the new user in the session"
    one("credentials on a path without authentication", "/api/ping", ("admin", "wrong"), True)
    reads("session only, after unchecked credentials")
    one("wrong password", READS[0], (BASIC[0], "wrong"), True)
    reads("session only, after a wrong password")
    one("switch on a path Java answers", JAVA_ANSWERS, BASIC, True)
    back = reads("session only, after that switch")
    assert back == basic, "Java switched back"
    reads("superuser on the session", SUPER)
    reads("session only, superuser")

    # User switching keeps the session and changes its user.
    one("new admin session", "/api/me?fields=id", ADMIN, False)
    before = reads("admin")
    status, _ = one("impersonate", f"/api/auth/impersonate?username={BASIC[0]}", None, True, "POST")
    if status == 200:
        during = reads("impersonating")
        assert during[-1][1].get("impersonation") == ADMIN[0], "the session is switched"
        one("stop impersonating", "/api/auth/impersonateExit", None, True, "POST")
        assert reads("admin again") == before, "the session is switched back"
    else:
        failures.append("impersonation is not enabled on this server")

    # Same user, but the groups changed since the session began: Java keeps the session's.
    one("new session", "/api/me?fields=id", BASIC, False)
    reads("before the group change", BASIC)
    admin("DELETE", "/api/userGroups/Crp0Grp0001/users/Crp0User001")
    try:
        reads("group removed, own credentials + old session", BASIC)
        reads("group removed, old session only")
        one("new session after the change", "/api/me?fields=id", BASIC, False)
        reads("group removed, new session", BASIC)
    finally:
        admin("POST", "/api/userGroups/Crp0Grp0001/users/Crp0User001")

    # The roles, managed groups and organisation units of the current user changed.
    one("new manager session", "/api/me?fields=id", MANAGER, False)
    old = reads("manager", MANAGER, paths=USER_READS)
    path = "/api/users/Crp0User005"
    _, stored, _ = call(java, "GET", path + "?fields=:owner", ADMIN)
    _, group, _ = call(java, "GET", "/api/userGroups/Crp0Grp0004?fields=:owner", ADMIN)
    ids = lambda *v: [{"id": i} for i in v]
    admin("PUT", "/api/userGroups/Crp0Grp0004", group | {"managedGroups": ids("Crp0Grp0002")})
    try:
        reads("manager after a change of managed groups", MANAGER, paths=USER_READS)
        reads("manager after a change of managed groups, session only", paths=USER_READS)
        admin("PUT", path, stored | {"userRoles": ids("Crp0Role005", "Crp0Role001"),
                                     "organisationUnits": ids("Crp0OrgU001"),
                                     "dataViewOrganisationUnits": []})
        reads("manager after a change of roles and units, session only", paths=USER_READS)
        reads("manager after a change of roles and units", MANAGER, paths=USER_READS)
        one("new manager session after the changes", "/api/me?fields=id", MANAGER, False)
        new = reads("manager, new session", paths=USER_READS)
        assert old != new, "the changes must show, or this shows nothing"
    finally:
        admin("PUT", path, stored)
        admin("PUT", "/api/userGroups/Crp0Grp0004", group)

    print(f"{len(failures)} failed" if failures else "all steps equal")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
