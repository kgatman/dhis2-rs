#!/usr/bin/env python3
"""Compares reading /api/systemSettings, /api/userSettings and /api/loginConfig through the gateway with Java, on the
stack of compare-writes.sh.

    compare-settings.py <java url> <gateway url> <db container> <gateway container>

It needs `corpuseditor`, whom compare-writes.py creates, and a database without system settings:
it stores its own, through Java and, for values that Java refuses, in the database, and removes
them. The gateway's log tells whether Rust has answered; a case that has to be Java's says so.
"""
import base64, http.client, json, re, subprocess, sys, time
from urllib.parse import quote, urlsplit

java, gateway = urlsplit(sys.argv[1]), urlsplit(sys.argv[2])
db, gateway_container = sys.argv[3], sys.argv[4]
USERS = {"admin": "district", "corpuseditor": "Corpus123!"}
IGNORED = {"date", "set-cookie", "transfer-encoding", "connection", "keep-alive", "x-request-id", "etag", "content-length"}
S, U = "/api/systemSettings", "/api/userSettings"
EDITOR = "(select userinfoid from userinfo where username='corpuseditor')"


def sql(q):
    return subprocess.run(["docker", "exec", db, "psql", "-U", "dhis", "-d", "dhis", "-qtA", "-v", "ON_ERROR_STOP=1", "-c", q],
                          capture_output=True, text=True, check=True).stdout.strip()


sessions = {}


def request(base, method, path, body=None, user="admin", accept=None, kind="text/plain", more={}):
    """In one session of Java for each user, also through the gateway: a login takes longer than
    everything else."""
    c = http.client.HTTPConnection(base.hostname, base.port, timeout=60)
    if user is None:
        h = {}
    elif user in sessions:
        h = {"Cookie": sessions[user]}
    else:
        h = {"Authorization": "Basic " + base64.b64encode(f"{user}:{USERS[user]}".encode()).decode()}
    if accept:
        h["Accept"] = accept
    if body is not None:
        h["Content-Type"] = kind
    c.request(method, path, body if body is None else body.encode(), h | more)
    r = c.getresponse()
    text = r.read().decode()
    c.close()
    headers = [(k.lower(), v) for k, v in r.getheaders()]
    if user and user not in sessions:
        sessions[user] = next(v.split(";")[0] for k, v in headers if k == "set-cookie" and v.startswith("JSESSIONID"))
    kept = sorted(h for h in headers if h[0] not in IGNORED) + [("etag", any(k == "etag" for k, _ in headers))]
    return r.status, kept, text


def same_text(a, b):
    """Java changes the order of the members when it restarts."""
    if a == b:
        return True
    try:
        # numbers as they are written
        return json.loads(a, parse_int=str, parse_float=str) == json.loads(b, parse_int=str, parse_float=str) and len(a) == len(b)
    except ValueError:
        return False


def through_java(method, path, body=None, user="admin", kind="text/plain"):
    status, _, text = request(java, method, path, body, user, kind=kind)
    assert status in (200, 204), (method, path, status, text[:300])


SYSTEM = {"applicationTitle": 'Né <b> "q" \\ / \t\n\u2028 😀', "keyUiLocale": "fr", "keyDbLocale": "pt_BR", "keyEmailPort": "25",
          "factorDeviation": "3.25", "keyCacheStrategy": "NO_CACHE", "keyEmailPassword": "secret", "keyAccountRecovery": "TRUE",
          "keyLastMonitoringRun": "2026-01-02T03:04:05.006", "recaptchaSite": "site", "keyFlag": "lesotho", "minPasswordLength": "10",
          "keyApplicationFooter": "foot", "keyEmailHostName": "mail.example", "keyEmailUsername": "u", "keyUseCustomLogoFront": "true",
          "loginPageLayout": "CUSTOM", "loginPageTemplate": "<b>\u2028</b>", "keySelfRegistrationNoRecaptcha": "true"}
