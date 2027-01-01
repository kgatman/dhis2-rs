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

    def __init__(self, name, table, prefix, values, others, invalid=(), zero=(), has=(), members=None, inverse=None, handler=False, boxed=(),
                 free=False, shared_members=True, id_column=None):
        # members: the collection in the API, its table, key, element and index column, the field in
        # Java, three elements: the first readable for all, the second not for corpuseditor
        # handler: a deletion also updates the members
        # inverse: the element's type and its side of the collection
        # free: creating needs no authority. shared_members: they have a sharing of their own
        self.free, self.shared_members, self.id_column = free, shared_members, id_column
        self.boxed = boxed  # of `zero`: those that are not primitives in Java
        self.members, self.inverse, self.handler = members, inverse, handler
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
        if self.members:
            collection, table, field, elements = self.members
            s["members table"] = table
            if self.id_column:
                s["id column"] = self.id_column
            if len(table) == 3:
                s["sets"] = [field]
            if self.inverse:
                kind, other = self.inverse
                s["inverse"] = [f"{kind}/{e}?fields=id,{other}[id]" for e in elements] + [
                    f"{kind}?filter={other}.id:eq:{uid}&fields=id&order=id:asc"]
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
            add(f"create with {p} null", "POST", {p: None}, **({"by": "java"} if p in self.boxed else {}))
            add(f"replace without {p}", "PUT", {p: "-"}, self.others)
            add(f"patch removes {p}", "PATCH", [{"op": "remove", "path": "/" + p}], self.others)
        for p, v in self.invalid:
            add(f"create with {p} {json.dumps(v)}", "POST", {p: v}, by="java")
        add("create as corpussuper", "POST", user="corpussuper")
        add("create as corpusmanager", "POST", user="corpusmanager", by="rust" if self.free else "java")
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
        if self.members:
            self.build_members()
        return self.scenarios

    def build_members(self):
        add, (name, _, _, (a, b, c)) = self.add, self.members
        refs = lambda *uids: [{"id": u} for u in uids]
        few, all_ = {name: refs(a, b)}, {name: refs(a, b, c)}
        add("create with members", "POST", all_)
        add("create with members in another order", "POST", {name: refs(c, a, b)})
        add("create with named members", "POST", {name: [{"id": a, "name": "x", "displayName": None}]})
        add("create with null for members", "POST", {name: None}, by="java")
        add("create with an unknown member", "POST", {name: refs(a, "Crp0Nosuch1")}, by="java")
        add("create with a member twice", "POST", {name: refs(a, a)}, by="java")
        add("create with a member without id", "POST", {name: [{"code": "x"}]}, by="java")
        add("replace: a member more", "PUT", all_, few, warm=True)
        add("replace: a member less", "PUT", few, all_, warm=True)
        add("replace: other members", "PUT", {name: refs(c)}, few, warm=True)
        add("replace: no members", "PUT", None, few, warm=True)
        add("replace: the same members", "PUT", few, few, warm=True)
        add("replace: the same members in another order", "PUT", {name: refs(b, a)}, few, warm=True)
        add("patch something else, with members", "PATCH", [put("name", f"Patched {self.uid()}")], few, warm=True)
        add("patch nothing, with members", "PATCH", [], few)
        add("patch the members", "PATCH", [put(name, refs(c, b))], few, warm=True)
        add("patch: remove the members", "PATCH", [{"op": "remove", "path": "/" + name}], few, warm=True)
        add("patch: append a member", "PATCH", [{"op": "add", "path": f"/{name}/-", "value": {"id": c}}], few, warm=True)
        add("patch: append a member it has", "PATCH", [{"op": "add", "path": f"/{name}/-", "value": {"id": a}}], few, by="java")
        add("patch: take a member out", "PATCH", [{"op": "remove-by-id", "path": "/" + name, "id": a}], few, warm=True)
        add("patch: take out what is not in", "PATCH", [{"op": "remove-by-id", "path": "/" + name, "id": c}], few)
        if "sharing" in self.has:
            add("set the sharing, with members", "PUT", {"public": "r-------"}, few, sub="/sharing", warm=True)
        add("set the translations, with members", "PUT", {"translations": TRANSLATIONS}, few, sub="/translations", warm=True)
        add("delete with members", "DELETE", None, few, warm=True, **({"by": "java"} if self.handler else {}))
        add("delete with members as another user", "DELETE", None, few, user="corpussuper", **({"by": "java"} if self.handler else {}))
        add("create as corpuseditor", "POST", {name: refs(a)}, user="corpuseditor")
        add("create as corpuseditor with an unreadable member", "POST", few, user="corpuseditor",
            by="java" if self.shared_members else "rust")
        add("replace as corpuseditor", "PUT", {name: refs(a)}, {"sharing": {"public": "rw------"}}, user="corpuseditor")
        add("patch as corpuseditor, an unreadable member", "PATCH", [put("name", f"Patched {self.uid()}")],
            few | {"sharing": {"public": "rw------"}}, user="corpuseditor",
            by="java" if self.shared_members else "rust")


