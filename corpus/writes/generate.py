#!/usr/bin/env python3
"""Writes the scenarios of ci/e2e/compare-writes.py that are alike for many types: one file per type
in TYPES. (constants.json, the first type, is kept by hand and has the cases of the request itself.)
"""
import json, os

A = "Crp0User001"
GROUP = "Crp0Grp0001"
FRENCH = {"locale": "fr", "property": "NAME", "value": "un"}
TRANSLATIONS = [FRENCH, {"locale": "pt-BR", "property": "NAME", "value": "dois"}]
PATCH = {"Content-Type": "application/json-patch+json"}


def put(path, value):
    return {"op": "replace", "path": "/" + path, "value": value}


class Type:
    """`values` and `others`: two different settings of the type's own properties. `invalid`: values
    Java refuses or reads in a way Rust does not reproduce. `has`: of sharing, attributes, shortName."""

    def __init__(self, name, table, prefix, values, others, invalid, zero=(), has=()):
        self.name, self.table, self.prefix = name, table, prefix
        self.values, self.others, self.invalid, self.zero, self.has = values, others, invalid, zero, has
        self.scenarios = []

    def uid(self):
        return f"{self.prefix}{len(self.scenarios) + 1:03d}"

    def base(self):
        n = self.uid()
        short = {"shortName": f"Short {n}"} if "shortName" in self.has else {}
        return {"name": f"Write {n}"} | short | self.values

    def add(self, name, method, body=None, given=None, sub="", by="rust", **more):
        uid = self.uid()
        s = {"name": f"{self.name}: {name}", "type": self.name, "table": self.table, "uid": uid, "method": method}
        if method != "POST":
            s["given"] = self.base() | (given or {})
        s["path"] = more.pop("path", f"/api/{self.name}" + ("" if method == "POST" else "/" + uid + sub))
        if method == "POST":
            body = {"id": uid} | self.base() | (body or {})
        elif method == "PUT" and not sub:
            body = self.base() | (body or {})
        if isinstance(body, dict):
            body = {k: v for k, v in body.items() if v != "-"}
        if body is not None:
            s["body"] = body
        if method == "PATCH":
            s["headers"] = PATCH
        if by != "rust":
            s["by"] = by
        self.scenarios.append(s | more)

    def build(self):
        add, full = self.add, self.values | {"code": "-"}
        code = lambda: {"code": f"C {self.uid()}"}
        add("create", "POST")
        add("create with a code", "POST", code())
        add("create without an id", "POST", {"id": "-"}, **{"generated id": True})
        add("create, other values", "POST", self.others | {"created": "2020-01-02T03:04:05.678"})
        add("create with everything the API writes", "POST", code() | {
            "created": "2020-01-02T03:04:05.678", "lastUpdated": "2020-01-02T03:04:05.678",
            "createdBy": {"id": A}, "lastUpdatedBy": {"id": A}, "href": "http://x/y", "displayName": "shown",
            "access": {"read": True}, "favorites": [], "attributeValues": [], "translations": TRANSLATIONS,
            "sharing": {"owner": A, "public": "r-------", "external": False, "users": {}, "userGroups": {}}})
        for p in self.zero:
            add(f"create without {p}", "POST", {p: "-"})
            add(f"create with {p} null", "POST", {p: None})
            add(f"replace without {p}", "PUT", {p: "-"}, self.others)
            add(f"patch removes {p}", "PATCH", [{"op": "remove", "path": "/" + p}], self.others)
        for p, v in self.invalid:
            add(f"create with {p} {json.dumps(v)}", "POST", {p: v}, by="java")
        add("create as corpussuper", "POST", user="corpussuper")
        add("create as corpusmanager", "POST", user="corpusmanager", by="java")
        add("create without a name", "POST", {"name": "-"}, by="java")
        add("create with attribute values", "POST",
            {"attributeValues": [{"attribute": {"id": "Crp0Attr001"}, "value": "v"}]}, by="java")
        add("replace", "PUT", self.others | {"name": f"Other {self.uid()}"} | code(), code(), warm=True)
        add("replace with the same", "PUT")
        add("replace with the same and translations", "PUT", {"translations": TRANSLATIONS})
        add("replace as another user", "PUT", self.others, user="corpussuper")
        add("replace with an owner", "PUT", self.others | {"sharing": {"public": "r-------", "owner": A}})
        add("replace with a given creation", "PUT", self.others | {"created": "2020-01-02T03:04:05.678"})
        add("replace, only spaces added", "PUT", {"name": f"  Write {self.uid()} "})
        add("patch", "PATCH", [put(p, v) for p, v in self.others.items()], code(), warm=True)
        add("patch nothing", "PATCH", [])
        add("patch the name and the code", "PATCH", [put("name", f"Patched {self.uid()}"), put("code", f"P {self.uid()}")])
        add("patch the translations", "PATCH", [put("translations", [FRENCH])])
        add("patch the sharing", "PATCH", [put("sharing", {"public": "r-------", "users": {}, "userGroups": {}})])
        sharing = "sharing" in self.has
        add("set the sharing", "PUT", {"public": "r-------", "owner": A, "users": {A: {"id": A, "access": "rw------"}},
            "userGroups": {GROUP: {"id": GROUP, "access": "r-------"}}}, sub="/sharing", by="rust" if sharing else "java")
        add("set the translations", "PUT", {"translations": TRANSLATIONS}, sub="/translations")
        add("set the translations again", "PUT", {"translations": []}, sub="/translations")
        add("delete", "DELETE", None, code(), warm=True)
        add("delete as another user", "DELETE", user="corpussuper")
        add("delete as corpusbasic", "DELETE", user="corpusbasic", by="java")
        return self.scenarios


TYPES = [
    Type("indicatorTypes", "indicatortype", "CrpWrInt", {"factor": 100, "number": True},
         {"factor": -2147483648, "number": False}, zero=("factor", "number"),
         invalid=(("factor", 2147483648), ("factor", 1.5), ("factor", "7"), ("number", "true"), ("number", 1))),
]

for t in TYPES:
    file = os.path.join(os.path.dirname(os.path.abspath(__file__)), t.name + ".json")
    with open(file, "w") as out:
        out.write("[\n" + ",\n".join(json.dumps(s, ensure_ascii=False) for s in t.build()) + "\n]\n")
    print(t.name, len(t.scenarios))