RAW = {"keyEmailPort": "x", "minPasswordLength": "+9", "maxPasswordLength": " 9", "factorDeviation": "-4", "keyAccountRecovery": "yes",
       "keyUiLocale": "nolocale", "keyCacheStrategy": "no_cache", "keyLastMonitoringRun": "never", "keyFlag": "", "crpLong": "-012",
       "crpBool": "true", "crpDot": ".50", "crpTwo": "12.5", "crpText": "a b", "keyCrpPrefixed": "7"}
UNREADABLE = {"factorDeviation": "1d", "crpBig": "99999999999999999999"}
ACCEPT = [None, "*/*", "application/json", "text/plain", "application/json, text/plain, */*", "text/plain, application/json", "application/xml",
          "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8", "text/*", "application/*"]


def cases(state):
    """(path, options); `java`: has to be Java's, `any`: may be."""
    L = "/api/loginConfig"
    if state.startswith("login"):
        out = [(L + q, dict(user=user)) for user in (None, "admin", "corpuseditor")
               for q in ("", "?locale=fr", "?locale=", "?locale=pt_BR", "?locale=xx", "?locale=en")]
        out += [(L + "?locale=" + l, dict(user=None, any=True)) for l in ("a.b", "fr&locale=en")]
        out += [(L, dict(user=None, accept=a, java=a in ACCEPT[3:4] + ACCEPT[6:9], any=a in (ACCEPT[5], ACCEPT[9]))) for a in ACCEPT]
        out += [(L, dict(user=None, more={"Authorization": "Basic " + base64.b64encode(b"admin:wrong").decode()})),
                (L, dict(user=None, more={"Authorization": "ApiToken d2pat_x"})),
                (L, dict(user=None, more={"Cookie": "JSESSIONID=0123456789ABCDEF"})),
                (L, dict(user=None, more={"Origin": "http://evil.example"}, java=True)),
                (L, dict(user=None, more={"If-None-Match": "*"})), (L, dict(user=None, method="HEAD")),
                (L, dict(user=None, method="POST", any=True)), ("/api/42/loginConfig", dict(user=None, any=True))]
        # with these, and for everything else, nobody gets in without a login
        return out + [(p, dict(user=None, any=True)) for p in (L + ".json", L + "/", S, U, "/api/me", "/api/dataStore")]
    if state == "unreadable":
        paths = [S, S + "?key=factorDeviation", S + "?key=crpBig", S + "/factorDeviation"]
        return [(p, dict(java=True)) for p in paths] + [(S + "/keyEmailPort", {}), (S + "?key=keyFlag", {})]
    out = []
    keys = ["applicationTitle", "keyApplicationFooter", "loginPopup", "keyUiLocale", "keyDbLocale", "keyEmailPort", "factorDeviation",
            "keyCacheStrategy", "keyAccountRecovery", "keyLastMonitoringRun", "keyFlag", "minPasswordLength", "maxPasswordLength", "nope", "emailPort"]
    for key in keys:
        for user in USERS:
            for accept in ACCEPT:
                odd = accept in ACCEPT[6:] or ((key in ("nope", "emailPort")) and accept in ("text/plain", "text/plain, application/json"))
                out.append((f"{S}/{key}", dict(user=user, accept=accept, java=odd)))
        out.append((f"{S}/{key}.json", {}))
        for locale in ("fr", "", "pt_BR", "xx", "a.b"):
            for accept in (None, "text/plain", "application/json"):
                out.append((f"{S}/{key}?locale={locale}", dict(accept=accept, any=True)))
    for key in ("keyEmailPassword", "recaptchaSite", "recaptchaSecret"):
        for accept in (None, "text/plain"):
            for query in ("", "?locale=fr"):
                out.append((f"{S}/{key}{query}", dict(accept=accept, java=state != "default" and key != "recaptchaSecret")))
                out.append((f"{S}/{key}{query}", dict(accept=accept, user="corpuseditor", java=True)))
    out.append((L, dict(user=None, java=state != "default")))
    out.append((S, {}))
    out.append((S, dict(user="corpuseditor")))
    out.append((S, dict(accept="text/plain", java=True)))
    out.append((S + "?key=", {}))
    for ks in (["applicationTitle"], ["applicationTitle,keyEmailPort, keyUiLocale"], ["keyEmailPort", "a,b", "nope"], ["emailPort", "uiLocale", "flag"],
               ["keyEmailPort", "keyEmailPort"], ["crpLong", "crpBool", "crpDot", "crpTwo", "crpText", "crpPrefixed", "keyCrpPrefixed"]):
        out.append((S + "?" + "&".join("key=" + quote(k) for k in ks), {}))
    for k in ("crpBig", "factorDeviation", "é", 'a"b', "a\\b", ","):
        out.append((S + "?key=" + quote(k), dict(any=True)))
    for k in ("keyEmailPassword", "emailPassword", "recaptchaSite"):
        out.append((S + "?key=" + k, dict(java=state != "default")))

    for user in USERS:
        out.append((U, dict(user=user)))
        out.append((U + "?useFallback=true", dict(user=user)))
        for q in ("?useFallback=false", "?user=corpuseditor&useFallback=false", "?user=admin&useFallback=false", "?user=crpnobody&useFallback=false",
                  "?user=&useFallback=false", "?useFallback=false&key=keyUiLocale", "?useFallback=false&key=keyStyle,x&key=uiLocale",
                  "?key=keyUiLocale,keyStyle", "?key=x", "?key="):
            out.append((U + q, dict(user=user, any=state == "raw" and "admin" not in q)))
        for q in ("?userId=M5zQapPyTZI", "?userId=aaaaaaaaaaa", "?userId=bad"):
            out.append((U + q, dict(user=user, java=True)))
            out.append((U + q + "&useFallback=false", dict(user=user, java=user != "admin")))
        for q in ("?user=admin", "?user=corpuseditor", "?useFallback=x", "?useFallback=FALSE", "?locale=fr", "?useFallback=false&useFallback=true"):
            out.append((U + q, dict(user=user, java=True)))
        for key in ("keyUiLocale", "keyDbLocale", "keyStyle", "keyMessageEmailNotification", "keyAnalysisDisplayProperty", "keyTrackerDashboardLayout", "nope", "uiLocale"):
            for accept in ACCEPT:
                odd = accept in ACCEPT[6:] or key in ("nope", "uiLocale") and accept in ("text/plain", "text/plain, application/json")
                out.append((f"{U}/{key}", dict(user=user, accept=accept, java=odd)))
            out.append((f"{U}/{key}?useFallback=false", dict(user=user, any=state == "raw")))
            out.append((f"{U}/{key}?useFallback=false&user=corpuseditor", dict(user=user, any=state == "raw")))
            out.append((f"{U}/{key}?user=corpuseditor", dict(user=user, java=key not in ("nope", "uiLocale"))))
    return out