TYPES = [
    Type("indicatorTypes", "indicatortype", "CrpWrInt", {"factor": 100, "number": True},
         {"factor": -2147483648, "number": False}, zero=("factor", "number"),
         invalid=(("factor", 2147483648), ("factor", 1.5), ("factor", "7"), ("number", "true"), ("number", 1))),
    Type("indicatorGroups", "indicatorgroup", "CrpWrInG", {"description": "about"}, {"description": "else"},
         handler=True, has=("sharing", "attributes"), inverse=("indicators", "indicatorGroups"),
         members=("indicators", ["indicatorgroupmembers", "indicatorgroupid", "indicatorid"], "members",
                  ("Crp0Ind0000", "Crp0Ind0001", "Crp0Ind0002"))),
    Type("dataElementGroups", "dataelementgroup", "CrpWrDEG", {"description": "about"}, {"description": "else"},
         handler=True, has=("sharing", "attributes", "shortName"), inverse=("dataElements", "dataElementGroups"),
         members=("dataElements", ["dataelementgroupmembers", "dataelementgroupid", "dataelementid"], "members",
                  ("Crp0DEl0000", "Crp0DEl0001", "Crp0DEl0002"))),
    Type("validationRuleGroups", "validationrulegroup", "CrpWrVRG", {"description": "about"}, {"description": "else"},
         handler=True, free=True, id_column="validationrulegroupid", has=("sharing", "attributes"),
         members=("validationRules", ["validationrulegroupmembers", "validationgroupid", "validationruleid"], "members",
                  ("Crp0VRul001", "Crp0VRul004", "Crp0VRul003"))),
    Type("predictorGroups", "predictorgroup", "CrpWrPrG", {"description": "about"}, {"description": "else"},
         handler=True, free=True, shared_members=False, has=("sharing",), members=("predictors", ["predictorgroupmembers", "predictorgroupid", "predictorid"], "members",
                                    ("Crp0Pred001", "Crp0Pred002", "Crp0Pred003"))),
    Type("programIndicatorGroups", "programindicatorgroup", "CrpWrPIG", {"description": "about"}, {"description": "else"},
         free=True, has=("sharing",), members=("programIndicators", ["programindicatorgroupmembers", "programindicatorgroupid",
                                                          "programindicatorid"], "members",
                                    ("Crp0PInd001", "Crp0PInd002", "Crp0PInd003"))),
    Type("indicatorGroupSets", "indicatorgroupset", "CrpWrIGS", {"description": "about"},
         {"description": "else", "compulsory": True}, boxed=("compulsory",), zero=("compulsory",), has=("sharing", "shortName"),
         inverse=("indicatorGroups", "groupSets"),
         members=("indicatorGroups", ["indicatorgroupsetmembers", "indicatorgroupsetid", "indicatorgroupid", "sort_order"],
                  "members", ("Crp0InGr003", "Crp0InGr001", "Crp0InGr002"))),
    Type("dataElementGroupSets", "dataelementgroupset", "CrpWrDGS", {"description": "about", "dataDimension": True},
         {"description": "else", "compulsory": True, "dataDimension": False}, boxed=("compulsory",), zero=("compulsory", "dataDimension"),
         has=("sharing", "attributes", "shortName"), inverse=("dataElementGroups", "groupSets"),
         members=("dataElementGroups", ["dataelementgroupsetmembers", "dataelementgroupsetid", "dataelementgroupid", "sort_order"],
                  "members", ("Crp0DEGr009", "Crp0DEGr001", "Crp0DEGr002"))),
]

for t in TYPES:
    file = os.path.join(os.path.dirname(os.path.abspath(__file__)), t.name + ".json")
    with open(file, "w") as out:
        out.write("[\n" + ",\n".join(json.dumps(s, ensure_ascii=False) for s in t.build()) + "\n]\n")
    print(t.name, len(t.scenarios))