def fallbacks(since):
    r = subprocess.run(["docker", "logs", "--since", f"{since:.6f}", gateway_container], capture_output=True, text=True)
    return re.findall(r'fallback to Java.*?reason="?([^"\n]*)', re.sub(r"\x1b\[[0-9;]*m", "", r.stdout + r.stderr))


def compare(state):
    done = cases(state)
    sessions.clear()
    for user in USERS:
        # only through the gateway: it knows the user of a session from the login it has seen
        request(gateway, "GET", "/api/me?fields=id", user=user)
    # without a session, and with the login as the first request
    for base in (java, gateway):
        del sessions["corpuseditor"]
        status, _, text = request(base, "GET", U, user="corpuseditor")
        assert status == 200 and text == request(java, "GET", U, user="corpuseditor")[2], (state, base.port, text)
    bad = by_java = 0
    for path, o in done:
        args = dict(user=o.get("user", "admin"), accept=o.get("accept"), more=o.get("more", {}))
        method = o.get("method", "GET")
        a = request(java, method, path, **args)
        since = time.time()
        b = request(gateway, method, path, **args)
        reasons = fallbacks(since)
        by_java += bool(reasons)
        # Tomcat's pages have the time or an address in them only with a stack trace: compared as they are
        equal = a[:2] == b[:2] and same_text(a[2], b[2])
        right = o.get("any") or bool(reasons) == bool(o.get("java"))
        if not (equal and right):
            bad += 1
            print("FAIL", state, method, path, args, reasons or "by Rust")
            if not equal:
                print("    java   ", a[0], a[1], repr(a[2][:400]), "\n    gateway", b[0], b[1], repr(b[2][:400]))
    print(f"{state}: {len(done) - bad} of {len(done)} equal, {len(done) - by_java} answered by Rust", flush=True)
    return bad


REGISTRATION = "/api/configuration/selfRegistration"


def clean():
    sql(f"delete from usersetting where userinfoid={EDITOR}; delete from keyjsonvalue where namespace='settings-translations'; delete from systemsetting")
    # a write through Java, so that it reads all of them again
    through_java("POST", S + "/keyFlag", "x")
    through_java("DELETE", S + "/keyFlag")
    for what in ("Role", "OrgUnit"):
        through_java("DELETE", f"{REGISTRATION}{what}")


assert sql("select count(*) from systemsetting") == "0", "there are system settings"
assert sql("select count(*) from keyjsonvalue where namespace='settings-translations'") == "0", "there are translations"
assert sql(f"select count(*) from usersetting where userinfoid={EDITOR}") == "0", "corpuseditor has settings"
failed = 0
try:
    clean()
    failed += compare("default") + compare("login, default")
    for k, v in SYSTEM.items():
        through_java("POST", f"{S}/{k}", v)
    for k, l, v in (("applicationTitle", "fr", "Titre é"), ("applicationTitle", "pt_BR", "Título"), ("applicationTitle", "en", "English"), ("loginPopup", "fr", "<p>\"x\"</p>")):
        through_java("POST", f"{S}/{k}?locale={l}", v)
    for k, v in (("keyUiLocale", "pt"), ("keyDbLocale", "es_419"), ("keyStyle", "é/\"q\""), ("keyMessageEmailNotification", "true"), ("keyAnalysisDisplayProperty", "shortName")):
        through_java("POST", f"{U}/{k}", v, "corpuseditor")
    for what, table in (("Role", "userrole"), ("OrgUnit", "organisationunit")):
        through_java("POST", f"{REGISTRATION}{what}", sql(f"select uid from {table} order by uid limit 1"))
    failed += compare("set")
    through_java("DELETE", S + "/recaptchaSite")
    failed += compare("login, set")
    through_java("DELETE", f"{REGISTRATION}OrgUnit")
    failed += compare("login, half a registration")
    sql("delete from systemsetting; " + "; ".join(
        f"insert into systemsetting (systemsettingid, name, value) values (nextval('hibernate_sequence'), '{k}', '{v}')" for k, v in RAW.items()))
    sql(f"update usersetting set value='\\xaced0005740001' where name='keyStyle' and userinfoid={EDITOR}")
    sql(f"update usersetting set value=null where name='keyDbLocale' and userinfoid={EDITOR}")
    sql(f"insert into usersetting values ({EDITOR}, 'crpOld', '\\xaced00057400023037')")
    through_java("POST", S + "/keyEmailPassword", "secret")
    through_java("POST", S + "/recaptchaSite", "site")
    failed += compare("raw")
    through_java("DELETE", S + "/recaptchaSite")
    failed += compare("login, raw")
    for k, v in UNREADABLE.items():
        sql(f"delete from systemsetting where name='{k}'; insert into systemsetting (systemsettingid, name, value) values (nextval('hibernate_sequence'), '{k}', '{v}')")
    through_java("POST", S + "/recaptchaSite", "site2")
    failed += compare("unreadable")
finally:
    clean()
sys.exit(bool(failed))
