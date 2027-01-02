#!/usr/bin/env python3
"""Writes the scenarios of ci/e2e/compare-writes.py that are alike for many types: one file per type
in TYPES. (constants.json, the first type, is kept by hand and has the cases of the request itself.)
"""
import json, os, re

A = "Crp0User001"
GROUP = "Crp0Grp0001"
FRENCH = {"locale": "fr", "property": "NAME", "value": "un"}
READABLE_DATA_SETS = ["Crp0DSet000", "Crp0DSet001", "Crp0DSet010"]
DATA_SETS = READABLE_DATA_SETS + ["Crp0DSet002", "Crp0DSet003", "Crp0DSet004", "Crp0DSet011"]
TRANSLATIONS = [FRENCH, {"locale": "pt-BR", "property": "NAME", "value": "dois"}]
PATCH = {"Content-Type": "application/json-patch+json"}


def put(path, value):
    return {"op": "replace", "path": "/" + path, "value": value}


def without_repetition(v):
    """Lists of references with each only once."""
    if isinstance(v, dict):
        return {k: without_repetition(x) for k, x in v.items()}
    if isinstance(v, list):
        return [without_repetition(x) for i, x in enumerate(v) if x not in v[:i]]
    return v


class Type:
    """`values` and `others`: two different settings of the type's own properties. `invalid`: values
    Java refuses or reads in a way Rust does not reproduce. `has`: of sharing, attributes, shortName."""

    def __init__(self, name, table, prefix, values, others, invalid=(), zero=(), has=(), members=None, inverse=None, handler=False, boxed=(),
                 free=False, shared_members=True, id_column=None, never_deleted=False,
                 by_turns=False, editor_without=(), random_ids=False, attribute=None):
        # attribute: the uid of a private one for texts of this type
        self.attribute = attribute
        # by_turns: an element can be in one object only; editor_without: properties corpuseditor cannot
        # use; random_ids: Java makes up the uid of an element without one
        self.by_turns, self.editor_without, self.random_ids = by_turns, editor_without, random_ids
        self.never_deleted = never_deleted
        # members: the collection in the API, its table, key, element and index column, the field in
        # Java, three elements: the first readable for all, the second not for corpuseditor
        # handler: a deletion also updates the members, which Rust does for the types it writes; never_deleted: not by Rust
        # inverse: the element's type and its side of the collection
        # free: creating needs no authority. shared_members: they have a sharing of their own
        self.free, self.shared_members, self.id_column = free, shared_members, id_column
        self.boxed = boxed  # of `zero`: those that are not primitives in Java
        self.members, self.inverse, self.handler = members, inverse, handler
        self.name, self.table, self.prefix = name, table, prefix
        self.values, self.others, self.invalid, self.zero, self.has = values, others, invalid, zero, has
        self.scenarios = []
        self.as_someone = self.same_name = False

    def uid(self):
        return f"{self.prefix}{len(self.scenarios) + 1:03d}"

    def base(self):
        n = self.uid()
        # one object for each level
        level = {"level": 100 + len(self.scenarios)} if self.name == "organisationUnitLevels" else {}
        short = level | ({"shortName": f"Short {n}"} if "shortName" in self.has else {})
        if self.name == "documents":  # which have to have one, a unique date
            day = f"{2000 + len(self.scenarios) // 28}-01-{len(self.scenarios) % 28 + 1:02d}"
            short = {"attributeValues": [{"value": day, "attribute": {"id": "Crp0Attr005"}}]}
        if self.name == "programRuleActions":
            return self.values
        if self.name == "sections":
            # Java cannot write two of the same data set at the same time
            return {"name": f"Write {n}"} | self.values | {"dataSet": {"id": self.data_set()}}
        return {"name": f"Write {n}"} | short | self.values

    def data_set(self):
        sets = READABLE_DATA_SETS if self.as_someone else DATA_SETS
        return "Crp0DSet010" if self.same_name else sets[len(self.scenarios) % len(sets)]

    def add(self, name, method, body=None, given=None, sub="", by="rust", **more):
        uid = self.uid()
        if self.name == "programRuleActions":  # which have no names
            if name in ("create without a name", "replace, only spaces added"):
                return
            if isinstance(body, dict) and "translations" not in body:
                body = body | {"name": "-"}
            elif isinstance(body, list):
                body = [o for o in body if o["path"] != "/name"]
                unpatchable = [o for o in body if o["path"].startswith("/programRuleActionEvaluation")]
                if name == "patch":
                    body = [o for o in body if o not in unpatchable]
                elif unpatchable:
                    by = "java"
        s = {"name": f"{self.name}: {name}", "type": self.name, "table": self.table, "uid": uid, "method": method}
        self.as_someone = more.get("user") in ("corpuseditor", "corpusbasic")
        self.same_name = body is not None and "Corpus section 1" in str(body)
        if self.name == "sections":
            s["by turns"] = more.pop("by turns", "sections of " + self.data_set())
            lists = more.pop("data sets", [self.data_set()])
            s["inverse"] = [f"dataSets/{d}?fields=id,sections[id,name]" for d in lists]
        if self.name == "programStages":
            s["inverse"] = [f"programs/Crp0Prog01{n}?fields=id,programStages[id,name]" for n in (1, 2)]
            s["sets"] = ["programStageDataElements", "programStageSections", "notificationTemplates"]
        if self.name == "programStageSections":
            s["inverse"] = ["programStages/Crp0PStg001?fields=id,programStageSections[id,name]"]
        creates = method == "POST" and not sub and "path" not in more
        if not creates:
            s["given"] = {k: v for k, v in (self.base() | (given or {})).items() if v != "-"}
        s["path"] = more.pop("path", f"/api/{self.name}" + ("" if creates else "/" + uid + sub))
        if creates:
            if self.name == "documents" and (body or {}).get("attributeValues") == []:
                del body["attributeValues"]
            body = {"id": uid} | self.base() | (body or {})
        elif method == "PUT" and not sub and not more.get("echo"):
            body = self.base() | (body or {})
        if isinstance(body, dict):
            body = {k: v for k, v in body.items() if v != "-"}
        if body is not None:
            s["body"] = body
        if method == "PATCH":
            s["headers"] = PATCH
        if self.name == "dashboards" and method == "PATCH":
            by = "java"
        if by != "rust":
            s["by"] = by
        if self.members:
            collection, table, field, elements = self.members
            s["members table"] = table
            if self.by_turns:
                s["by turns"] = self.name
            if self.name == "categoryCombos":
                # Java makes one in two steps, and can lose the second to a deletion of another one,
                # which updates their categories: a deadlock, or an object it does not find
                s["by turns"] = "categories"
            if self.id_column:
                s["id column"] = self.id_column
            if len(table) == 3:
                s["sets"] = [field]
            if self.inverse:
                kind, other = self.inverse
                s["inverse"] = [f"{kind}/{e}?fields=id,{other}[id]" for e in elements] + [
                    f"{kind}?filter={other}.id:eq:{uid}&fields=id&order=id:asc"]
        if self.name == "dataApprovalLevels":  # which are numbered
            s["by turns"] = "approval levels"
        if self.name == "userRoles":
            s["sets"] = ["authorities", "restrictions"]
        if self.name == "programs":
            s["sets"] = ["organisationUnits", "programStages", "programSections", "userRoles", "notificationTemplates"]
            if "organisationUnits" in json.dumps([s.get("given"), s.get("body"), s["path"]]):
                # which Java updates when it deletes a program: a deadlock with the next one
                s["by turns"] = "organisation units of programs"
        if self.name == "dataApprovalWorkflows" and "twice" not in name:  # there are two levels only
            if name == "patch: append a member":
                s["by"] = "java"
            for part in ("body", "given"):
                if part in s:
                    s[part] = without_repetition(s[part])
        # which SQL views cannot have
        if self.name == "sqlViews" and ("translations" in name or "create with everything" in name or sub == "/translations"):
            s["by"] = "java"
        if self.name == "programRuleActions":
            s["sets"] = ["programRuleActionEvaluationEnvironments"]
        self.scenarios.append(s | more)

    def build_access_control(self):
        """`/api/sharing`, which names the type."""
        singular = self.name[:-3] + "y" if self.name.endswith("ies") else self.name[:-1]
        default = "java" if self.name == "categoryOptions" else "rust"

        def add(name, object_, given=None, method="POST", by=default, of=singular, body=None, **more):
            self.add("access control: " + name, method, body or {"object": object_}, given, by=by,
                     path=f"/api/sharing?type={of}&id={self.uid()}", **more)

        user = lambda access, uid=A: {"id": uid, "access": access}
        everything = {"publicAccess": "r-------", "userAccesses": [user("rw------")], "userGroupAccesses": [user("r-------", GROUP)]}
        shared = {"sharing": {"public": "r-------", "owner": A, "users": {A: user("rw------")}, "userGroups": {}}}
        add("everything", everything, warm=True)
        add("with other values", everything, self.others, method="PUT")
        add("the same", {"publicAccess": "r-------", "userAccesses": [user("rw------")]}, shared)
        add("data access", {"publicAccess": "rwrw----", "userAccesses": [user("rwr-----")]})
        add("as another user", everything, user="corpussuper")
        closed = self.name in ("userRoles", "dashboards") or self.name in ("expressionDimensionItems", "eventFilters", "trackedEntityInstanceFilters", "programStageWorkingLists")  # private from the start; or with authorities the editor lacks
        add("as the editor", everything, user="corpuseditor", **({"by": "java"} if closed else {}))
        add("as corpusbasic", everything, user="corpusbasic", by="java")
        if self.name != "constants":  # the same for all
            return
        groups = {"publicAccess": "r-------", "userGroupAccesses": [user("r-------", GROUP), user("r-------", "Crp0Grp0003")]}
        add("a private group", groups)
        add("a private group, as the editor", groups, user="corpuseditor")
        add("nothing", None, shared, body={"more": 1})
        add("no public access", {"userAccesses": [user("rw------")]}, shared)
        add("as Java shows it", None, shared, method="PUT", body={
            "meta": {"allowPublicAccess": True, "allowExternalAccess": False},
            "object": everything | {"id": A, "name": "x", "displayName": "x", "user": {"id": A, "name": "x"}, "externalAccess": False}})
        add("an unknown user and group", {"publicAccess": "rw------", "userAccesses": [user("rw------", "Crp0Nosuch1")],
            "userGroupAccesses": [user("rw------", "Crp0Nosuch1")]}, shared)
        add("a user without access", {"publicAccess": "rw------", "userAccesses": [{"id": A}]})
        add("a user without an id", {"publicAccess": "rw------", "userAccesses": [{"access": "rw------"}]}, by="java")
        add("a user twice", {"publicAccess": "rw------", "userAccesses": [user("r-------"), user("rw------")]})
        add("several users", {"publicAccess": "--------", "userAccesses": [
            user("r-------"), user("rw------", "Crp0User002"), user("r-------", "Crp0User001")]})
        add("an invalid access", {"publicAccess": "xx"}, by="java")
        add("null", None, by="java")
        add("an unknown type", {}, of="nosuch", by="java")
        add("the plural", {}, of=self.name, by="java")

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
            {"attributeValues": [{"attribute": {"id": "Crp0Attr001"}, "value": "v"}]},
            by="rust" if self.name == "dataElements" else "java")
        add("replace", "PUT", self.others | {"name": f"Other {self.uid()}"} | code(), code(), warm=True)
        add("replace with the same", "PUT")
        changed = {k: v for k, v in self.others.items() if v is not None}
        for what, body, more in (("everything Java shows", {}, {}), ("everything Java shows, changed", changed, {"warm": True}),
                                 ("everything Java shows, as another user", changed, {"user": "corpussuper"})):
            add("replace with " + what, "PUT", body, code(), echo=True, **more)
        if self.name == "sections":
            turns = {"by turns": "sections that move", "data sets": ["Crp0DSet020", "Crp0DSet021"]}
            for method, body in (("PUT", {"dataSet": {"id": "Crp0DSet021"}}), ("PATCH", [put("dataSet", {"id": "Crp0DSet021"})])):
                add(f"move to another data set, {method}", method, body, {"dataSet": {"id": "Crp0DSet020"}}, warm=True, **turns)
        if self.name == "userGroups":
            one, two = ([{"id": f"Crp0User00{n}"} for n in numbers] for numbers in ((1,), (1, 3)))
            table = {"members table": ["usergroupmembers", "usergroupid", "userid"],
                     "inverse": [f"users/Crp0User00{n}?fields=id,userGroups[id]" for n in (1, 3)]}
            for what, body, by in (("the same users", {"users": one}, "rust"), ("another user", {"users": two}, "java"), ("no users", {}, "java")):
                add("replace with " + what, "PUT", body | {"description": "changed"}, {"users": one}, by=by, warm=True, **table)
            add("patch something else, with users", "PATCH", [put("description", "patched")], {"users": one}, warm=True, **table)
            add("patch the users", "PATCH", [put("users", two)], {"users": one}, by="java", warm=True, **table)
            add("add a user", "POST", None, {"users": one}, sub="/users/Crp0User003", by="java", warm=True, **table)
            add("add a user it has", "POST", None, {"users": one}, sub="/users/Crp0User001", warm=True, **table)
            add("take out a user", "DELETE", None, {"users": one}, sub="/users/Crp0User001", by="java", warm=True, **table)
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
        if sharing:
            self.build_access_control()
        add("set the translations", "PUT", {"translations": TRANSLATIONS}, sub="/translations")
        if "style" in self.zero and self.name != "dataEntryForms":  # theirs is a constant
            add("set the sharing, with other values", "PUT", {"public": "r-------"}, self.others, sub="/sharing",
                by="rust" if sharing else "java")
            add("set the translations, with other values", "PUT", {"translations": TRANSLATIONS}, self.others, sub="/translations")
            add("patch the style", "PATCH", [put("style", {"color": "#123456"})], self.others)
            add("patch a part of the style", "PATCH", [put("style/icon", "x")], self.others, by="java")
            add("patch adds a style", "PATCH", [{"op": "add", "path": "/style", "value": {"icon": "x"}}])
        add("set the translations again", "PUT", {"translations": []}, sub="/translations")
        deletes = "java" if self.never_deleted else "rust"
        add("delete", "DELETE", None, code(), warm=True, by=deletes)
        add("delete as another user", "DELETE", user="corpussuper", by=deletes)
        # a form has neither a sharing nor an authority for its deletion
        add("delete as corpusbasic", "DELETE", user="corpusbasic", by="rust" if self.name == "dataEntryForms" else "java")
        if self.members:
            self.build_members()
        if self.attribute:
            self.build_attributes()
        if self.name == "dataElements":
            self.build_data_elements()
        if self.name == "indicators":
            other, style = {"indicatorType": {"id": "Crp0IndT002"}}, {"style": {"color": "#fff"}}
            add("replace, another type", "PUT", other)
            add("replace, a style and the type", "PUT", other, style, by="java")
            add("patch the type", "PATCH", [put("indicatorType", other["indicatorType"])])
            add("patch the type, with a style", "PATCH", [put("indicatorType", other["indicatorType"])], style, by="java")
        if self.name == "predictors":
            self.build_predictors()
        if self.name == "validationRules":
            self.build_validation_rules()
        if self.name == "programIndicators":
            self.build_program_indicators()
        if self.name == "dataSetNotificationTemplates":
            channels = {"deliveryChannels": ["SMS", "EMAIL"]}
            add("patch nothing, with channels", "PATCH", [], channels, warm=True)
            add("patch something else, with channels", "PATCH", [put("name", f"Patched {self.uid()}")], channels)
            add("patch the channels", "PATCH", [put("deliveryChannels", ["HTTP"])], channels, warm=True)
            add("patch: remove the channels", "PATCH", [{"op": "remove", "path": "/deliveryChannels"}], channels, warm=True)
            add("replace, the same channels", "PUT", channels, channels)
            add("replace, no channels", "PUT", {}, channels)
            add("replace, first channels", "PUT", channels, {})
            add("set the translations, with channels", "PUT", {"translations": TRANSLATIONS}, channels, sub="/translations")
            add("delete with channels", "DELETE", None, channels, warm=True)
            add("delete with channels as another user", "DELETE", None, channels, user="corpussuper")
            add("create with a channel twice", "POST", {"deliveryChannels": ["SMS", "SMS"]})
            add("create with channels null", "POST", {"deliveryChannels": None}, by="java")
        if self.name == "relationshipTypes":
            self.build_relationship_types()
        if self.name == "dataSets":
            self.build_data_sets()
        if self.name == "trackedEntityTypes":
            self.build_tracked_entity_types()
        if self.name == "programStages":
            self.build_program_stages()
        if self.name == "programs":
            self.build_programs()
        if self.name == "expressionDimensionItems":
            self.build_expression_items()
        if self.name in ("eventFilters", "trackedEntityInstanceFilters", "programStageWorkingLists"):
            self.build_filters()
        if self.name == "userRoles":
            self.build_user_roles()
        if self.name == "dataApprovalLevels":
            self.build_approval_levels()
        if self.name == "dashboards":
            self.build_dashboards()
        if self.name == "reports":
            add("create without a design, for Jasper", "POST", {"type": "JASPER_JDBC", "designContent": "-"})
            add("create with the name only", "POST", {p: "-" for p in self.values})
            add("replace by a Jasper design", "PUT", {"type": "JASPER_JDBC"}, by="java")
            add("replace, no periods", "PUT", {"relativePeriods": {}})
            add("replace, no visualization", "PUT", {}, self.others)
            add("patch something else, with periods", "PATCH", [put("name", f"Patched {self.uid()}")])
            add("patch the periods", "PATCH", [put("relativePeriods", {"thisMonth": True})])
            add("set the sharing, with a visualization", "PUT", {"public": "r-------"}, self.others, sub="/sharing")
            add("set the translations, with a visualization", "PUT", {"translations": TRANSLATIONS}, self.others, sub="/translations")
        if self.name == "organisationUnits":
            family = {"warm": True, "sets": ["children"], "by turns": "organisation units",
                      "inverse": [f"organisationUnits/{u}?fields=id,children[id],leaf" for u in ("Crp0OrgU004", "Crp0OrgU003")]}
            under = {"parent": {"id": "Crp0OrgU004"}}
            add("create, the parent's children", "POST", under, **family)
            add("replace, the parent's children", "PUT", {"description": "new"} | under, under, **family)
            add("replace, another parent", "PUT", under, by="java", **family)
            add("patch the parent", "PATCH", [put("parent", under["parent"])], by="java", **family)
            add("create without a parent", "POST", {"parent": None})
            add("replace without the parent", "PUT", {"parent": "-"}, by="java")
            add("create with another path", "POST", {"path": "/x"}, by="java")
            add("create as Java shows it", "POST", {"path": f"/Crp0OrgU001/Crp0OrgU003/{self.uid()}", "level": 7, "leaf": True, "children": [], "ancestors": [], "dataSets": [], "programs": [],
                "users": [], "organisationUnitGroups": [], "dimensionItemType": "ORGANISATION_UNIT"})
        if self.name == "programRuleActions":
            of = lambda kind, **v: {"programRuleActionType": kind} | {k: {"id": u} for k, u in v.items()}
            element, attribute = {"dataElement": "Crp0DEl0001"}, {"trackedEntityAttribute": "Crp0TEA0001"}
            option, group = {"option": "Crp0Opt0000"}, {"optionGroup": "Crp0OpGr001"}
            section, stage = {"programStageSection": "Crp0PSSe001"}, {"programStage": "Crp0PStg001"}
            for kind, v in (("DISPLAYTEXT", {}), ("DISPLAYKEYVALUEPAIR", {}), ("WARNINGONCOMPLETE", {}), ("ERRORONCOMPLETE", element), ("SHOWERROR", attribute),
                            ("ASSIGN", {}), ("ASSIGN", attribute), ("CREATEEVENT", element), ("HIDEFIELD", attribute), ("SETMANDATORYFIELD", element),
                            ("HIDEOPTION", element | option), ("SHOWOPTIONGROUP", element | group), ("HIDEOPTIONGROUP", attribute | group),
                            ("HIDESECTION", section), ("HIDEPROGRAMSTAGE", stage), ("SCHEDULEEVENT", stage)):
                add(f"create {kind} with {', '.join(v) or 'content'}", "POST", of(kind, **v))
            for kind, v in (("HIDEFIELD", {"dataElement": "Crp0DEl0002"}), ("HIDEFIELD", {"trackedEntityAttribute": "Crp0TEA0010"}), ("HIDEOPTION", element),
                            ("HIDEOPTION", element | option | stage), ("HIDEOPTIONGROUP", element | group | option), ("HIDESECTION", section | element),
                            ("HIDEPROGRAMSTAGE", stage | section), ("SCHEDULEEVENT", {}), ("ASSIGN", {})):
                add(f"create {kind} with {', '.join(v.values()) or 'nothing'}", "POST", of(kind, **v) | {"content": "-"}, by="java")
            rules = {"warm": True, "sets": ["programRuleActions"],
                     "inverse": [f"programRules/{u}?fields=id,programRuleActions[id]" for u in ("Crp0PRul001", "Crp0PRul002")]}
            add("delete, seen from its rule", "DELETE", **rules)
            other = {"programRule": {"id": "Crp0PRul001"}}
            rules["by turns"] = "program rules"
            add("create, the rule's list", "POST", **rules)
            add("replace, another rule", "PUT", other, **rules)
            add("patch the rule", "PATCH", [put("programRule", other["programRule"])], **rules)
            add("patch the environments", "PATCH", [put("programRuleActionEvaluationEnvironments", ["ANDROID"])], warm=True)
            add("create with both environments", "POST", {"programRuleActionEvaluationEnvironments": ["WEB", "ANDROID", "WEB"]})
            add("create with no environments", "POST", {"programRuleActionEvaluationEnvironments": []})
        if self.name == "programRules":
            def actions(name, method, body=None, **more):
                n = self.uid()[-3:]
                one = lambda i: {"id": f"CrpWrPA{i}{n}"}
                made = [["/api/programRuleActions", one(i) | {"programRule": {"id": self.uid()}, "programRuleActionType": "ASSIGN",
                         "content": f"#{{v{i}}}", "data": "1"}] for i in "ab"]
                body = body(one) if callable(body) else body
                add(name, method, body, **{"after": made, "sets": ["programRuleActions"]} | more)
            both = lambda one: {"programRuleActions": [one("b"), one("a")]}
            actions("replace, the same actions", "PUT", both, warm=True)
            actions("replace, one action less", "PUT", lambda one: {"programRuleActions": [one("a")]}, by="java")
            actions("replace, no actions", "PUT", by="java")
            actions("patch the condition, with actions", "PATCH", [put("condition", "1 < 2")], warm=True)
            actions("patch nothing, with actions", "PATCH", [])
            actions("patch the actions away", "PATCH", [put("programRuleActions", [])], by="java")
            actions("set the translations, with actions", "PUT", {"translations": TRANSLATIONS}, sub="/translations")
            add("replace, another program", "PUT", {"program": {"id": "Crp0Prog001"}}, warm=True)
            add("patch the stage", "PATCH", [put("programStage", {"id": "Crp0PStg001"})])
        if self.name == "programRuleVariables":
            source = lambda s, **v: {"programRuleVariableSourceType": s, "dataElement": "-"} | v
            stage = source("DATAELEMENT_NEWEST_EVENT_PROGRAM_STAGE", dataElement={"id": "Crp0DEl0000"}, programStage={"id": "Crp0PStg001"})
            attribute = source("TEI_ATTRIBUTE", trackedEntityAttribute={"id": "Crp0TEA0001"})
            for what, v in (("of a stage", stage), ("of an attribute", attribute), ("of a newest event", source(
                    "DATAELEMENT_NEWEST_EVENT_PROGRAM", dataElement={"id": "Crp0DEl0001"})), ("with a value type", {"valueType": "DATE"}),
                    ("of a stage, with a value type", stage | {"valueType": "DATE"})):
                add(f"create {what}", "POST", v)
                add(f"replace by one {what}", "PUT", v, warm=True)
            add("patch a name", "PATCH", [put("name", f"Patched {self.uid()}")], stage, warm=True)
            # both programs' lists, which Java has read before
            programs = {"warm": True, "inverse": [f"programs/{p}?fields=id,programRuleVariables[id,name]" for p in ("Crp0Prog010", "Crp0Prog001")]}
            add("delete, seen from its program", "DELETE", **programs)
            add("create, the program's list", "POST", **programs)
            add("patch the name, the program's list", "PATCH", [put("name", f"Patched {self.uid()}")], **programs)
            add("replace, another program", "PUT", {"program": {"id": "Crp0Prog001"}}, **programs)
            add("patch the data element", "PATCH", [put("dataElement", {"id": "Crp0DEl0001"})], warm=True)
            add("patch the value type", "PATCH", [put("valueType", "DATE")])
            add("set the translations, with a stage", "PUT", {"translations": TRANSLATIONS}, stage, sub="/translations")
            for what, v in (("a stage without one", stage | {"programStage": "-"}), ("an attribute without one", attribute | {"trackedEntityAttribute": "-"}),
                            ("no value type", self.others | {"valueType": None})):
                add(f"create, {what}", "POST", v, by="java")
            needless = attribute | {"dataElement": {"id": "Crp0DEl0000"}}
            add("create with references it does not need", "POST", needless)
            add("replace with references it does not need", "PUT", needless, needless)
            add("create with an unknown reference it does not need", "POST", attribute | {"dataElement": {"id": "Crp0Nosuch1"}}, by="java")
        if self.name == "documents":
            value = lambda v: {"attributeValues": [{"value": v, "attribute": {"id": "Crp0Attr005"}}]}
            add("create with a unique value that exists", "POST", value("2024-01-02"), by="java")
            add("replace, another unique value", "PUT", value("1999-01-02"))
            add("create without its mandatory attribute", "POST", {"attributeValues": "-"}, by="java")
        if self.name == "sqlViews":
            for p in ("type", "cacheStrategy"):
                add(f"create without {p}", "POST", {p: "-"})
                add(f"replace without {p}", "PUT", {p: "-"}, self.others)
                add(f"patch removes {p}", "PATCH", [{"op": "remove", "path": "/" + p}], self.others)
        if self.name == "categories":
            self.build_categories()
        if self.name == "categoryCombos":
            self.build_category_combos()
        if self.name == "legendSets":
            self.build_legend_sets()
        if self.name == "options":
            self.build_options()
        if self.name == "optionSets":
            self.build_option_sets()
        return self.scenarios

    def build_predictors(self):
        """Java writes both expressions anew with each update."""
        add = self.add
        french = [{"locale": "fr", "property": "DESCRIPTION", "value": "Saut"}]
        skip = {"sampleSkipTest": {"expression": "2 < 1", "translations": french}}
        combo = lambda i: {"outputCombo": {"id": f"Crp0COCm00{i}"}}
        add("create with a skip test", "POST", skip)
        add("create with an empty generator and skip test", "POST", {"generator": {}, "sampleSkipTest": {}})
        add("replace, the same skip test", "PUT", skip, skip, warm=True)
        add("replace, first skip test", "PUT", skip, warm=True)
        add("replace, no skip test", "PUT", None, skip, warm=True)
        add("replace, the output", "PUT", {"output": {"id": "Crp0DEl0001"}}, combo(1))
        add("replace, first output combo", "PUT", combo(0))
        add("replace, another output combo", "PUT", combo(1), combo(0))
        add("replace, no output combo", "PUT", None, combo(0))
        add("replace, output and combo", "PUT", combo(1) | {"output": {"id": "Crp0DEl0001"}}, combo(0))
        add("patch the output", "PATCH", [put("output", {"id": "Crp0DEl0001"})])
        add("patch the output combo", "PATCH", [put("outputCombo", {"id": "Crp0COCm001"})], combo(0))
        add("patch: remove the output combo", "PATCH", [{"op": "remove", "path": "/outputCombo"}], combo(0))
        add("patch the generator", "PATCH", [put("generator", {"expression": "3"})], skip, warm=True)
        add("patch: remove the skip test", "PATCH", [{"op": "remove", "path": "/sampleSkipTest"}], skip, warm=True)
        add("set the translations, with a skip test", "PUT", {"translations": TRANSLATIONS}, skip, sub="/translations", warm=True)
        add("delete with a skip test", "DELETE", None, skip, by="java")

    def build_validation_rules(self):
        """Java writes both expressions anew with each update."""
        levels = ["validationruleorganisationunitlevels", "validationruleid", "organisationunitlevel"]
        add = lambda *args, **more: self.add(*args, **{"members table": levels} | more)
        side = lambda e="2", **v: {"expression": e, "description": "d"} | v
        french = [{"locale": "fr", "property": "DESCRIPTION", "value": "Gauche"}]
        two = {"organisationUnitLevels": [1, 2]}
        add("create with levels", "POST", two)
        add("create with a level twice", "POST", {"organisationUnitLevels": [3, 1, 3]})
        add("create with empty sides", "POST", {"leftSide": {}, "rightSide": {}})
        add("create with equal sides", "POST", {"leftSide": side(), "rightSide": side()})
        add("create with a full side", "POST", {"leftSide": side(slidingWindow=None, missingValueStrategy="NEVER_SKIP", translations=french,
                                                                displayDescription="x")})
        add("create with a short name", "POST", {"shortName": f"S {self.uid()}"})
        add("create with a side with an id", "POST", {"leftSide": side(id=1)}, by="java")
        add("replace, a side", "PUT", {"leftSide": side()}, warm=True)
        add("replace, the same", "PUT", None, None, warm=True)
        add("replace, the same levels", "PUT", two, two, warm=True)
        add("replace, other levels", "PUT", {"organisationUnitLevels": [2, 4]}, two, warm=True)
        add("replace, no levels", "PUT", None, two, warm=True)
        add("replace, first levels", "PUT", two, warm=True)
        add("replace with translations", "PUT", {"translations": TRANSLATIONS, "leftSide": side(translations=french)}, two)
        add("patch the operator", "PATCH", [put("operator", "less_than")], two | {"leftSide": side(translations=french)}, warm=True)
        add("patch nothing, with levels", "PATCH", [], two)
        add("patch a side", "PATCH", [put("rightSide", side("3", slidingWindow=True))], warm=True)
        add("patch the period type", "PATCH", [put("periodType", "Yearly")])
        add("patch the levels", "PATCH", [put("organisationUnitLevels", [5])], two, warm=True)
        add("patch: remove the levels", "PATCH", [{"op": "remove", "path": "/organisationUnitLevels"}], two)
        add("set the sharing, with levels", "PUT", {"public": "r-------"}, two, sub="/sharing", warm=True)
        add("set the same sharing, with levels", "PUT", {"public": "rw------"}, two, sub="/sharing")
        add("set the translations, with levels", "PUT", {"translations": TRANSLATIONS}, two, sub="/translations", warm=True)
        add("access control, with levels", "POST", {"object": {"publicAccess": "r-------"}}, two,
            path=f"/api/sharing?type=validationRule&id={self.uid()}")
        add("delete with levels", "DELETE", None, two, by="java")

    def build_program_indicators(self):
        """Java writes all period boundaries anew with each update, as it does with legends."""
        columns = ["uid", "code", "boundarytarget", "analyticsperiodboundarytype", "offsetperiods", "offsetperiodtypeid",
                   "created", "lastupdated", "lastupdatedby"]
        targets = (("EVENT_DATE", "AFTER_START"), ("EVENT_DATE", "BEFORE_END"), ("ENROLLMENT_DATE", "AFTER_END"))
        def add(name, method, body=None, given=None, ids=True, **more):
            n = self.uid()[-3:]
            def boundary(b):
                i, v = (b, {}) if isinstance(b, int) else b
                one = {"id": f"CrpWrPb{'abc'[i]}{n}", "boundaryTarget": targets[i][0],
                       "analyticsPeriodBoundaryType": targets[i][1] + "_OF_REPORTING_PERIOD"} | v
                return {k: x for k, x in one.items() if x != "-"}
            made = lambda v: [boundary(b) for b in v] if isinstance(v, list) else v
            key = "analyticsPeriodBoundaries"
            fill = lambda v: v | {key: made(v[key])} if isinstance(v, dict) and key in v else v
            if isinstance(body, list):
                body = [o | {"value": made(o["value"])} if o["path"] == "/" + key and "value" in o else o for o in body]
            shown = ", ".join(f"'{c}', {c}" for c in (columns if ids else columns[1:]))
            self.add(name, method, fill(body), fill(given), **{"sets": [key],
                     "members table": ["periodboundary", "programindicatorid", f"jsonb_build_object({shown})"]} | more)
        few = {"analyticsPeriodBoundaries": [0, 1]}
        of = lambda *b: {"analyticsPeriodBoundaries": list(b)}
        add("create with boundaries", "POST", few)
        add("create with boundaries and a style", "POST", self.others | few)
        add("create with a full boundary", "POST", of((0, {"code": f"B {self.uid()}", "offsetPeriods": -2, "offsetPeriodType": "Monthly",
            "created": "2020-01-02T03:04:05.678", "lastUpdated": "2020-01-02T03:04:05.678", "access": {"read": True}, "displayName": "x",
            "attributeValues": [], "translations": [], "sharing": {"users": {}, "userGroups": {}}})))
        add("create with an empty boundary", "POST", of((0, {"boundaryTarget": "-", "analyticsPeriodBoundaryType": "-"})))
        add("create with the same boundary twice", "POST", of(0, (1, {"analyticsPeriodBoundaryType": "AFTER_START_OF_REPORTING_PERIOD"})))
        add("create with the same boundary, no offset and 0", "POST", of(0, (1, {
            "analyticsPeriodBoundaryType": "AFTER_START_OF_REPORTING_PERIOD", "offsetPeriods": 0})))
        for what, v in (("an unknown type", {"analyticsPeriodBoundaryType": "NOSUCH"}), ("a long target", {"boundaryTarget": "x" * 51}),
                        ("a bad id", {"id": "x"}), ("an unknown period type", {"offsetPeriodType": "Nosuch"}), ("a name", {"name": "x"})):
            add(f"create with a boundary with {what}", "POST", of((0, v)), by="java", **({"random ids": True, "ids": False} if what == "a bad id" else {}))
        without = of((0, {"id": "-"}), (1, {"id": "-"}))
        add("create with boundaries without ids", "POST", without, ids=False, **{"random ids": True})
        add("replace, boundaries without ids", "PUT", without, few, ids=False, **{"random ids": True})
        add("replace, the same boundaries", "PUT", few, few, warm=True)
        add("replace, a changed boundary", "PUT", of((0, {"offsetPeriods": 3, "offsetPeriodType": "Yearly"}), 1), few, warm=True)
        add("replace, other boundaries", "PUT", of(1, 2), few, warm=True)
        add("replace, no boundaries", "PUT", None, few, warm=True)
        add("replace, first boundaries", "PUT", few, warm=True)
        add("replace, a style, with boundaries", "PUT", few | {"style": {"color": "#000"}}, few | {"style": {"color": "#fff"}})
        add("replace, a style taken away, with boundaries", "PUT", few, few | {"style": {"color": "#fff"}})
        add("patch something else, with boundaries", "PATCH", [put("name", f"Patched {self.uid()}")], few, warm=True)
        add("patch nothing, with boundaries", "PATCH", [], few)
        add("patch something else, with boundaries and a style", "PATCH", [put("name", f"Patched {self.uid()}")], self.others | few)
        add("patch nothing, a full boundary", "PATCH", [], of((0, {"code": f"B {self.uid()}", "offsetPeriods": 1, "offsetPeriodType": "Weekly"})))
        add("patch the boundaries", "PATCH", [put("analyticsPeriodBoundaries", [2])], few, warm=True)
        add("patch: remove the boundaries", "PATCH", [{"op": "remove", "path": "/analyticsPeriodBoundaries"}], few)
        add("set the sharing, with boundaries", "PUT", {"public": "r-------"}, few, sub="/sharing")
        add("set the translations, with boundaries", "PUT", {"translations": TRANSLATIONS}, few, sub="/translations")
        add("access control, with boundaries", "POST", {"object": {"publicAccess": "r-------"}}, few,
            path=f"/api/sharing?type=programIndicator&id={self.uid()}")
        add("delete with boundaries", "DELETE", None, few, by="java")
        add("create with nothing but the program", "POST", {"analyticsType": "-", "aggregationType": "-", "expression": "-"})
        combo = lambda *names: {name: {"id": "Crp0CCmb001"} for name in names}
        both = combo("categoryCombo", "attributeCombo")
        add("create with combos", "POST", both)
        add("replace, other combos", "PUT", both, few)
        add("replace, without the combos", "PUT", few, both)
        add("replace, one combo", "PUT", combo("attributeCombo"), combo("categoryCombo"))
        add("replace, the combos unchanged, with a style", "PUT", self.others | both, self.others | both)
        add("patch a combo", "PATCH", [put("categoryCombo", {"id": "Crp0CCmb001"})], few)
        add("patch: remove a combo", "PATCH", [{"op": "remove", "path": "/categoryCombo"}], both)
        style = {"style": {"color": "#fff"}}
        add("replace, a style and the combos", "PUT", None, style | both, by="java")
        add("replace, a style and the program", "PUT", {"program": {"id": "Crp0Prog000"}}, style, by="java")
        add("patch the program, with a style", "PATCH", [put("program", {"id": "Crp0Prog000"})], style, by="java")
        # a program's own list, which Java caches; these programs are used here only
        first, second = {"program": {"id": "Crp0Prog003"}}, {"program": {"id": "Crp0Prog004"}}
        programs = {"inverse": [f"programs/{p}?fields=id,programIndicators[id]" for p in ("Crp0Prog003", "Crp0Prog004")],
                    "by turns": "programs", "warm": True}
        add("create in a program", "POST", first, **programs)
        add("replace, another program", "PUT", second, first, **programs)
        add("patch the program", "PATCH", [put("program", second["program"])], first, **programs)
        add("replace, the same program", "PUT", first, first, **programs)
        add("create in a private program as the editor", "POST", first, user="corpuseditor", by="java", **programs)

    def build_tracked_entity_types(self):
        """Java writes all attributes of a type anew with each update."""
        columns = ["uid", "code", "trackedentityattributeid", "displayinlist", "mandatory", "searchable", "sort_order",
                   "created", "lastupdated", "lastupdatedby"]
        key, teas = "trackedEntityTypeAttributes", ("Crp0TEA0000", "Crp0TEA0010", "Crp0TEA0001")  # the last one is private
        def add(name, method, body=None, given=None, ids=True, **more):
            n = self.uid()[-3:]
            def attribute(a):
                i, v = (a, {}) if isinstance(a, int) else a
                one = {"id": f"CrpWrTa{'abc'[i]}{n}", "trackedEntityAttribute": {"id": teas[i]}} | v
                return {k: x for k, x in one.items() if x != "-"}
            made = lambda v: [attribute(a) for a in v] if isinstance(v, list) else v
            fill = lambda v: v | {key: made(v[key])} if isinstance(v, dict) and key in v else v
            if isinstance(body, list):
                body = [o | {"value": made(o["value"])} if o["path"] == "/" + key and "value" in o else o for o in body]
            shown = ", ".join(f"'{c}', {c}" for c in (columns if ids else columns[1:]))
            self.add(name, method, fill(body), fill(given), **{
                "members table": ["trackedentitytypeattribute", "trackedentitytypeid", f"jsonb_build_object({shown})", "sort_order"]} | more)
        of = lambda *a: {key: list(a)}
        few = of((0, {"mandatory": True, "displayInList": True}), (1, {"searchable": True}))
        add("create with attributes", "POST", few)
        add("create with attributes, other values", "POST", self.others | few)
        add("create with attributes in another order", "POST", of(1, 0))
        add("create with a full attribute", "POST", of((0, {"code": f"A {self.uid()}", "mandatory": False, "displayInList": False, "searchable": False,
            "created": "2020-01-02T03:04:05.678", "lastUpdated": "2020-01-02T03:04:05.678", "access": {"read": True}, "displayName": "x", "name": "y",
            "valueType": "TEXT", "displayShortName": "z", "trackedEntityType": {"id": self.uid()}, "attributeValues": [], "translations": [],
            "sharing": {"users": {}, "userGroups": {}}})))
        add("create with nulls in an attribute", "POST", of((0, {"mandatory": None, "searchable": None, "code": None})))
        without = of((0, {"id": "-"}), (1, {"id": "-"}))
        add("create with attributes without ids", "POST", without, ids=False, **{"random ids": True})
        for what, v in (("an unknown attribute", {"trackedEntityAttribute": {"id": "Crp0Nosuch1"}}), ("no attribute", {"trackedEntityAttribute": "-"}),
                        ("a text for a flag", {"mandatory": "x"}), ("the list flag null", {"displayInList": None}), ("another type", {"trackedEntityType": {"id": "Crp0TETy001"}})):
            add(f"create with an attribute with {what}", "POST", of((0, v)), by="java")
        add("create with an attribute twice", "POST", of(0, (1, {"trackedEntityAttribute": {"id": teas[0]}})), by="java")
        add("create with attributes null", "POST", {key: None}, by="java")
        add("create with a private attribute", "POST", of(2))
        add("create with a private attribute as corpuseditor", "POST", of(2), user="corpuseditor", by="java")
        add("replace, the same attributes", "PUT", few, few, warm=True)
        add("replace, attributes without ids", "PUT", without, few, ids=False, **{"random ids": True})
        add("replace, a changed attribute", "PUT", of((0, {"searchable": True}), 1), few, warm=True)
        add("replace, another order", "PUT", of(1, 0), few, warm=True)
        add("replace, other attributes", "PUT", of(1, 2), few, warm=True)
        add("replace, no attributes", "PUT", {}, few, warm=True)
        add("replace, first attributes", "PUT", few, {}, warm=True)
        add("replace, a style, with attributes", "PUT", few | {"style": {"color": "#000"}}, few | {"style": {"color": "#fff"}})
        name = lambda: [put("name", f"Patched {self.uid()}")]
        add("patch something else, with attributes", "PATCH", name(), few, warm=True)
        add("patch nothing, with attributes", "PATCH", [], few)
        add("patch something else, other values and attributes", "PATCH", name(), self.others | few)
        add("patch nothing, an attribute with nulls", "PATCH", [], of((0, {"mandatory": None, "searchable": None})))
        add("patch the attributes", "PATCH", [put(key, [2])], few, warm=True)
        add("patch: remove the attributes", "PATCH", [{"op": "remove", "path": "/" + key}], few)
        add("set the sharing, with attributes", "PUT", {"public": "r-------"}, few, sub="/sharing")
        add("set the translations, with attributes", "PUT", {"translations": TRANSLATIONS}, few, sub="/translations")
        add("access control, with attributes", "POST", {"object": {"publicAccess": "r-------"}}, few,
            path=f"/api/sharing?type=trackedEntityType&id={self.uid()}")
        add("delete with attributes", "DELETE", None, few, warm=True)
        add("delete with attributes as another user", "DELETE", None, few, user="corpussuper")

    def build_dashboards(self):
        """Their items, which Java writes anew with each update, and what is stored as JSON. Java cannot
        write a dashboard as the JSON it would apply a patch to: each patch is an error."""
        def add(name, method, body=None, given=None, sub="", **more):
            if "generated" in name:
                more["random ids"] = True
            own = {}  # ids for this scenario alone

            def renamed(v):
                def new(m):
                    if m[0] not in own:
                        n[0] += 1
                        own[m[0]] = f"CrpWrDI{n[0]:04d}"
                    return own[m[0]]
                return json.loads(re.sub(r"CrpWrDIt\d{3}", new, json.dumps(v)))

            self.add(name, method, renamed(body), renamed(given), sub=sub, **more)

        n = [0]

        def items(*contents, ids=True):
            """Each with an id of its own."""
            out = []
            for c in contents:
                n[0] += 1
                out.append(({"id": f"CrpWrDIt{n[0]:03d}"} if ids else {}) | c)
            return {"dashboardItems": out}

        ref = lambda uid: {"id": uid}
        kinds = {"a visualization": {"visualization": ref("Crp0Visu001")}, "an event visualization": {"eventVisualization": ref("Crp0EVis001")},
                 "a map": {"map": ref("Crp0Map0001") | {"name": "x"}}, "an event chart": {"eventChart": ref("Crp0EVis001")}, "an event report": {"eventReport": ref("Crp0EVis001")},
                 "a text": {"text": "Hello \"ä\""}, "users": {"users": [ref("Crp0User002"), ref(A)]}, "reports": {"reports": [ref("Crp0Rept002"), ref("Crp0Rept001")]},
                 "documents": {"resources": [ref("Crp0Docm002"), ref("Crp0Docm001")]}, "messages": {"messages": True}, "no messages": {"messages": False},
                 "an app": {"appKey": "app"}, "several contents": {"text": "x", "messages": True, "appKey": "y", "users": [ref(A)], "map": ref("Crp0Map0001")},
                 "a place": {"text": "x", "x": 1, "y": 2, "height": 3, "width": 4, "shape": "FULL_WIDTH"},
                 "nulls": {"text": "x", "x": None, "shape": None, "map": None, "messages": None, "appKey": None, "code": None},
                 "a creation": {"text": "x", "created": "2020-01-02T03:04:05.678", "lastUpdated": "2020-01-02T03:04:05.678"},
                 "translations": {"text": "x", "translations": [{"locale": "fr", "property": "TEXT", "value": "y"}]},
                 "what the API shows": {"text": "x", "displayText": "x", "type": "TEXT", "contentCount": 1, "interpretationCount": 0, "interpretationLikeCount": 0,
                                        "href": "/dashboardItems/x", "access": {"read": True}, "users": [], "reports": [], "resources": []}}
        every = [k for name, k in kinds.items() if name != "nulls"]
        for what, k in kinds.items():
            add("create with an item: " + what, "POST", items(k))
        add("create with an item with a code", "POST", items({"text": "x", "code": "CrpWrDashIt1"}))
        add("create with every item", "POST", items(*every))
        add("create with items and generated ids", "POST", items({"text": "a"}, {"text": "b"}, {"text": "c"}, ids=False))
        for what, k in {"nothing": {}, "an empty text": {"text": ""}, "no links": {"users": []}, "an unknown map": {"map": ref("Crp0Nosuch1")}, "a user twice": {"users": [ref(A), ref(A)]},
                        "an unknown user": {"users": [ref("Crp0Nosuch1")]}, "an unknown shape": {"text": "x", "shape": "NOSUCH"}, "a text for a number": {"text": "x", "x": "1"}}.items():
            add("create with an item without a type: " + what if not k else "create with a wrong item: " + what, "POST", items(k), by="java")
        taken = items({"text": "x"})["dashboardItems"][0]
        add("create with an item twice", "POST", {"dashboardItems": [taken, taken]}, by="java")
        add("create with null for the items", "POST", {"dashboardItems": None}, by="java")
        given = items({"text": "a"}, {"map": ref("Crp0Map0001")}, {"users": [ref(A), ref("Crp0User002")]})
        one, two, three = given["dashboardItems"]
        name = [put("description", "patched")]
        for what, new in {"the same": [one, two, three], "another order": [three, one, two], "one fewer": [one, three], "none": [], "other contents": [one | {"text": "z"}, two | {"x": 5}, three | {"users": [ref("Crp0User002")]}]}.items():
            add("replace the items: " + what, "PUT", {"dashboardItems": new}, given, warm=True)
        add("replace the items, one more", "PUT", {"dashboardItems": [one, two]}, {"dashboardItems": [one]}, warm=True)
        add("replace the items, first ones", "PUT", given, warm=True)
        add("replace without the items", "PUT", {}, given, warm=True)
        add("patch something else, with items", "PATCH", name, given)
        for who in ("admin", "corpussuper"):
            more = {} if who == "admin" else {"user": who}
            add(f"replace with everything Java shows, with items, as {who}", "PUT", {}, items(*every), echo=True, **more)
            add(f"set the sharing, with items, as {who}", "PUT", {"public": "r-------"}, given, sub="/sharing", **more)
            add(f"set the translations, with items, as {who}", "PUT", {"translations": TRANSLATIONS}, given, sub="/translations", **more)
            add(f"delete with items, as {who}", "DELETE", None, given, warm=True, **more)
        add("delete with every item", "DELETE", None, items(*every), warm=True)
        layout = lambda n: {"layout": {"spacing": {"column": 5, "row": 6}, "columns": [{"index": i, "span": 2} for i in range(n)]}}
        values = {"a layout": layout(2), "sixty columns": layout(60), "an empty layout": {"layout": {}}, "no layout": {"layout": None}, "a column without a span": {"layout": {"columns": [{"index": 1}]}},
                  "item settings": {"itemConfig": {"insertHeight": 3, "insertPosition": "END"}}, "empty item settings": {"itemConfig": {}}, "no item settings": {"itemConfig": None},
                  "an embedded dashboard": {"embedded": {"provider": "SUPERSET", "id": "abc", "options": {"hideTab": True, "filters": {"visible": True}}, "security": {"restrictOrgUnitHierarchy": True}}},
                  "an empty embedded dashboard": {"embedded": {}}, "no embedded dashboard": {"embedded": None},
                  "filters": {"restrictFilters": True, "allowedFilters": ["pe", "ou", "b", "pe"]}, "favorites": {"favorites": ["Crp0User003", A, "Crp0User002", "x", A]}}
        full = layout(1) | values["item settings"] | values["an embedded dashboard"] | values["filters"] | values["favorites"]
        for what, v in values.items():
            add("create with " + what, "POST", v)
            add("replace with " + what, "PUT", v, full)
        add("replace without them", "PUT", {}, full, warm=True)
        add("patch something else, with all of them", "PATCH", name, full, warm=True)
        for what, v in {"61 columns": layout(61), "an unknown position": {"itemConfig": {"insertPosition": "NOSUCH"}}, "an unknown provider": {"embedded": {"provider": "NOSUCH"}},
                        "null for the filters": {"allowedFilters": None}, "null for the favorites": {"favorites": None}, "a text for the filters": {"allowedFilters": "x"}}.items():
            add("create with " + what, "POST", v, by="java")
        # everyone may have dashboards of their own
        mine = items({"text": "x"}, {"visualization": ref("Crp0Visu001")}, {"resources": [ref("Crp0Docm001")]})
        add("create as corpusbasic", "POST", mine, user="corpusbasic")
        add("create as corpuseditor", "POST", items({"text": "x"}, {"visualization": ref("Crp0Visu001")}), user="corpuseditor")
        add("create as corpusbasic, with a hidden report", "POST", items({"reports": [ref("Crp0Rept002")]}), user="corpusbasic", by="java")
        add("create as corpusbasic, with a hidden event visualization", "POST", items({"eventVisualization": ref("Crp0EVis001")}), user="corpusbasic", by="java")
        add("create as corpusbasic, for all", "POST", {"sharing": {"public": "r-------"}}, user="corpusbasic", by="java")
        open_ = {"sharing": {"public": "rw------"}}
        add("replace as corpuseditor", "PUT", items({"text": "y"}), items({"text": "x"}) | open_, user="corpuseditor")
        add("delete as corpuseditor", "DELETE", None, items({"text": "x"}) | open_, user="corpuseditor")

    def build_approval_levels(self):
        """Java gives each its number, by organisation unit level."""
        add, group_set = self.add, lambda i: {"categoryOptionGroupSet": {"id": f"Crp0COGS00{i}"}}
        name = [put("name", f"Patched {self.uid()}")]
        add("create with a number", "POST", {"level": 9})
        add("create with a group set", "POST", group_set(1))
        add("create with the name of the unit level", "POST", {"orgUnitLevelName": "x"})
        add("create with an unknown group set", "POST", group_set(9), by="java")
        for level in (2, 1, 0, "x", None, "-"):
            add(f"create for unit level {level}", "POST", {"orgUnitLevel": level}, by="java")
        add("create for unit level 2 with a group set", "POST", {"orgUnitLevel": 2} | group_set(1), by="java")
        for number in (1, 7):
            add(f"replace, number {number}", "PUT", {"level": number}, warm=True)
            add(f"patch the number to {number}", "PATCH", [put("level", number)], warm=True)
        add("patch something else", "PATCH", name, group_set(1), warm=True)
        add("patch the group set", "PATCH", [put("categoryOptionGroupSet", group_set(1)["categoryOptionGroupSet"])])
        add("patch: remove the group set", "PATCH", [{"op": "remove", "path": "/categoryOptionGroupSet"}], group_set(1))
        add("replace, without the group set", "PUT", {}, group_set(1))
        add("set the sharing, with a group set", "PUT", {"public": "r-------"}, group_set(1), sub="/sharing")
        add("set the translations, with a group set", "PUT", {"translations": TRANSLATIONS}, group_set(1), sub="/translations")
        add("delete, with a group set", "DELETE", None, group_set(1), warm=True)

    def build_user_roles(self):
        """Authorities, which nobody can give who does not have them, and restrictions."""
        add = self.add
        name = [put("description", "patched")]
        some, other = {"authorities": ["F_METADATA_IMPORT", "M_x"], "restrictions": ["R1", "R2"]}, {"authorities": ["F_METADATA_IMPORT", "F_y", ""]}
        everything = {"authorities": ["ALL"]}
        add("create with an authority twice", "POST", {"authorities": ["b", "a", "b"]})
        for what, given in (("no authorities", {"authorities": []}), ("authorities", some), ("all authorities", everything)):
            add(f"replace {what}", "PUT", other, given, warm=True)
            add(f"replace {what} by the same", "PUT", given, given)
            add(f"patch something else, with {what}", "PATCH", name, given, warm=True)
            add(f"set the sharing, with {what}", "PUT", {"public": "r-------"}, given, sub="/sharing")
            add(f"set the translations, with {what}", "PUT", {"translations": TRANSLATIONS}, given, sub="/translations")
            add(f"delete with {what}", "DELETE", None, given, warm=True)
            add(f"delete with {what} as another user", "DELETE", None, given, user="corpussuper")
        add("patch the authorities", "PATCH", [put("authorities", ["F_y"])], some, warm=True)
        add("patch the restrictions", "PATCH", [put("restrictions", ["R3"])], some, warm=True)
        add("patch: remove the authorities", "PATCH", [{"op": "remove", "path": "/authorities"}], some, warm=True)
        add("patch: append an authority", "PATCH", [{"op": "add", "path": "/authorities/-", "value": "F_y"}], some, warm=True)
        add("patch: append an authority it has", "PATCH", [{"op": "add", "path": "/authorities/-", "value": "M_x"}], some)
        users = {"users": [{"id": A}]}
        add("create with users", "POST", users)
        add("replace with users", "PUT", users | {"description": "changed"})
        add("patch the users", "PATCH", [put("users", users["users"])], by="java")
        for what, v in (("null", None), ("a text", "x"), ("null among them", [None, "a"])):
            add(f"create with {what} for the authorities", "POST", {"authorities": v}, by="java")
        # corpuseditor has the authorities for user roles
        held, shared = {"authorities": ["F_USERROLE_DELETE"]}, {"sharing": {"public": "rw------"}}
        add("create as the editor, with authorities of their own", "POST", held, user="corpuseditor")
        add("create as the editor, with others", "POST", some, user="corpuseditor", by="java")
        add("create as the editor, with all", "POST", everything, user="corpuseditor", by="java")
        for what, given, by in (("authorities of their own", held, "rust"), ("others", some, "java"), ("all", everything, "java")):
            given = given | shared
            add(f"replace as the editor, from {what}", "PUT", held, given, user="corpuseditor", by="java" if what == "all" else "rust")
            add(f"patch as the editor, with {what}", "PATCH", name, given, user="corpuseditor", by=by)
            add(f"set the sharing as the editor, with {what}", "PUT", {"public": "r-------"}, given, sub="/sharing", user="corpuseditor", by=by)
            add(f"access control as the editor, with {what}", "POST", {"object": {"publicAccess": "r-------"}}, given, by=by,
                path=f"/api/sharing?type=userRole&id={self.uid()}", user="corpuseditor")
            add(f"set the translations as the editor, with {what}", "PUT", {"translations": TRANSLATIONS}, given, sub="/translations", user="corpuseditor")
            add(f"delete as the editor, with {what}", "DELETE", None, given, user="corpuseditor", by="java" if what == "all" else "rust")

    def build_filters(self):
        """Saved search criteria: JSON that Java checks and writes anew."""
        event, entity = self.name == "eventFilters", self.name == "trackedEntityInstanceFilters"
        key = "eventQueryCriteria" if event else "entityQueryCriteria" if entity else "programStageQueryCriteria"
        unit, day = "orgUnit" if not event and not entity else "organisationUnit", "2024-02-03T00:00:00.000"
        relative, absolute = {"type": "RELATIVE", "period": "LAST_5_YEARS", "startBuffer": -5}, {"type": "ABSOLUTE", "startDate": day}
        date = "eventDate" if event or entity else "enrolledAt"
        users = ["Crp0User001", "Crp0User002", A]
        data = {"dataFilters": [{"dataItem": "Crp0DEl0000", "ge": "1", "le": "20"}, {"dataItem": "Crp0DEl0001", "in": ["b", "a", "zz", "a"], "like": "x\"ä"},
                                {"dataItem": "Crp0DEl0002", "dateFilter": absolute, "null": True}]}
        attributes = {"attributeValueFilters": [{"attribute": "Crp0TEA0000", "sw": "a", "ew": "b", "in": ["3", "1", "2"]},
                                                {"attribute": "Crp0TEA0010", "dateFilter": relative, "null": False, "eq": "1"}]}
        good = {"nothing": {}, "a relative period": {date: relative}, "an absolute period": {date: absolute}, "a period without a type": {date: {}},
                "assigned users": {"assignedUserMode": "PROVIDED", "assignedUsers": users}, "the current user": {"assignedUserMode": "CURRENT"},
                "a unit": {unit: "Crp0OrgU001", "ouMode": "DESCENDANTS"}, "all units": {"ouMode": "ALL"}, "nulls": {"followUp": None, unit: None, date: None},
                "columns": {"displayColumnOrder": ["b", "a"]}, "null for the columns": {"displayColumnOrder": None}, "follow up": {"followUp": False}}
        bad = {"an unknown member": {"nosuch": 1}, "an unknown mode": {"ouMode": "NOSUCH"}, "a text for a flag": {"followUp": "true"},
               "a day for a date": {date: {"type": "ABSOLUTE", "startDate": "2024-02-03"}}, "an unknown period": {date: {"period": "NOSUCH"}}}
        if event:
            good |= {"data filters": data, "events": {"events": ["CrpEvent002", "CrpEvent001"]}, "an open absolute period": {date: {"type": "ABSOLUTE"}},
                     "an order": {"order": "dueDate:asc"}, "provided users without users": {"assignedUserMode": "PROVIDED"}, "a selected unit without a unit": {"ouMode": "SELECTED"},
                     "a status": {"status": "OVERDUE"}, "an unknown element": {"dataFilters": [{"dataItem": "Crp0Nosuch1"}]}, "users without a mode": {"assignedUsers": users}}
            bad |= {"users in another mode": {"assignedUserMode": "ANY", "assignedUsers": users}, "events and data filters": data | {"events": ["CrpEvent001"]},
                    "a column twice": {"displayColumnOrder": ["a", "a"]}, "an unknown unit": {unit: "Crp0Nosuch1"}}
        else:
            good |= {"attribute filters": attributes, "statuses": {"eventStatus": "SKIPPED", "enrollmentStatus": "CANCELLED"}, "a column twice": {"displayColumnOrder": ["a", "a"]},
                     "users in another mode": {"assignedUserMode": "ANY", "assignedUsers": users}}
            bad |= {"provided users without users": {"assignedUserMode": "PROVIDED"}, "a selected unit without a unit": {"ouMode": "SELECTED"}, "an open absolute period": {date: {"type": "ABSOLUTE"}},
                    "an unknown attribute": {"attributeValueFilters": [{"attribute": "Crp0Nosuch1"}]}, "no attribute": {"attributeValueFilters": [{"eq": "1"}]},
                    "an open period of an attribute": {"attributeValueFilters": [{"attribute": "Crp0TEA0000", "dateFilter": {"type": "ABSOLUTE"}}]}}
            if entity:
                good |= {"an order": {"order": "createdAt:desc,Crp0TEA0000,inactive:asc"}, "entities": {"trackedEntityInstances": ["CrpEntit002", "CrpEntit001"]},
                         "an unknown unit": {unit: "Crp0Nosuch1"}, "a stage and a type": {"programStage": "Crp0Nosuch1", "trackedEntityType": "Crp0Nosuch2"}}
                bad |= {"an unknown order": {"order": "nosuch:asc"}, "an unknown direction": {"order": "createdAt:up"}}
            else:
                good |= {"data filters": data, "an unknown order": {"order": "nosuch:up"}}
                bad |= {"an unknown unit": {unit: "Crp0Nosuch1"}, "an unknown element": {"dataFilters": [{"dataItem": "Crp0Nosuch1"}]}, "no element": {"dataFilters": [{"eq": "1"}]}}
        full = {}
        for v in good.values():
            full |= {k: x for k, x in v.items() if x is not None and k not in ("events", "trackedEntityInstances", "displayColumnOrder")}
        full |= {"assignedUserMode": "PROVIDED", "assignedUsers": users, unit: "Crp0OrgU001", "ouMode": "SELECTED", date: absolute, "displayColumnOrder": ["b", "a"]}
        if entity:
            full["order"] = "createdAt:desc"
        for what, c in good.items():
            java = {"by": "java"} if what == "null for the columns" else {}
            self.add("create with criteria: " + what, "POST", {key: c}, **java)
            self.add("replace with criteria: " + what, "PUT", {key: c}, {key: full}, **java)
        for what, c in bad.items():
            self.add("create with wrong criteria: " + what, "POST", {key: c}, by="java")
            self.add("patch to wrong criteria: " + what, "PATCH", [put(key, c)], {key: full}, by="java")
        self.add("create with all criteria", "POST", {key: full})
        self.add("replace, all criteria known to Java", "PUT", {key: good["a unit"]}, {key: full}, warm=True)
        name = [put("name", f"Patched {self.uid()}")]
        self.add("patch something else, with all criteria", "PATCH", name, {key: full}, warm=True)
        self.add("patch something else, with null for the columns", "PATCH", name, {key: good["null for the columns"]})
        self.add("patch the criteria", "PATCH", [put(key, good["a unit"])], {key: full}, warm=True)
        working_list = not event and not entity
        self.add("patch: remove the criteria", "PATCH", [{"op": "remove", "path": "/" + key}], {key: full})
        self.add("create with null for the criteria", "POST", {key: None}, by="java" if working_list else "rust")
        self.add("create without criteria", "POST", {key: "-"})
        self.add("set the sharing, with all criteria", "PUT", {"public": "r-------"}, {key: full}, sub="/sharing")
        self.add("set the translations, with all criteria", "PUT", {"translations": TRANSLATIONS}, {key: full}, sub="/translations")
        self.add("delete, with all criteria", "DELETE", None, {key: full})
        open_ = {"sharing": {"public": "rw------"}}
        self.add("replace as corpuseditor", "PUT", {key: good["a unit"]}, open_, user="corpuseditor")
        self.add("replace as corpuseditor, private with an owner", "PUT", {"sharing": {"owner": A, "public": "--------"}}, open_, user="corpuseditor", by="java")
        self.add("patch as corpuseditor", "PATCH", [put("description", "x")], open_, user="corpuseditor")
        self.add("create as corpuseditor", "POST", user="corpuseditor")
        if entity:
            one = {"programStage": "Crp0PStg001", "eventStatus": "SCHEDULE", "eventCreatedPeriod": {"periodFrom": -3}, "assignedUserMode": "PROVIDED", "assignedUsers": users}
            self.add("create with event filters", "POST", {"eventFilters": [one, {}]}, by="java")
            self.add("create with null for the event filters", "POST", {"eventFilters": None}, by="java")
            for what, old in (("before", lambda c: {"followup": True, "enrollmentStatus": "ACTIVE", "enrollmentCreatedPeriod": {"periodFrom": -3}} | c),
                              ("after", lambda c: c | {"followup": True, "enrollmentStatus": "ACTIVE", "enrollmentCreatedPeriod": {"periodFrom": -3, "periodTo": 2}}),
                              ("without", lambda c: {"followup": False}), ("null after", lambda c: c | {"followup": None, "enrollmentStatus": None, "enrollmentCreatedPeriod": None}),
                              ("only null", lambda c: {"enrollmentStatus": None}), ("only a null period", lambda c: {"enrollmentCreatedPeriod": None})):
                self.add(f"create with old members, {what} the criteria", "POST", old({key: {"followUp": False, "order": "createdAt"}}))
                self.add(f"replace with old members, {what} the criteria", "PUT", old({key: {"followUp": False, "order": "createdAt"}}), {key: full})
            self.add("create with an old member, unknown", "POST", {"enrollmentStatus": "NOSUCH"}, by="java")
            self.add("patch an old member", "PATCH", [put("followup", True)], by="java")
            self.add("create with no event filters", "POST", {"eventFilters": []})
            self.add("replace the event filters", "PUT", {"eventFilters": [one]}, {"eventFilters": [{}, one]}, warm=True, by="java")
            self.add("replace without the event filters", "PUT", {}, {"eventFilters": [{}, one]}, warm=True, by="java")
            self.add("patch something else, with event filters", "PATCH", name, {"eventFilters": [{}, one]}, warm=True, by="java")

    def build_expression_items(self):
        add, operand = self.add, "#{Crp0DEl0000.HllvX50cXC0}"  # with the default option combo
        for what, text in (("arithmetic", "-(1.5 + #{Crp0DEl0000}) * 2 / 3"), ("an operand", operand + " + #{Crp0DEl0001}"),
                           ("a division by zero", "1/0"), ("spaces and lines", " 1\n+ 2 "), ("two signs", "1 - -2"), ("nested parentheses", "((1))")):
            add("create with " + what, "POST", {"expression": text})
            add("patch: " + what, "PATCH", [put("expression", text)])
        for what, text in (("a function", "if(1 > 2, 3, 4)"), ("an open parenthesis", "(1"), ("nonsense", "nosuch"), ("blanks", "  "), ("the text null", "null"),
                           ("an unknown element", "#{Crp0Nosuch1}"), ("an unknown combo", "#{Crp0DEl0000.Crp0Nosuch1}"), ("a wildcard", "#{Crp0DEl0000.*}"),
                           ("a comparison", "1 > 2"), ("a constant", "C{Crp0Cnst001}"), ("an exponent", "2 ^ 3")):
            add("create with " + what, "POST", {"expression": text}, by="java")
        for public in ("rw------", "--------", "r-------"):
            add(f"create with public access {public}", "POST", {"sharing": {"public": public, "users": {A: {"id": A, "access": "rw------"}}}})
            add(f"replace, public access {public}", "PUT", {"sharing": {"public": public}})
        add("create with sharing without public access", "POST", {"sharing": {"users": {A: {"id": A, "access": "rw------"}}}})

    def build_programs(self):
        """Java writes all attributes of a program anew with each update, and counts its versions."""
        columns = ["uid", "code", "trackedentityattributeid", "displayinlist", "mandatory", "sort_order", "allowfuturedate", "renderoptionsasradio",
                   "rendertype", "searchable", "created", "lastupdated", "lastupdatedby"]
        key, teas = "programTrackedEntityAttributes", ("Crp0TEA0000", "Crp0TEA0010", "Crp0TEA0001")  # the last one is private
        tracker = {"programType": "WITH_REGISTRATION", "trackedEntityType": {"id": "Crp0TETy001"}}
        def add(name, method, body=None, given=None, ids=True, **more):
            n = self.uid()[-3:]
            def attribute(a):
                i, v = (a, {}) if isinstance(a, int) else a
                one = {"id": f"CrpWrPa{'abc'[i]}{n}", "trackedEntityAttribute": {"id": teas[i]}} | v
                return {k: x for k, x in one.items() if x != "-"}
            made = lambda v: [attribute(a) for a in v] if isinstance(v, list) else v
            fill = lambda v: v | {key: made(v[key])} if isinstance(v, dict) and key in v else v
            if isinstance(body, list):
                body = [o | {"value": made(o["value"])} if o["path"] == "/" + key and "value" in o else o for o in body]
            shown = ", ".join(f"'{c}', {c}" for c in (columns if ids else columns[1:]))
            self.add(name, method, fill(body), fill(given), **{"inverse": [],
                "members table": ["program_attributes", "programid", f"jsonb_build_object({shown})", "sort_order"]} | more)
        of = lambda *a: tracker | {key: list(a)}
        few = of((0, {"mandatory": True, "displayInList": True}), (1, {"searchable": True, "renderType": {"MOBILE": {"type": "DEFAULT"}}}))
        add("create with attributes", "POST", few)
        add("create with attributes, other values", "POST", self.others | few)
        add("create with attributes in another order", "POST", of((1, {"sortOrder": 7}), (0, {"sortOrder": 3})))
        add("create with a full attribute", "POST", of((0, {"code": f"A {self.uid()}", "mandatory": False, "displayInList": False, "searchable": False,
            "allowFutureDate": True, "renderOptionsAsRadio": True, "renderType": {"DESKTOP": {"type": "VALUE"}}, "sortOrder": 1,
            "created": "2020-01-02T03:04:05.678", "lastUpdated": "2020-01-02T03:04:05.678", "access": {"read": True}, "displayName": "x", "name": "y",
            "valueType": "TEXT", "displayShortName": "z", "program": {"id": self.uid()}, "attributeValues": [], "translations": [],
            "sharing": {"users": {}, "userGroups": {}}})))
        add("create with nulls in an attribute", "POST", of((0, {f: None for f in ("mandatory", "searchable", "code", "allowFutureDate",
            "renderOptionsAsRadio", "renderType", "sortOrder")})))
        without = of((0, {"id": "-"}), (1, {"id": "-"}))
        add("create with attributes without ids", "POST", without, ids=False, **{"random ids": True})
        for what, v in (("an unknown attribute", {"trackedEntityAttribute": {"id": "Crp0Nosuch1"}}), ("no attribute", {"trackedEntityAttribute": "-"}),
                        ("a text for a flag", {"mandatory": "x"}), ("the list flag null", {"displayInList": None}), ("another program", {"program": {"id": "Crp0Prog011"}})):
            add(f"create with an attribute with {what}", "POST", of((0, v)), by="java")
        add("create with an attribute twice", "POST", of(0, (1, {"trackedEntityAttribute": {"id": teas[0]}})), by="java")
        add("create with attributes null", "POST", {key: None}, by="java")
        add("create with a private attribute of it", "POST", of(2))
        add("create with a private attribute of it as corpuseditor", "POST", of(2), user="corpuseditor", by="java")
        add("replace, the same attributes", "PUT", few, few, warm=True)
        add("replace, attributes without ids", "PUT", without, few, ids=False, **{"random ids": True})
        add("replace, a changed attribute", "PUT", of((0, {"searchable": True}), 1), few, warm=True)
        add("replace, another order", "PUT", of(1, 0), few, warm=True)
        add("replace, other attributes", "PUT", of(1, 2), few, warm=True)
        add("replace, no attributes", "PUT", tracker, few, warm=True)
        add("replace, first attributes", "PUT", few, tracker, warm=True)
        add("replace, a style, with attributes", "PUT", few | {"style": {"color": "#000"}}, few | {"style": {"color": "#fff"}})
        name = lambda: [put("name", f"Patched {self.uid()}")]
        add("patch something else, with attributes", "PATCH", name(), few, warm=True)
        add("patch nothing, with attributes", "PATCH", [], few)
        add("patch something else, other values and attributes", "PATCH", name(), self.others | few)
        add("patch nothing, an attribute with nulls", "PATCH", [], of((0, {"searchable": None, "renderOptionsAsRadio": None})))
        add("patch the attributes", "PATCH", [put(key, [2])], few, warm=True)
        add("patch: remove the attributes", "PATCH", [{"op": "remove", "path": "/" + key}], few)
        add("set the sharing, with attributes", "PUT", {"public": "r-r-----"}, few, sub="/sharing")
        add("set the translations, with attributes", "PUT", {"translations": TRANSLATIONS}, few, sub="/translations")
        add("access control, with attributes", "POST", {"object": {"publicAccess": "r-rw----"}}, few, path=f"/api/sharing?type=program&id={self.uid()}")
        # references
        refs = {"relatedProgram": {"id": "Crp0Prog010"}}
        add("create with a related program", "POST", tracker | refs)
        add("create an event program with a related program", "POST", refs, by="java")
        add("create with itself as related program", "POST", tracker | {"relatedProgram": {"id": self.uid()}}, by="java")
        add("replace, a related program", "PUT", tracker | refs, tracker, warm=True)
        add("replace, with itself as related program", "PUT", tracker | {"relatedProgram": {"id": self.uid()}}, tracker, by="java")
        both = {"categoryCombo": {"id": "Crp0CCmb001"}, "enrollmentCategoryCombo": {"id": "Crp0CCmb002"}}
        add("replace, other combos", "PUT", both, warm=True)
        add("replace, no combos", "PUT", {}, both, warm=True)
        add("patch the combo", "PATCH", [put("categoryCombo", both["categoryCombo"])], warm=True)
        add("replace, to a tracker program", "PUT", tracker, warm=True)
        add("replace, to an event program", "PUT", {}, tracker, warm=True)
        styled = tracker | refs | both | {"dataEntryForm": {"id": "Crp0DEFm001"}, "style": {"color": "#fff"}, "expiryPeriodType": "Monthly"}
        for warm in ({}, {"warm": True}):
            known = ", known to Java" if warm else ""
            add("replace, a style and every reference" + known, "PUT", tracker, styled, **warm)
            add("replace, a style and no reference" + known, "PUT", styled | {"style": {"color": "#000"}}, styled, **warm)
            add("replace, a style and first references" + known, "PUT", styled, {"style": {"color": "#000"}}, **warm)
            add("replace, a style and other references" + known, "PUT", styled | {"relatedProgram": {"id": "Crp0Prog011"}, "categoryCombo": {"id": "Crp0CCmb002"}}, styled, **warm)
            add("patch a style and the references" + known, "PATCH", [put("categoryCombo", {"id": "Crp0CCmb002"}), {"op": "remove", "path": "/relatedProgram"},
                put("style", {"color": "#000"})], styled, **warm)
        add("set the sharing, with every reference", "PUT", {"public": "r-r-----"}, styled, sub="/sharing")
        add("set the translations, with every reference", "PUT", {"translations": TRANSLATIONS}, styled, sub="/translations")
        for given, new in ((0, 0), (4, 4), (4, 2), (4, 7), (4, "-")):
            add(f"replace version {given} with {new}", "PUT", {"version": new}, {"version": given})
        add("patch the version", "PATCH", [put("version", 9)], {"version": 4})
        # user roles
        roles = lambda *uids: {"userRoles": [{"id": u} for u in uids]}
        table = {"members table": ["program_userroles", "programid", "userroleid"]}
        add("create with user roles", "POST", roles("Crp0Role001", "Crp0Role002"), **table)
        add("replace the user roles", "PUT", roles("Crp0Role002", "Crp0Role003"), roles("Crp0Role001", "Crp0Role002"), warm=True, **table)
        add("patch the user roles", "PATCH", [put("userRoles", roles("Crp0Role003")["userRoles"])], roles("Crp0Role001"), warm=True, **table)
        add("items: add a user role", "POST", None, roles("Crp0Role001"), sub="/userRoles/Crp0Role002", warm=True, **table)
        # what stays with Java
        mapping = {"categoryMappings": [{"id": "CrpWrMapp01", "categoryId": "Crp0Categ01", "mappingName": "m", "optionMappings": []}]}
        add("create with category mappings", "POST", mapping, by="java")
        add("patch, with category mappings", "PATCH", name(), mapping, by="java")
        add("create with stages", "POST", {"programStages": [{"id": "Crp0Nosuch1"}]}, by="java")
        add("create with notification templates", "POST", {"notificationTemplates": [{"id": "Crp0Nosuch1"}]}, by="java")
        add("version, which is not a collection", "POST", None, sub="/version", by="java")
        # its stages; the one of an event program gets its sharing
        def with_stages(name, method, body=None, given=None, count=1, **more):
            uids = [f"CrpWrPt{i}{self.uid()[-3:]}" for i in "vw"[:count]]
            keeps = more.pop("keeps", True)
            if method == "PUT" and "sub" not in more and keeps:
                body = (body or {}) | {"programStages": [{"id": u} for u in uids]}
            stage = more.pop("stage", {})
            more["after"] = [["/api/programStages", {"id": u, "name": f"Stage {u}", "program": {"id": self.uid()}, "sortOrder": i + 1,
                                                     "programStageDataElements": [{"id": f"CrpWrPe{'vw'[i]}{self.uid()[-3:]}", "dataElement": {"id": "Crp0DEl0000"}}]} | stage]
                             for i, u in enumerate(uids)]
            more["others"] = [{"type": "programStages", "table": "programstage", "uid": u,
                               "sets": ["programStageDataElements"]} for u in uids]
            add(name, method, body, given, **{"audited": "UPDATE"} | more)
        shared = {"sharing": {"public": "rwrw----", "users": {A: {"id": A, "access": "r-r-----"}}}}
        with_stages("replace with the same, with a stage", "PUT")
        with_stages("replace with the same, with a stage known to Java", "PUT", warm=True)
        with_stages("replace the sharing, with a stage", "PUT", shared, warm=True)
        with_stages("replace the sharing, with a full stage", "PUT", shared, stage={"style": {"color": "#fff"}, "periodType": "Monthly"}, warm=True)
        with_stages("replace as another user, with a stage", "PUT", shared, user="corpussuper")
        with_stages("replace with the same, with the stage of somebody else", "PUT", **{"given by": "corpussuper"})
        # without it, Java takes the stage out of the program, and then cannot delete it any more
        add("replace, with an unknown stage", "PUT", {"programStages": [{"id": "Crp0Nosuch1"}]}, by="java")
        with_stages("patch something else, with a stage", "PATCH", name(), warm=True)
        with_stages("patch something else, with a stage, as another user", "PATCH", name(), user="corpussuper")
        with_stages("patch the sharing, with a stage", "PATCH", [put("sharing", shared["sharing"])], warm=True)
        with_stages("set the sharing, with a stage", "PUT", {"public": "r-r-----"}, sub="/sharing", warm=True)
        with_stages("set the translations, with a stage", "PUT", {"translations": TRANSLATIONS}, sub="/translations", warm=True)
        with_stages("access control, with a stage", "POST", {"object": {"publicAccess": "r-rw----"}}, path=f"/api/sharing?type=program&id={self.uid()}", warm=True)
        with_stages("access control, with a stage, as another user", "POST", {"object": {"publicAccess": "r-rw----"}}, path=f"/api/sharing?type=program&id={self.uid()}", user="corpussuper")
        # whoever shuts themselves out may not save the stage either
        editable, closed = {"sharing": {"public": "rw------"}}, {"sharing": {"public": "r-------"}}
        without = {p: "-" for p in self.editor_without}
        with_stages("replace as corpuseditor, with a stage", "PUT", without | editable, without | editable, user="corpuseditor")
        with_stages("replace the sharing as corpuseditor, shut out of the stage", "PUT", without | closed, without | editable, user="corpuseditor", by="java", audited=None)
        with_stages("patch the sharing as corpuseditor, shut out of the stage", "PATCH", [put("sharing", closed["sharing"])], without | editable, user="corpuseditor", by="java", audited=None)
        with_stages("set the sharing as corpuseditor, with a stage", "PUT", {"public": "rw------"}, without | editable, sub="/sharing", user="corpuseditor")
        with_stages("replace with the same, with two stages of an event program", "PUT", count=2, by="java")
        with_stages("replace the sharing, with two stages", "PUT", tracker | shared, tracker, count=2, warm=True)
        with_stages("patch something else, with two stages", "PATCH", name(), tracker, count=2, warm=True)
        with_stages("access control, with two stages", "POST", {"object": {"publicAccess": "r-rw----"}}, tracker, count=2, path=f"/api/sharing?type=program&id={self.uid()}", warm=True)
        with_stages("items: a unit, with a stage", "POST", None, sub="/organisationUnits/Crp0OrgU001", warm=True, audited=None)

    def build_program_stages(self):
        """Java writes all data elements of a stage anew with each update."""
        flags = ("allowprovidedelsewhere", "displayinreports", "allowfuturedate", "renderoptionsasradio", "skipsynchronization", "skipanalytics")
        columns = ["uid", "code", "dataelementid", "compulsory", "sort_order", "rendertype", *flags, "created", "lastupdated", "lastupdatedby"]
        key, elements = "programStageDataElements", ("Crp0DEl0000", "Crp0DEl0001", "Crp0DEl0002")
        def add(name, method, body=None, given=None, ids=True, **more):
            n = self.uid()[-3:]
            def element(a):
                i, v = (a, {}) if isinstance(a, int) else a
                one = {"id": f"CrpWrSe{'abc'[i]}{n}", "dataElement": {"id": elements[i]}} | v
                return {k: x for k, x in one.items() if x != "-"}
            made = lambda v: [element(a) for a in v] if isinstance(v, list) else v
            fill = lambda v: v | {key: made(v[key])} if isinstance(v, dict) and key in v else v
            if isinstance(body, list):
                body = [o | {"value": made(o["value"])} if o["path"] == "/" + key and "value" in o else o for o in body]
            shown = ", ".join(f"'{c}', {c}" for c in (columns if ids else columns[1:]))
            self.add(name, method, fill(body), fill(given), **{
                "members table": ["programstagedataelement", "programstageid", f"jsonb_build_object({shown})", "dataelementid"]} | more)
        of = lambda *a: {key: list(a)}
        few = of((0, {"compulsory": True, "sortOrder": 1}), (1, {"displayInReports": True, "sortOrder": 2, "renderType": {"MOBILE": {"type": "DEFAULT"}}}))
        add("create with elements", "POST", few)
        add("create with elements, other values", "POST", self.others | few)
        add("create with a full element", "POST", of((0, {"code": f"E {self.uid()}", "compulsory": False, "allowProvidedElsewhere": True, "displayInReports": True,
            "allowFutureDate": True, "renderOptionsAsRadio": True, "skipSynchronization": True, "skipAnalytics": True, "sortOrder": -3,
            "renderType": {"DESKTOP": {"type": "DROPDOWN"}, "MOBILE": {"type": "ICON"}}, "created": "2020-01-02T03:04:05.678",
            "lastUpdated": "2020-01-02T03:04:05.678", "access": {"read": True}, "displayName": "x", "name": "y", "programStage": {"id": self.uid()},
            "attributeValues": [], "translations": [], "sharing": {"users": {}, "userGroups": {}}})))
        add("create with nulls in an element", "POST", of((0, {f: None for f in ("allowProvidedElsewhere", "displayInReports", "allowFutureDate",
            "renderOptionsAsRadio", "sortOrder", "renderType", "code")})))
        without = of((0, {"id": "-"}), (1, {"id": "-"}))
        add("create with elements without ids", "POST", without, ids=False, **{"random ids": True})
        for what, v in (("an unknown element", {"dataElement": {"id": "Crp0Nosuch1"}}), ("no element", {"dataElement": "-"}), ("a text for a flag", {"displayInReports": "x"}),
                        ("compulsory null", {"compulsory": None}), ("skipAnalytics null", {"skipAnalytics": None}), ("another stage", {"programStage": {"id": "Crp0PStg001"}}),
                        ("an unknown render type", {"renderType": {"MOBILE": {"type": "NOSUCH"}}}), ("a slider", {"renderType": {"MOBILE": {"type": "SLIDER", "min": 1}}})):
            add(f"create with an element with {what}", "POST", of((0, v)), by="java")
        add("create with an element twice", "POST", of(0, (1, {"dataElement": {"id": elements[0]}})), by="java")
        add("create with elements null", "POST", {key: None}, by="java")
        add("create with an element as corpuseditor", "POST", of(0), user="corpuseditor")
        add("create with a private element as corpuseditor", "POST", of(1), user="corpuseditor", by="java")
        add("create with a next schedule date", "POST", few | {"nextScheduleDate": {"id": elements[0]}}, by="java")
        add("create without a program", "POST", {"program": "-"}, by="java")
        add("create with sections", "POST", {"programStageSections": [{"id": "Crp0Nosuch1"}]}, by="java")
        add("create with notification templates", "POST", {"notificationTemplates": [{"id": "Crp0Nosuch1"}]}, by="java")
        add("replace, the same elements", "PUT", few, few, warm=True)
        add("replace, elements without ids", "PUT", without, few, ids=False, **{"random ids": True})
        add("replace, a changed element", "PUT", of((0, {"skipAnalytics": True}), 1), few, warm=True)
        add("replace, other elements", "PUT", of(1, 2), few, warm=True)
        add("replace, no elements", "PUT", {}, few, warm=True)
        add("replace, first elements", "PUT", few, {}, warm=True)
        add("replace, another program", "PUT", {"program": {"id": "Crp0Prog012"}} | few, few, warm=True)
        add("replace, without the program", "PUT", {"program": "-"}, by="java")
        add("replace, a style, with elements", "PUT", few | {"style": {"color": "#000"}}, few | {"style": {"color": "#fff"}})
        add("replace, a style and a program", "PUT", few | {"program": {"id": "Crp0Prog012"}}, few | {"style": {"color": "#fff"}})
        add("replace, a style and a form", "PUT", few, self.others | few)
        add("replace, a style and a form, known to Java", "PUT", few, self.others | few, warm=True)
        name = lambda: [put("name", f"Patched {self.uid()}")]
        add("patch something else, with elements", "PATCH", name(), few, warm=True)
        add("patch nothing, with elements", "PATCH", [], few)
        add("patch something else, other values and elements", "PATCH", name(), self.others | few)
        add("patch nothing, an element with nulls", "PATCH", [], of((0, {"displayInReports": None, "sortOrder": None})))
        add("patch the elements", "PATCH", [put(key, [2])], few, warm=True)
        add("patch: remove the elements", "PATCH", [{"op": "remove", "path": "/" + key}], few)
        add("patch the program", "PATCH", [put("program", {"id": "Crp0Prog012"})], few, warm=True)
        add("patch: remove the program", "PATCH", [{"op": "remove", "path": "/program"}], by="java")
        for flag in ("autoGenerateEvent", "hideDueDate"):
            add(f"patch something else, {flag} null", "PATCH", name(), {flag: None})
            add(f"replace with the same, {flag} null", "PUT", {flag: None}, {flag: None})
        add("set the sharing, with elements", "PUT", {"public": "r-r-----"}, few, sub="/sharing")
        add("set the translations, with elements", "PUT", {"translations": TRANSLATIONS}, few, sub="/translations")
        add("access control, with elements", "POST", {"object": {"publicAccess": "r-rw----"}}, few, path=f"/api/sharing?type=programStage&id={self.uid()}")
        def with_sections(name, method, body=None, given=None, **more):
            uids = [f"CrpWrSt{i}{self.uid()[-3:]}" for i in "vw"]
            keeps = more.pop("keeps", uids)
            keeps = {"programStageSections": [{"id": uids[i] if isinstance(i, int) else i} for i in keeps]} if method == "PUT" and "sub" not in more else {}
            more["after"] = [["/api/programStageSections", {"id": u, "name": f"Section {u}", "programStage": {"id": self.uid()}, "sortOrder": i,
                                                            "dataElements": [{"id": elements[i]}]}] for i, u in enumerate(uids)]
            lists = {"members table": ["programstagesection_dataelements", "programstagesectionid", "dataelementid", "sort_order"]}
            more["others"] = [{"type": "programStageSections", "table": "programstagesection", "uid": u} | lists for u in uids]
            add(name, method, body if keeps == {} else (body or few) | keeps, given or few, **{"audited": "UPDATE"} | more)
        with_sections("replace with the same, with sections", "PUT")
        with_sections("replace with the same, with sections known to Java", "PUT", warm=True)
        with_sections("replace, an element less, with sections", "PUT", of(1), warm=True)
        with_sections("replace, a section less", "PUT", keeps=[1], by="java")
        with_sections("replace, no sections", "PUT", keeps=[], by="java")
        with_sections("patch something else, with sections", "PATCH", name(), warm=True)
        with_sections("patch the elements, with sections", "PATCH", [put(key, [1])], warm=True)
        with_sections("set the sharing, with sections", "PUT", {"public": "r-r-----"}, sub="/sharing")
        with_sections("set the translations, with sections", "PUT", {"translations": TRANSLATIONS}, sub="/translations")

    def build_data_sets(self):
        """Java writes all elements of a data set anew with each update, and counts its versions."""
        key, elements = "dataSetElements", ("Crp0DEl0000", "Crp0DEl0001", "Crp0DEl0002")
        refs = lambda *uids: [{"id": u} for u in uids]
        def add(name, method, body=None, given=None, **more):
            self.add(name, method, body, given, **{
                "members table": ["datasetelement", "datasetid", "jsonb_build_object('element', dataelementid, 'combo', categorycomboid)", "dataelementid"],
                "sets": ["indicators", "sources", key],
                "inverse": [f"dataElements/{e}?fields=id,dataSetElements[dataSet[id]]" for e in elements]} | more)
        def of(*a):
            return {key: [{"dataElement": {"id": elements[e]}} if isinstance(e, int) else
                          {"dataElement": {"id": elements[e[0]]}} | e[1] for e in a]}
        combo = {"categoryCombo": {"id": "Crp0CCmb001"}}
        few = of(0, (1, combo))
        add("create with elements", "POST", few)
        add("create with elements, other values", "POST", self.others | few)
        add("create with elements that name the set", "POST", of((0, {"dataSet": {"id": self.uid()}}), (2, {"categoryCombo": None})))
        for what, v in (("an unknown element", {"dataElement": {"id": "Crp0Nosuch1"}}), ("an unknown combo", {"categoryCombo": {"id": "Crp0Nosuch1"}}),
                        ("another set", {"dataSet": {"id": "Crp0DSet000"}}), ("no element", {"dataElement": None})):
            add(f"create with {what}", "POST", of((0, v)), by="java")
        add("create with an element twice", "POST", of(0, 0), by="java")
        add("create with elements null", "POST", {key: None}, by="java")
        add("create with elements as corpuseditor", "POST", of(0), user="corpuseditor")
        add("create with a private element as corpuseditor", "POST", of(1), user="corpuseditor", by="java")
        add("replace, the same elements", "PUT", few, few, warm=True)
        add("replace, elements that name the set", "PUT", of((0, {"dataSet": {"id": self.uid()}}), (1, combo | {"dataSet": {"id": self.uid()}})), few, warm=True)
        styled = self.others | {"style": {"color": "#fff"}}
        add("replace, a style, known to Java", "PUT", {"style": {"color": "#000"}}, styled, warm=True)
        add("replace, a style and references, known to Java", "PUT", styled | {"categoryCombo": "-", "description": "x"}, styled, warm=True)
        add("replace, a style and no other references", "PUT", {"style": {"color": "#000"}}, {"style": {"color": "#fff"}})
        add("replace, a style, with elements", "PUT", few | {"style": {"color": "#000"}}, few | styled)
        add("replace, a style, with elements known to Java", "PUT", few | {"style": {"color": "#000"}}, few | styled, warm=True)
        add("replace, another combo", "PUT", of((0, combo), 1), few, warm=True)
        add("replace, other elements", "PUT", of(1, 2), few, warm=True)
        add("replace, no elements", "PUT", {}, few, warm=True)
        add("replace, first elements", "PUT", few, {}, warm=True)
        add("replace, elements as another user", "PUT", of(0), few, user="corpussuper")
        name = lambda: [put("name", f"Patched {self.uid()}")]
        add("patch something else, with elements", "PATCH", name(), few, warm=True)
        add("patch something else, with elements, not known to Java", "PATCH", name(), few)
        add("patch nothing, with elements", "PATCH", [], few)
        add("patch the elements", "PATCH", [put(key, of(2)[key])], few, warm=True)
        add("patch: remove the elements", "PATCH", [{"op": "remove", "path": "/" + key}], few)
        add("set the sharing, with elements", "PUT", {"public": "r-r-----"}, few, sub="/sharing")
        add("set the translations, with elements", "PUT", {"translations": TRANSLATIONS}, few, sub="/translations")
        add("access control, with elements", "POST", {"object": {"publicAccess": "r-rw----"}}, few, path=f"/api/sharing?type=dataSet&id={self.uid()}")
        add("items: an indicator, with elements", "POST", None, few, sub="/indicators/Crp0Ind0000")
        add("items: an indicator, with elements known to Java", "POST", None, few, sub="/indicators/Crp0Ind0000", warm=True)
        for given, new in ((0, 0), (4, 4), (4, 2), (4, 7), (4, "-")):
            add(f"replace version {given} with {new}", "PUT", {"version": new}, {"version": given})
        add("patch the version", "PATCH", [put("version", 9)], {"version": 4})
        # the other collections
        units = ("organisationUnits", "datasetsource", "sourceid", ("Crp0OrgU001", "Crp0OrgU002", "Crp0OrgU003"))
        sets = ("legendSets", "datasetlegendsets", "legendsetid", ("Crp0LSet001", "Crp0LSet002"))
        for name, table, element, (a, b, *c) in (units, sets):
            is_list = name == "legendSets"
            def more(name_, method, body=None, given=None, name=name, table=table, element=element, is_list=is_list, **kw):
                side = {} if is_list else {"inverse": [f"{name}/{u}?fields=id,dataSets[id]" for u in units[3]]}
                add(name_, method, body, given, **{"inverse": [], "members table": [table, "datasetid", element] + ["sort_order"] * is_list} | side | kw)
            more(f"create with {name}", "POST", {name: refs(b, a)})
            more(f"replace {name}", "PUT", {name: refs(b)}, {name: refs(a, b)}, warm=True)
            more(f"replace without {name}", "PUT", {}, {name: refs(a, b)}, warm=True)
            more(f"patch {name}", "PATCH", [put(name, refs(b, a))], {name: refs(a)}, warm=True)
            more(f"patch: append to {name}", "PATCH", [{"op": "add", "path": f"/{name}/-", "value": {"id": b}}], {name: refs(a)}, warm=True)
            more(f"items: add to {name}", "POST", None, {name: refs(a)}, sub=f"/{name}/{b}", warm=True)
            more(f"items: take out of {name}", "DELETE", None, {name: refs(a, b)}, sub=f"/{name}/{b}", warm=True)
            more(f"items: replace {name}", "PUT", {"identifiableObjects": refs(b)}, {name: refs(a)}, sub=f"/{name}", warm=True)
        # its sections lose what it no longer has
        def with_sections(name, method, body=None, given=None, sections=None, **more):
            n = self.uid()[-3:]
            uids = [f"CrpWrSc{i}{n}" for i in "vw"]
            sections = sections or ({"dataElements": refs(elements[1], elements[0]), "indicators": refs("Crp0Ind0001", "Crp0Ind0000")}, {})
            more["after"] = [["/api/sections", {"id": u, "name": f"Section {u}", "dataSet": {"id": self.uid()}, "sortOrder": i} | v]
                             for i, (u, v) in enumerate(zip(uids, sections))]
            lists = {"members table": ["sectiondataelements", "sectionid", "dataelementid", "sort_order"]}
            more["others"] = [{"type": "sections", "table": "section", "uid": u} | lists for u in uids]
            add(name, method, body, given or full_set, **{"audited": "UPDATE"} | more)
        full_set = few | {"indicators": refs("Crp0Ind0000", "Crp0Ind0001")}
        with_sections("replace with the same, with sections", "PUT", full_set)
        with_sections("replace with the same, with sections known to Java", "PUT", full_set, warm=True)
        with_sections("replace, an element less, with sections", "PUT", full_set | of(1), warm=True)
        with_sections("replace, an indicator less, with sections", "PUT", full_set | {"indicators": refs("Crp0Ind0001")}, warm=True)
        with_sections("replace, nothing left, with sections", "PUT", {}, warm=True)
        with_sections("replace, nothing left, with sections, as another user", "PUT", {}, user="corpussuper")
        with_sections("replace, other elements, with sections", "PUT", of(2), warm=True)
        with_sections("replace, a style, with sections", "PUT", full_set | {"style": {"color": "#000"}}, full_set | {"style": {"color": "#fff"}})
        with_sections("patch something else, with sections", "PATCH", [put("name", f"Patched {self.uid()}")], warm=True)
        with_sections("patch the elements, with sections", "PATCH", [put(key, of(1)[key])], warm=True)
        with_sections("set the sharing, with sections", "PUT", {"public": "r-r-----"}, sub="/sharing")
        with_sections("set the translations, with sections", "PUT", {"translations": TRANSLATIONS}, sub="/translations")
        with_sections("items: an indicator less, with sections", "DELETE", None, sub="/indicators/Crp0Ind0000", warm=True, audited=None)
        greyed = {"dataElements": refs(elements[0]), "greyedFields": [{"dataElement": {"id": elements[0]}, "categoryOptionCombo": {"id": "Crp0COCm000"}}]}
        with_sections("replace, with a greyed field", "PUT", full_set, sections=(greyed, {}))
        with_sections("replace, without the element of a greyed field", "PUT", of(1), sections=(greyed, {}), warm=True)
        # what stays with Java
        period = {"dataInputPeriods": [{"period": {"id": "202401"}, "openingDate": "2024-01-01T00:00:00.000"}]}
        operand = {"compulsoryDataElementOperands": [{"dataElement": {"id": elements[0]}}]}
        for what, v in (("input periods", period), ("compulsory operands", few | operand)):
            add(f"create with {what}", "POST", v, by="java")
            add(f"patch, with {what}", "PATCH", [put("name", f"Patched {self.uid()}")], v, by="java")
        workflow = {"workflow": {"id": "Crp0DAWf001"}}
        flows = {"inverse": ["dataApprovalWorkflows/Crp0DAWf001?fields=id,dataSets[id]"], "warm": True}
        add("create with a workflow", "POST", workflow, **flows)
        add("replace, a workflow", "PUT", workflow, **flows)
        add("replace, no workflow", "PUT", {}, workflow, **flows)
        add("version, which is not a collection", "POST", None, sub="/version", by="java")

    def build_relationship_types(self):
        """Java writes both constraints anew with each update."""
        add = self.add
        view = lambda attributes=(), elements=(): {"trackerDataView": {"attributes": list(attributes), "dataElements": list(elements)}}
        entity = lambda uid="Crp0TETy001", **v: {"relationshipEntity": "TRACKED_ENTITY_INSTANCE", "trackedEntityType": {"id": uid}} | v
        enrolment = lambda uid="Crp0Prog010", **v: {"relationshipEntity": "PROGRAM_INSTANCE", "program": {"id": uid}} | v
        event = lambda uid="Crp0PStg001", **v: {"relationshipEntity": "PROGRAM_STAGE_INSTANCE", "programStage": {"id": uid}} | v
        of = lambda c, side="toConstraint": {side: c}
        for name, c in (("an entity with attributes", entity(**view(["Crp0TEA0001", "Crp0TEA0000"]))), ("an entity of a program", entity(program={"id": "Crp0Prog011"})),
                        ("an entity with attributes of its program", entity(program={"id": "Crp0Prog011"}, **view(["Crp0TEA0010", "Crp0TEA0000"]))),
                        ("an enrolment with attributes", enrolment(**view(["Crp0TEA0001"]))), ("an enrolment without registration", enrolment("Crp0Prog001")),
                        ("an event with data elements", event(**view([], ["Crp0DEl0000"]))), ("an event of a program", event(program={"id": "Crp0Prog010"})),
                        ("an event with attributes of its program", event(program={"id": "Crp0Prog010"}, **view(["Crp0TEA0001"]))),
                        ("nulls", entity(program=None, programStage=None, trackerDataView=None)), ("an empty view", entity(trackerDataView={})),
                        ("a private entity type", entity("Crp0TETy002")), ("a view with one list", entity(trackerDataView={"attributes": ["Crp0TEA0000"]}))):
            add(f"create with {name}", "POST", of(c))
            add(f"patch nothing, {name}", "PATCH", [], of(c))
        for name, c in (("no kind", {"trackedEntityType": {"id": "Crp0TETy001"}}), ("an unknown kind", entity(relationshipEntity="NOSUCH")),
                        ("an entity without a type", {"relationshipEntity": "TRACKED_ENTITY_INSTANCE"}), ("an entity with a stage", entity(programStage={"id": "Crp0PStg001"})),
                        ("an entity with other attributes", entity(**view(["Crp0TEA0010"]))), ("an entity with data elements", entity(**view([], ["Crp0DEl0000"]))),
                        ("an unknown entity type", entity("Crp0Nosuch1")), ("an enrolment without a program", {"relationshipEntity": "PROGRAM_INSTANCE"}),
                        ("an enrolment with an entity type", enrolment(trackedEntityType={"id": "Crp0TETy001"})), ("an enrolment with a stage", enrolment(programStage={"id": "Crp0PStg001"})),
                        ("an enrolment with other attributes", enrolment(**view(["Crp0TEA0000"]))), ("an enrolment with data elements", enrolment(**view([], ["Crp0DEl0000"]))),
                        ("an event without a stage", {"relationshipEntity": "PROGRAM_STAGE_INSTANCE"}), ("an event with an entity type", event(trackedEntityType={"id": "Crp0TETy001"})),
                        ("an event with other data elements", event(**view([], ["Crp0DEl0002"]))), ("an event with attributes", event(**view(["Crp0TEA0001"])))):
            add(f"create with {name}", "POST", of(c), by="java")
        add("create with a private entity type as corpuseditor", "POST", of(entity("Crp0TETy002")), user="corpuseditor", by="java")
        add("replace, a constraint", "PUT", of(event(), "fromConstraint"), warm=True)
        add("replace, the same constraints", "PUT", None, None, warm=True)
        add("replace, the constraints exchanged", "PUT", {"fromConstraint": enrolment(), "toConstraint": entity()}, warm=True)
        add("patch the name", "PATCH", [put("name", f"Patched {self.uid()}")], self.others, warm=True)
        add("patch a constraint", "PATCH", [put("toConstraint", entity(**view(["Crp0TEA0001"])))], warm=True)
        add("patch: remove a constraint", "PATCH", [{"op": "remove", "path": "/toConstraint"}], by="java")
        add("set the sharing, other values", "PUT", {"public": "r-------"}, self.others, sub="/sharing")
        add("set the translations, other values", "PUT", {"translations": TRANSLATIONS}, self.others, sub="/translations")

    def build_legend_sets(self):
        """Java writes all legends anew with each update of their set."""
        columns = ["uid", "code", "name", "color", "image", "startvalue", "endvalue", "translations", "created", "lastupdated", "lastupdatedby"]
        def add(name, method, body=None, given=None, ids=True, **more):
            n = self.uid()[-3:]
            legend = lambda i, **v: {k: x for k, x in ({"id": f"CrpWrLg{'abc'[i]}{n}", "name": f"Legend {i}", "startValue": i * 10,
                                                        "endValue": i * 10 + 9.5, "color": f"#00000{i}"} | v).items() if x != "-"}
            made = lambda v: v | {"legends": [legend(l) if isinstance(l, int) else legend(l[0], **l[1]) for l in v["legends"]]} \
                if isinstance(v, dict) and isinstance(v.get("legends"), list) else v
            if isinstance(body, list):
                body = [o | {"value": legend(o["value"]) if isinstance(o["value"], int) else made({"legends": o["value"]})["legends"]}
                        if o["path"].startswith("/legends") and "value" in o else
                        o | {"id": legend(o["id"])["id"]} if "id" in o else o for o in body]
            shown = ", ".join(f"'{c}', {c}" for c in (columns if ids else columns[1:]))
            self.add(name, method, made(body), made(given), sets=["legends"],
                     **{"members table": ["maplegend", "maplegendsetid", f"jsonb_build_object({shown})"]} | more)
        few = {"legends": [0, 1]}
        add("create with legends", "POST", few)
        add("create with a full legend", "POST", {"legends": [(0, {"code": f"L {self.uid()}", "image": "x.png", "translations": TRANSLATIONS,
                                                                "created": "2020-01-02T03:04:05.678", "lastUpdated": "2020-01-02T03:04:05.678",
                                                                "access": {"read": True}, "displayName": "x", "attributeValues": [],
                                                                "sharing": {"users": {}, "userGroups": {}}})]})
        add("create with overlapping legends", "POST", {"legends": [(0, {"endValue": 15}), (1, {"endValue": 3})]})
        add("create with a legend with little", "POST", {"legends": [(0, {"color": "-"})]})
        for what, v in (("no name", {"name": "-"}), ("no end", {"endValue": "-"}), ("a null start", {"startValue": None}), ("a long name", {"name": "x" * 256}),
                        ("a bad id", {"id": "x"}), ("a small start", {"startValue": -3e9}), ("the id of another", {"id": "Crp0Lgnd001"})):
            add(f"create with a legend with {what}", "POST", {"legends": [(0, v)]}, by="java")
        without = {"legends": [(0, {"id": "-"}), (1, {"id": "-"})]}
        add("create with legends without ids", "POST", without, ids=False, **{"random ids": True})
        add("replace, legends without ids", "PUT", without, few, ids=False, **{"random ids": True})
        add("create with legends null", "POST", {"legends": None}, by="java")
        add("create with a legend twice", "POST", {"legends": [0, 0]}, by="java")
        add("replace, the same legends", "PUT", few, few, warm=True)
        add("replace, legends with a creation", "PUT", {"legends": [(0, {"created": "2020-01-02T03:04:05.678"}), 1]}, few)
        add("replace, a changed legend", "PUT", {"legends": [(0, {"name": "Changed", "endValue": 7.25}), 1]}, few, warm=True)
        add("replace, other legends", "PUT", {"legends": [1, 2]}, few, warm=True)
        add("replace, no legends", "PUT", None, few, warm=True)
        add("replace, first legends", "PUT", few, warm=True)
        add("replace as another user, with legends", "PUT", few, few, user="corpussuper")
        add("patch something else, with legends", "PATCH", [put("name", f"Patched {self.uid()}")], few, warm=True)
        add("patch nothing, with legends", "PATCH", [], few)
        add("patch with translated legends", "PATCH", [], {"legends": [(0, {"translations": TRANSLATIONS, "code": f"L {self.uid()}"})]})
        add("patch the legends", "PATCH", [put("legends", [2])], few, warm=True)
        add("patch: append a legend", "PATCH", [{"op": "add", "path": "/legends/-", "value": 2}], few, warm=True)
        add("patch: take a legend out", "PATCH", [{"op": "remove-by-id", "path": "/legends", "id": 0}], few, warm=True)
        add("patch: remove the legends", "PATCH", [{"op": "remove", "path": "/legends"}], few)
        add("set the sharing, with legends", "PUT", {"public": "r-------"}, few, sub="/sharing")
        add("set the translations, with legends", "PUT", {"translations": TRANSLATIONS}, few, sub="/translations")
        add("delete with legends", "DELETE", None, few, by="java")
        everyone = {"sharing": {"public": "rw------", "users": {}, "userGroups": {}}}
        add("replace without the authority to create", "PUT", few | everyone, everyone, user="corpusmanager", by="java")
        # an update does not keep the owner
        open_ = {"public": "r-------", "users": {}, "userGroups": {}}
        for what, v in (("without an owner", open_), ("with an owner", open_ | {"owner": A}), ("empty", {}), ("null", None), ("only an owner", {"owner": A})):
            add(f"replace, the sharing {what}", "PUT", {"sharing": v}, user="corpussuper")
        add("patch: the sharing with an owner", "PATCH", [put("sharing", open_ | {"owner": A})], user="corpussuper")
        add("patch: remove the sharing", "PATCH", [{"op": "remove", "path": "/sharing"}], user="corpussuper")

    def build_categories(self):
        add = self.add
        options = {"categoryOptions": [{"id": "Crp0COpt001"}, {"id": "Crp0COpt000"}]}
        add("create with too many options", "POST",
            {"categoryOptions": [{"id": f"Crp0COpt{i:03d}"} for i in range(51)]}, by="java")
        add("create with combos", "POST", options | {"categoryCombos": [{"id": "Crp0CCmb001"}]})
        # in a combo, whose option combos Java leaves as they are
        def in_combo(name, method, body=None, **more):
            combo = f"CrpWrCCo{self.uid()[-3:]}"
            more["after"] = [["/api/categoryCombos", {"id": combo, "name": combo, "dataDimensionType": "DISAGGREGATION",
                                                     "categories": [{"id": self.uid()}]}]]
            more["others"] = [{"type": "categoryCombos", "table": "categorycombo", "uid": combo,
                               "members table": ["categoryoptioncombo c join categorycombos_optioncombos m using (categoryoptioncomboid)",
                                                 "m.categorycomboid", "c.name"], "id column": "categorycomboid"}]
            add(name, method, body, options, warm=True, **{"audited": "UPDATE", "used": True, "by turns": "categories"} | more)
        in_combo("replace in a combo", "PUT", options | {"description": "new"})
        in_combo("replace in a combo, another option", "PUT", {"categoryOptions": [{"id": "Crp0COpt002"}]})
        in_combo("replace in a combo, no options", "PUT")
        in_combo("patch in a combo", "PATCH", [put("name", f"Patched {self.uid()}")])
        in_combo("set the sharing in a combo", "PUT", {"public": "r-------"}, sub="/sharing")

    def build_category_combos(self):
        """Java makes an option combo for each combination of options."""
        add = self.add
        of = lambda *ids: {"categories": [{"id": f"Crp0Cat000{i}"} for i in ids]}
        one, two = of(1), of(1, 2)
        add("create with three categories", "POST", of(3, 1, 2), warm=True)
        add("create as corpussuper, with categories", "POST", two, user="corpussuper")
        add("create with the option combos given", "POST", two | {"categoryOptionCombos": []})
        add("create with the name default", "POST", two | {"name": "default"}, by="java")
        add("create with the default category", "POST", {"categories": [{"id": "GLevLNI9wkl"}]}, by="java")
        new = lambda n, options: ["/api/categories", {"id": f"CrpWrCCa{n}", "name": f"Category {n}", "shortName": f"Category {n}",
                                                      "dataDimensionType": "DISAGGREGATION", "categoryOptions": [{"id": o} for o in options]}]
        def beside(name, method, options, body, given=None, **more):
            n = self.uid()[-3:]
            own = {"categories": [{"id": "Crp0Cat0001"}, {"id": f"CrpWrCCa{n}"}]}
            add(name, method, (body or {}) | own if isinstance(body, dict) or body is None else body, own if given else None,
                before=[new(n, options)], **more)
        beside("create with a category without options", "POST", (), None, by="java")
        beside("create with an option in two categories", "POST", ("Crp0COpt000", "Crp0COpt001"), None, by="java")
        beside("create with a category in an order of its own", "POST", ("Crp0COpt003", "Crp0COpt001", "Crp0COpt010"), None)
        beside("replace beside a category with one option", "PUT", ("Crp0COpt003",), {"skipTotal": True}, True)
        add("replace, the same categories", "PUT", two | {"name": f"Other {self.uid()}", "skipTotal": True}, two, warm=True)
        add("replace, the first categories", "PUT", two, warm=True)
        add("replace, other order", "PUT", of(2, 1), two, warm=True)
        add("replace, one more", "PUT", of(1, 2, 3), two, warm=True)
        add("replace, one less", "PUT", one, two, warm=True)
        add("replace, no categories", "PUT", None, two, warm=True)
        add("patch something else, with categories", "PATCH", [put("name", f"Patched {self.uid()}")], two, warm=True)
        add("patch nothing, with categories", "PATCH", [], two, user="corpussuper")
        add("patch the first categories", "PATCH", [put("categories", two["categories"])], warm=True)
        add("patch to other categories", "PATCH", [put("categories", of(3)["categories"])], two, warm=True)
        # option combos that differ from what Java would make: it puts them right with the next PUT
        combo = lambda: f"(select categoryoptioncomboid from categorycombos_optioncombos join categorycombo using (categorycomboid) where uid = '{self.uid()}' order by 1 limit 1)"
        add("patch with a renamed option combo", "PATCH", [put("skipTotal", True)], two,
            sql=[f"update categoryoptioncombo set name = 'x' where categoryoptioncomboid = {combo()}"])
        for what, change in (("code", f"code = 'C {self.uid()}'"), ("translation", "translations = '[{\"locale\": \"fr\", \"property\": \"NAME\", \"value\": \"un\"}]'")):
            add(f"replace, other order, an option combo with a {what}", "PUT", of(2, 1), two, by="java",
                sql=[f"update categoryoptioncombo set {change} where categoryoptioncomboid = {combo()}"])
        # data that other categories would make inaccessible
        for column, other in (("categoryoptioncomboid", "attributeoptioncomboid"), ("attributeoptioncomboid", "categoryoptioncomboid")):
            def with_data(name, method, body, **more):
                add(name + f" with data ({column[:9]})", method, body, two, **more, sql=[
                    f"insert into datavalue (dataelementid, periodid, sourceid, {column}, {other}, value, storedby, deleted) select "
                    "(select min(dataelementid) from dataelement), (select min(periodid) from period), "
                    f"(select min(organisationunitid) from organisationunit), {combo()}, "
                    "(select min(categoryoptioncomboid) from categoryoptioncombo where name = 'default'), '1', 'x', false"],
                    **{"sql afterwards": [f"delete from {t} where {column} = {combo()}"
                                                for t in ("datavalue", "datavalueaudit")]})  # a trigger writes the latter
            with_data("patch to other categories", "PATCH", [put("categories", of(3)["categories"])], by="java")
            with_data("patch the order", "PATCH", [put("categories", of(2, 1)["categories"])])
            with_data("replace, other categories", "PUT", of(3), by="java")
            with_data("replace", "PUT", two | {"skipTotal": True})
        # option combos in use: Java keeps the one with a history, and deletes the minimum and maximum
        de, unit = "(select min(dataelementid) from dataelement)", "(select min(organisationunitid) from organisationunit)"
        default = "(select min(categoryoptioncomboid) from categoryoptioncombo where name = 'default')"
        for table, columns, values in (
                ("datavalueaudit", "datavalueauditid, dataelementid, periodid, organisationunitid, categoryoptioncomboid, attributeoptioncomboid, value, created, modifiedby, audittype",
                 lambda: f"nextval('hibernate_sequence'), {de}, (select min(periodid) from period), {unit}, {combo()}, {default}, '1', now(), 'x', 'UPDATE'"),
                ("minmaxdataelement", "minmaxdataelementid, dataelementid, sourceid, categoryoptioncomboid, minimumvalue, maximumvalue, generatedvalue",
                 lambda: f"nextval('hibernate_sequence'), {de}, {unit}, {combo()}, 1, 2, false")):
            add(f"replace, one less, an option combo in {table}", "PUT", one, two, by="java",
                sql=[f"insert into {table} ({columns}) select {values()}"],
                **{"sql afterwards": [f"delete from {table} where categoryoptioncomboid in (select categoryoptioncomboid from "
                                      f"categorycombos_optioncombos join categorycombo using (categorycomboid) where uid = '{self.uid()}')"]})
        add("patch the name to default", "PATCH", [put("name", "default")], two, by="java")
        add("set the sharing, with categories", "PUT", {"public": "r-------"}, two, sub="/sharing")
        add("set the translations, with categories", "PUT", {"translations": TRANSLATIONS}, two, sub="/translations")
        add("replace with a renamed option combo", "PUT", two, two,
            sql=[f"update categoryoptioncombo set name = 'x' where categoryoptioncomboid = {combo()}"])

    def build_options(self):
        """Options in sets, which Java updates with them."""
        def around(name, method, body=None, given=None, positions=(0, 5), audited=True, sets=1, set_values={}, **more):
            n = self.uid()[-3:]
            first, second = f"CrpWrOSx{n}", f"CrpWrOSy{n}"
            point = lambda v: {k: ({"id": {1: first, 2: second}[x]} if k == "optionSet" and isinstance(x, int) else x)
                               for k, x in v.items()} if isinstance(v, dict) else v
            if isinstance(body, list):
                body = [point(o) if o["path"] != "/optionSet" or "value" not in o
                        else o | {"value": {"id": {1: first, 2: second}[o["value"]]}} for o in body]
            new = lambda uid: ["/api/optionSets", {"id": uid, "name": f"Set {uid}", "valueType": "TEXT"} | set_values]
            in_set = [["/api/options", {"id": f"CrpWrOp{'vw'[i]}{n}", "name": f"Other {i}", "code": f"other{i}", "sortOrder": p,
                                       "optionSet": {"id": first}}] for i, p in enumerate(positions)]
            more["before"] = [new(u) for u in (first, second)[:sets]] + in_set
            more["others"] = [{"type": "optionSets", "table": "optionset", "uid": u,
                               "members table": ["optionvalue", "optionsetid", "uid", "sort_order"]} for u in (first, second)[:sets]]
            if audited:
                more["audited"] = "CREATE" if method == "POST" else "UPDATE"
            self.add(name, method, point(body), point(given), warm=True, **more)

        of, in_set = (lambda i, **v: {"optionSet": i} | v), {"optionSet": 1}
        name = lambda: [put("name", f"Patched {self.uid()}")]
        around("create in a set", "POST", in_set)
        around("create in an empty set", "POST", in_set, positions=())
        for p in (-1, 0, 3, 5, 9, None):
            around(f"create in a set at {p}", "POST", of(1, sortOrder=p))
        around("create in a set of a higher version", "POST", in_set, set_values={"version": 41})
        around("create in a set with a description", "POST", in_set, set_values={"description": "about", "code": "-x-"})
        around("create in a set as corpussuper", "POST", in_set, user="corpussuper")
        around("create with the code of another option", "POST", of(1, code="other1"), audited=False, by="java")
        around("create with the name of another option", "POST", of(1, name="Other 0"), audited=False, by="java")
        around("create with the code of an option elsewhere", "POST", of(2, code="other1"), sets=2)
        around("create in a set of several", "POST", in_set, set_values={"valueType": "MULTI_TEXT"}, by="java")
        self.add("create in an unknown set", "POST", {"optionSet": {"id": "Crp0Nosuch1"}}, by="java")
        around("replace in a set", "PUT", of(1, description="new"), in_set)
        around("replace with the same in a set", "PUT", in_set, in_set, audited=False)
        around("replace at another position", "PUT", of(1, sortOrder=8), in_set)
        around("replace, without a position", "PUT", of(1, sortOrder="-"), of(1, sortOrder=3))
        around("replace, into another set", "PUT", of(2), in_set, sets=2)
        around("replace, out of the set", "PUT", {}, in_set)
        around("replace, into a set", "PUT", in_set, {})
        around("replace with the code of another option", "PUT", of(1, code="other0"), in_set, audited=False, by="java")
        around("replace with a style in a set", "PUT", of(1, style={"icon": "i"}), of(1, style={"color": "#fff"}))
        around("patch in a set", "PATCH", name(), in_set)
        around("patch nothing in a set", "PATCH", [], in_set, audited=False)
        around("patch as corpussuper in a set", "PATCH", name(), in_set, user="corpussuper")
        around("patch the position", "PATCH", [put("sortOrder", 8)], in_set)
        around("patch into another set", "PATCH", [put("optionSet", 2)], in_set, sets=2)
        around("patch out of the set", "PATCH", [{"op": "remove", "path": "/optionSet"}], in_set)
        around("patch into a set", "PATCH", [put("optionSet", 1)], {})
        around("patch with a style in a set", "PATCH", name(), of(1, style={"color": "#fff"}))
        around("patch the code to that of another option", "PATCH", [put("code", "other0")], in_set, audited=False, by="java")
        around("set the translations in a set", "PUT", {"translations": TRANSLATIONS}, in_set, sub="/translations")
        around("delete from a set", "DELETE", None, in_set, audited=False, by="java")

    def build_option_sets(self):
        add = self.add
        for given, new in ((0, 0), (4, 4), (4, 2), (4, 7), (4, "-")):
            add(f"replace version {given} with {new}", "PUT", {"version": new}, {"version": given})
        add("patch the version", "PATCH", [put("version", 9)], {"version": 4})
        add("patch to a lower version", "PATCH", [put("version", 1)], {"version": 4})
        add("patch the value type", "PATCH", [put("valueType", "NUMBER")])
        add("create with several options", "POST", {"valueType": "MULTI_TEXT"})
        add("create with options null", "POST", {"options": None}, by="java")

        def with_options(name, method, body=None, positions=(0, 1), **more):
            n = self.uid()[-3:]
            uids = [f"CrpWrOp{'vw'[i]}{n}" for i in range(len(positions))]
            if isinstance(body, dict) and "options" in body:
                body = body | {"options": [{"id": uids[i]} for i in body["options"]]}
            more["after"] = [["/api/options", {"id": u, "name": f"Option {u}", "code": u, "sortOrder": p,
                                               "optionSet": {"id": self.uid()}}] for u, p in zip(uids, positions)]
            more["others"] = [{"type": "options", "table": "optionvalue", "uid": u} for u in uids]
            self.add(name, method, body, warm=True, **{"audited": "UPDATE"} | more)
        with_options("replace, the same options", "PUT", {"options": [0, 1], "description": "x"})
        with_options("replace, without the options", "PUT", {}, by="java")
        with_options("replace, one option taken out", "PUT", {"options": [0]}, by="java")
        with_options("replace, another order", "PUT", {"options": [1, 0]}, by="java")
        with_options("replace, the same options elsewhere", "PUT", {"options": [0, 1]}, positions=(1, 2), by="java")
        with_options("patch, with options", "PATCH", [put("description", "x")])
        with_options("patch nothing, with options", "PATCH", [])
        with_options("patch, with options elsewhere", "PATCH", [put("description", "x")], positions=(1, 4), by="java")
        with_options("patch to several, with options", "PATCH", [put("valueType", "MULTI_TEXT")], by="java")
        with_options("set the sharing, with options", "PUT", {"public": "r-------"}, sub="/sharing")
        with_options("set the translations, with options", "PUT", {"translations": TRANSLATIONS}, sub="/translations")

    def build_data_elements(self):
        add, options = self.add, {"valueType": "TEXT", "aggregationType": "NONE", "optionSet": {"id": "Crp0OSet001"}}
        add("create with an option set", "POST", options | {"commentOptionSet": {"id": "Crp0OSet002"}})
        add("create with an option set of another value type", "POST", options | {"valueType": "NUMBER"}, by="java")
        add("create with several options", "POST", options | {"valueType": "MULTI_TEXT"}, by="java")
        add("create for the tracker", "POST", {"domainType": "TRACKER", "categoryCombo": None})
        for name, value in (("categoryCombo", {"id": "Crp0CCmb001"}), ("aggregationLevels", []), ("fieldMask", None),
                            ("valueTypeOptions", None), ("dataSetElements", [])):
            add(f"create with {name} {json.dumps(value)}", "POST", {name: value})
        for name, value in (("aggregationLevels", [2]), ("fieldMask", "###"), ("categoryCombo", {"id": "Crp0Nosuch1"})):
            add(f"create with {name} {json.dumps(value)}", "POST", {name: value}, by="java")
            if name != "categoryCombo":
                add(f"replace, {name} stored", "PUT", None, {name: value}, by="java")
                add(f"patch the name, {name} stored", "PATCH", [put("name", f"Patched {self.uid()}")], {name: value}, by="java")
                add(f"set the translations, {name} stored", "PUT", {"translations": TRANSLATIONS}, {name: value},
                    sub="/translations", by="java")
        add("replace, another value type", "PUT", {"valueType": "INTEGER"}, by="java")
        add("patch the value type", "PATCH", [put("valueType", "INTEGER")], by="java")
        add("replace with an option set", "PUT", options, options | {"optionSet": "-"}, warm=True)
        add("replace without the option set", "PUT", options | {"optionSet": "-"}, options, warm=True)
        add("replace with another option set", "PUT", options | {"optionSet": {"id": "Crp0OSet002"}}, options, warm=True)
        add("replace without the category combo", "PUT", None, {"categoryCombo": {"id": "Crp0CCmb001"}}, warm=True)
        add("patch the option set", "PATCH", [put("optionSet", {"id": "Crp0OSet002"})], options, warm=True)
        add("patch removes the option set", "PATCH", [{"op": "remove", "path": "/optionSet"}], options, warm=True)
        add("set the sharing, with an option set", "PUT", {"public": "r-------"}, options, sub="/sharing")
        add("set the translations, with an option set", "PUT", {"translations": TRANSLATIONS}, options, sub="/translations")
        # the data set is the same for all
        in_data_set = lambda: {"by turns": True, "sql": [
            "insert into datasetelement (datasetelementid, datasetid, dataelementid) select nextval('hibernate_sequence'), "
            f"(select min(datasetid) from dataset), dataelementid from dataelement where uid = '{self.uid()}'"]}
        add("replace, in a data set", "PUT", {"description": "else"}, **in_data_set())
        add("patch, in a data set", "PATCH", [put("description", "else")], **in_data_set())
        add("set the sharing, in a data set", "PUT", {"public": "r-------"}, sub="/sharing", **in_data_set())

    def build_attributes(self):
        add = self.add
        of = lambda **values: {"attributeValues": [{"value": v, "attribute": {"id": k}} for k, v in values.items()]}
        a = self.attribute
        one, other = of(**{a: "ä \"q\" <b>/\\"}), of(**{a: "other"})
        add("create with an attribute value", "POST", one)
        add("create with an attribute value and more about the attribute", "POST",
            {"attributeValues": [{"attribute": {"id": a, "name": "x"}, "value": "y", "created": "2020-01-01"}]})
        add("create with an empty attribute value", "POST", of(**{a: ""}), by="java")
        add("create with a numeric attribute value", "POST", of(**{a: 7}), by="java")
        add("create with an unknown attribute", "POST", of(Crp0Nosuch1="x"), by="java")
        add("create with an attribute of another type", "POST", of(Crp0Attr003="x"), by="java")
        add("create with a private attribute", "POST", one, user="corpuseditor", by="java")
        add("replace: an attribute value", "PUT", one)
        add("replace: another attribute value", "PUT", other, one)
        add("replace: the same attribute value", "PUT", one, one)
        add("replace: no attribute value", "PUT", None, one)
        add("patch something else, with an attribute value", "PATCH", [put("name", f"Patched {self.uid()}")], one)
        add("patch nothing, with an attribute value", "PATCH", [], one)
        add("patch: an attribute value", "PATCH", [put("attributeValues", other["attributeValues"])], one)
        add("patch: remove the attribute values", "PATCH", [{"op": "remove", "path": "/attributeValues"}], one)
        add("set the sharing, with an attribute value", "PUT", {"public": "r-------"}, one, sub="/sharing",
            by="rust" if "sharing" in self.has else "java")
        add("set the translations, with an attribute value", "PUT", {"translations": TRANSLATIONS}, one,
            sub="/translations")
        deletes = "java" if self.never_deleted else "rust"
        add("delete with an attribute value", "DELETE", None, one, by=deletes)
        add("delete with an attribute value as another user", "DELETE", None, one, user="corpussuper", by=deletes)
        if self.name == "indicatorGroups":
            add("create with several attribute values", "POST",
                of(Crp0Attr093="true", **{a: "text"}, Crp0Attr092="12"))
            add("create with a unique attribute value", "POST", of(Crp0Attr091="only one"))
            add("create with a date", "POST", of(Crp0Attr094="2020-02-03"))
            for uid, value in (("092", "0"), ("092", "01"), ("092", "+1"), ("092", "3000000000"), ("093", "True")):
                add(f"create with {value} for attribute {uid}", "POST", of(**{f"Crp0Attr{uid}": value}), by="java")

    def build_members(self):
        add, (name, _, _, (a, b, c)) = self.add, self.members
        refs = lambda *uids: [{"id": u} for u in uids]
        without = {p: "-" for p in self.editor_without}
        few, all_ = {name: refs(a, b)}, {name: refs(a, b, c)}
        add("create with members", "POST", all_)
        add("create with members in another order", "POST", {name: refs(c, a, b)})
        add("create with named members", "POST", {name: [{"id": a, "name": "x", "displayName": None}]})
        add("create with null for members", "POST", {name: None}, by="java")
        add("create with an unknown member", "POST", {name: refs(a, "Crp0Nosuch1")}, by="java")
        add("create with a member twice", "POST", {name: refs(a, a)}, by="java")
        if not self.random_ids:
            if self.name not in ("userGroups", "programs"):  # Java makes up an id for its message
                add("create with a member without id", "POST", {name: [{"code": "x"}]}, by="java")
        add("replace: a member more", "PUT", all_, few, warm=True)
        add("replace: a member less", "PUT", few, all_, warm=True)
        add("replace: other members", "PUT", {name: refs(c)}, few, warm=True)
        add("replace: no members", "PUT", None, few, warm=True)
        add("replace: the same members", "PUT", few, few, warm=True)
        add("replace: the same members in another order", "PUT", {name: refs(b, a)}, few, warm=True,
            by="java" if self.by_turns else "rust")
        add("patch something else, with members", "PATCH", [put("name", f"Patched {self.uid()}")], few, warm=True)
        add("patch nothing, with members", "PATCH", [], few)
        add("patch the members", "PATCH", [put(name, refs(c, b))], few, warm=True)
        add("patch: remove the members", "PATCH", [{"op": "remove", "path": "/" + name}], few, warm=True,
            **({"by": "java"} if self.name == "predictors" else {}))  # an error 500
        add("patch: append a member", "PATCH", [{"op": "add", "path": f"/{name}/-", "value": {"id": c}}], few, warm=True)
        add("patch: append a member it has", "PATCH", [{"op": "add", "path": f"/{name}/-", "value": {"id": a}}], few, by="java")
        add("patch: take a member out", "PATCH", [{"op": "remove-by-id", "path": "/" + name, "id": a}], few, warm=True,
            by="java" if self.by_turns else "rust")
        add("patch: take out what is not in", "PATCH", [{"op": "remove-by-id", "path": "/" + name, "id": c}], few)
        if "sharing" in self.has:
            add("set the sharing, with members", "PUT", {"public": "r-------"}, few, sub="/sharing", warm=True)
        add("set the translations, with members", "PUT", {"translations": TRANSLATIONS}, few, sub="/translations", warm=True)
        deletes = "java" if self.name == "organisationUnitGroups" or self.never_deleted else "rust"
        add("delete with members", "DELETE", None, few, warm=True, by=deletes)
        add("delete with members as another user", "DELETE", None, few, user="corpussuper", by=deletes)
        add("create as corpuseditor", "POST", without | {name: refs(a)}, user="corpuseditor")
        add("create as corpuseditor with an unreadable member", "POST", without | few, user="corpuseditor",
            by="java" if self.shared_members else "rust")
        add("replace as corpuseditor", "PUT", without | {name: refs(a)}, {"sharing": {"public": "rw------"}}, user="corpuseditor")
        add("patch as corpuseditor, an unreadable member", "PATCH", [put("name", f"Patched {self.uid()}")],
            without | few | {"sharing": {"public": "rw------"}}, user="corpuseditor",
            by="java" if self.shared_members else "rust")
        if self.handler and deletes == "rust":
            self.build_deletions()
        self.build_items()

    def build_deletions(self):
        """Java updates and audits each member of a group that goes."""
        member = {
            "indicators": ("indicator", {"indicatorType": {"id": "Crp0IndT001"}, "numerator": "1", "denominator": "1"},
                           {"legendSets": [{"id": "Crp0LSet002"}, {"id": "Crp0LSet001"}], "style": {"color": "#fff"}, "annualized": True, "decimals": 1}),
            "dataElements": ("dataelement", {"domainType": "AGGREGATE", "valueType": "TEXT", "aggregationType": "NONE"},
                             {"legendSets": [{"id": "Crp0LSet002"}, {"id": "Crp0LSet001"}], "style": {"color": "#fff"},
                              "categoryCombo": {"id": "Crp0CCmb001"}, "commentOptionSet": {"id": "Crp0OSet001"}}),
            "validationRules": ("validationrule", {"operator": "equal_to", "periodType": "Monthly", "leftSide": {"expression": "1"},
                                                   "rightSide": {"expression": "2"}},
                                {"organisationUnitLevels": [1, 2], "importance": "LOW", "instruction": "do"}),
            "predictors": ("predictor", {"output": {"id": "Crp0DEl0000"}, "periodType": "Monthly", "generator": {"expression": "1"},
                                         "sequentialSampleCount": 1, "annualSampleCount": 0, "organisationUnitDescendants": "SELECTED",
                                         "organisationUnitLevels": []},
                           {"organisationUnitLevels": [{"id": "Crp0OULv001"}], "sampleSkipTest": {"expression": "2"},
                            "outputCombo": {"id": "Crp0COCm000"}, "sequentialSkipCount": 1}),
        }
        kind = self.members[0]
        table, values, more_values = member[kind]
        def add(name, values, given=None, **more):
            n = self.uid()[-3:]
            uids = [f"CrpWr{table[0].upper()}{i}{n}x" for i in "vw"]
            before = [[f"/api/{kind}", {"id": u, "name": f"Member {u}", "shortName": f"Member {u}", "code": f"M {u}"} | values] for u in uids]
            others = [{"type": kind, "table": table, "uid": u} for u in uids]
            self.add(name, "DELETE", None, {kind: [{"id": u} for u in uids]} | (given or {}), before=before, others=others, **more)
        open_ = {"sharing": {"public": "rw------", "users": {}, "userGroups": {}}}
        add("delete, members of its own", values)
        add("delete, members of its own, known to Java", values, warm=True)
        add("delete, members with more", values | more_values)
        add("delete, members with more, known to Java", values | more_values, warm=True)
        add("delete, members of its own, as another user", values, user="corpussuper")
        if "sharing" in self.has and self.shared_members:
            add("delete, private members, as corpuseditor", values | {"sharing": {"public": "--------", "users": {}, "userGroups": {}}}, open_,
                user="corpuseditor", by="java")
            add("delete, members open to all, as corpuseditor", values | open_, open_, user="corpuseditor")
        if kind == "dataElements":
            add("delete, a member with an option set", values | {"optionSet": {"id": "Crp0OSet001"}}, by="java")

    def build_items(self):
        add, (name, table, _, (a, b, c)) = self.add, self.members
        refs = lambda *uids: [{"id": u} for u in uids]
        few, all_, sub = {name: refs(a, b)}, {name: refs(a, b, c)}, "/" + name
        # in a list, several additions come in the order of the database, and what follows moves up
        is_list = len(table) == 4
        several = {"by": "java"} if is_list else {}
        moves = {"by": "java"} if self.by_turns else {}
        add("items: add one", "POST", None, few, sub=f"{sub}/{c}", warm=True)
        add("items: add one to none", "POST", None, sub=f"{sub}/{a}", warm=True)
        add("items: add one it has", "POST", None, few, sub=f"{sub}/{a}", warm=True)
        add("items: add one as another user", "POST", None, few, sub=f"{sub}/{c}", user="corpussuper")
        add("items: add an unknown one", "POST", None, few, sub=f"{sub}/Crp0Nosuch1", by="java")
        add("items: add to an unknown object", "POST", None, few, by="java",
            path=f"/api/{self.name}/Crp0Nosuch1/{name}/{c}")
        add("items: add to an unknown property", "POST", None, few, sub=f"/nosuch/{c}", by="java")
        add("items: add to something else", "POST", None, few, sub=f"/name/{c}", by="java")
        add("items: take out the first", "DELETE", None, all_, sub=f"{sub}/{a}", warm=True, **moves)
        add("items: take out the last", "DELETE", None, all_, sub=f"{sub}/{c}", warm=True)
        add("items: take out the only one", "DELETE", None, {name: refs(a)}, sub=f"{sub}/{a}", warm=True)
        add("items: take out one that is not in", "DELETE", None, few, sub=f"{sub}/{c}", warm=True)
        add("items: additions and deletions", "POST", {"additions": refs(c), "deletions": refs(b)}, few, sub=sub, warm=True)
        if self.name not in ("categories", "categoryCombos"):  # whose deletions update the options, and with that their order in the database
            add("items: several additions", "POST", {"additions": refs(c, b)}, {name: refs(a)}, sub=sub, warm=True, **several)
        add("items: additions by the other name", "POST", {"identifiableObjects": refs(c)}, few, sub=sub)
        add("items: nothing", "POST", {}, few, sub=sub)
        add("items: null", "POST", {"additions": None}, few, sub=sub, by="java")
        add("items: added and deleted", "POST", {"additions": refs(b), "deletions": refs(b)}, few, sub=sub)
        add("items: replace", "PUT", {"identifiableObjects": refs(c, a)}, few, sub=sub, warm=True)
        add("items: replace with the same", "PUT", {"identifiableObjects": refs(b, a)}, few, sub=sub, warm=True)
        add("items: replace with none", "PUT", {"identifiableObjects": []}, few, sub=sub, warm=True)
        add("items: delete several", "DELETE", {"identifiableObjects": refs(b, c)}, all_, sub=sub, warm=True)
        add("items: delete additions only", "DELETE", {"additions": refs(b), "deletions": refs(a)}, few, sub=sub)
        add("items: add one as corpusbasic", "POST", None, few | {"sharing": {"public": "r-------"}},
            sub=f"{sub}/{c}", user="corpusbasic", by="java")
        add("items: add one as corpuseditor", "POST", None, {"sharing": {"public": "rw------"}},
            sub=f"{sub}/{a}", user="corpuseditor")
        add("items: add an unreadable one as corpuseditor", "POST", None, {"sharing": {"public": "rw------"}},
            sub=f"{sub}/{b}", user="corpuseditor", by="java" if self.shared_members else "rust")
        add("items: add one with an import parameter", "POST", None, few, by="java",
            path=f"/api/{self.name}/{self.uid()}/{name}/{c}?mergeMode=REPLACE")


TYPES = [
    Type("indicatorTypes", "indicatortype", "CrpWrInt", {"factor": 100, "number": True},
         {"factor": -2147483648, "number": False}, zero=("factor", "number"),
         invalid=(("factor", 2147483648), ("factor", 1.5), ("factor", "7"), ("number", "true"), ("number", 1))),
    Type("indicatorGroups", "indicatorgroup", "CrpWrInG", {"description": "about"}, {"description": "else"},
         handler=True, attribute="Crp0Attr004", has=("sharing", "attributes"), inverse=("indicators", "indicatorGroups"),
         members=("indicators", ["indicatorgroupmembers", "indicatorgroupid", "indicatorid"], "members",
                  ("Crp0Ind0000", "Crp0Ind0001", "Crp0Ind0002"))),
    Type("dataEntryForms", "dataentryform", "CrpWrDEF", {"htmlCode": "<b>a</b>", "style": "COMPACT"},
         {"htmlCode": "<p title=\"é\">\n</p>", "style": "NONE", "format": 2}, zero=("style", "format", "htmlCode"),
         invalid=(("style", "NOSUCH"), ("format", "x")), free=True),
    Type("programIndicators", "programindicator", "CrpWrPrI",
         {"program": {"id": "Crp0Prog001"}, "expression": "V{event_count}", "analyticsType": "EVENT", "aggregationType": "COUNT"},
         {"expression": "#{nosuch", "filter": "V{event_count} > 0", "analyticsType": "ENROLLMENT", "aggregationType": "AVERAGE",
          "decimals": 2, "displayInForm": True, "orgUnitField": "x", "formName": "form", "description": "about",
          "style": {"color": "#fff", "icon": "star"}, "aggregateExportDataElement": "d",
          "aggregateExportCategoryOptionCombo": "a", "aggregateExportAttributeOptionCombo": "b"},
         invalid=[("program", None), ("program", {"id": "Crp0Nosuch1"}), ("analyticsType", None), ("aggregationType", "sum"),
                  ("categoryMappingIds", ["CrpMapping1"]), ("displayInForm", "x"), ("style", "x")],
         zero=("decimals", "displayInForm", "style", "aggregationType", "expression", "filter"), never_deleted=True, attribute="Crp0Attr087",
         has=("sharing", "attributes", "shortName"),
         members=("legendSets", ["programindicatorlegendsets", "programindicatorid", "legendsetid", "sort_order"], "legendSets",
                  ("Crp0LSet001", "Crp0LSet002", "Crp0LSet003"))),
    Type("predictors", "predictor", "CrpWrPre",
         {"output": {"id": "Crp0DEl0000"}, "periodType": "Monthly", "generator": {"expression": "#{Crp0DEl0000}", "description": "Generator"},
          "sequentialSampleCount": 1, "annualSampleCount": 0, "organisationUnitDescendants": "SELECTED", "organisationUnitLevels": []},
         {"output": {"id": "Crp0DEl0001"}, "periodType": "Weekly", "generator": {"expression": "#{nosuch", "missingValueStrategy": "NEVER_SKIP"},
          "sampleSkipTest": {"expression": "1 < 2", "description": "Skip", "slidingWindow": True}, "sequentialSkipCount": 2,
          "sequentialSampleCount": 3, "annualSampleCount": 4, "organisationUnitDescendants": "DESCENDANTS", "description": "about",
          "outputCombo": {"id": "Crp0COCm000"}},
         invalid=[("output", None), ("output", {"id": "Crp0Nosuch1"}), ("generator", None), ("sampleSkipTest", "x"), ("periodType", None),
                  ("sequentialSampleCount", None), ("sequentialSampleCount", "-"), ("annualSampleCount", 11), ("annualSampleCount", -1),
                  ("organisationUnitDescendants", None), ("organisationUnitDescendants", "ALL"), ("outputCombo", {"id": "Crp0Nosuch1"}),
                  ("organisationUnitLevels", "-"), ("organisationUnitLevels", None)],
         zero=("sequentialSkipCount", "sampleSkipTest", "outputCombo", "description"), never_deleted=True, has=("shortName",), shared_members=False,
         members=("organisationUnitLevels", ["predictororgunitlevels", "predictorid", "orgunitlevelid"], "organisationUnitLevels",
                  ("Crp0OULv001", "Crp0OULv002", "Crp0OULv003"))),
    Type("validationRules", "validationrule", "CrpWrVRu",
         {"operator": "equal_to", "periodType": "Monthly", "leftSide": {"expression": "#{Crp0DEl0000}", "description": "Left"},
          "rightSide": {"expression": "10", "description": "Right"}},
         {"operator": "compulsory_pair", "periodType": "Weekly", "importance": "HIGH", "skipFormValidation": True,
          "description": "about", "instruction": "do", "organisationUnitLevels": [3, 1],
          "leftSide": {"expression": "#{nosuch", "description": "L", "slidingWindow": True, "missingValueStrategy": "NEVER_SKIP"},
          "rightSide": {"expression": "1", "missingValueStrategy": "SKIP_IF_ANY_VALUE_MISSING"}},
         invalid=[("operator", None), ("operator", "nosuch"), ("importance", "high"), ("periodType", None), ("periodType", "Nosuch"),
                  ("leftSide", None), ("rightSide", "x"), ("leftSide", {"missingValueStrategy": None}), ("leftSide", {"slidingWindow": "x"}),
                  ("rightSide", {"description": "x" * 256}), ("organisationUnitLevels", ["x"]), ("organisationUnitLevels", None)],
         zero=("importance", "skipFormValidation", "instruction"), never_deleted=True, attribute="Crp0Attr086",
         has=("sharing", "attributes")),
    Type("reports", "report", "CrpWrRep", {"type": "HTML", "designContent": "<b>a</b>", "cacheStrategy": "NO_CACHE",
          "reportParams": {"reportingPeriod": True, "organisationUnit": False}, "relativePeriods": {"thisYear": True, "last3Months": True}},
         {"designContent": "<i>b</i>", "cacheStrategy": "CACHE_1_HOUR", "visualization": {"id": "Crp0Visu001"},
          "reportParams": {"organisationUnit": True}, "relativePeriods": {"last12Months": True, "thisDay": False}},
         zero=("cacheStrategy", "designContent", "reportParams", "relativePeriods"), has=("sharing",),
         invalid=(("type", "NOSUCH"), ("type", "JASPER_JDBC"), ("type", "-"), ("visualization", {"id": "Crp0Nosuch1"}),
                  ("relativePeriods", {"nosuch": True}), ("reportParams", {"parentOrganisationUnit": True}))),
    Type("organisationUnits", "organisationunit", "CrpWrOrU",
         {"openingDate": "2020-01-02T00:00:00.000", "parent": {"id": "Crp0OrgU003"}},
         {"openingDate": "2019-12-31", "closedDate": "2024-02-29T00:00:00.000", "description": "about", "comment": "else", "url": "http://x/y",
          "contactPerson": "someone", "address": "here", "email": "a.b@example.org", "phoneNumber": "not one"},
         invalid=(("openingDate", None), ("openingDate", "2020"), ("closedDate", "2019-01-01"), ("parent", {"id": "Crp0Nosuch1"}), ("url", "x/y"),
                  ("email", "a@b"), ("email", "a@example.nosuch"), ("geometry", {"type": "Point", "coordinates": [1, 2]})),
         zero=("closedDate", "email"), never_deleted=True, attribute="Crp0Attr085", has=("attributes", "shortName")),
    Type("programRuleActions", "programruleaction", "CrpWrPRA",
         {"programRule": {"id": "Crp0PRul002"}, "programRuleActionType": "SHOWWARNING", "content": "Careful"},
         {"programRuleActionType": "HIDEFIELD", "dataElement": {"id": "Crp0DEl0000"}, "data": "1 + 1", "location": "feedback", "priority": 2,
          "programRuleActionEvaluationTime": "ON_COMPLETE", "programRuleActionEvaluationEnvironments": ["WEB"], "legendSet": {"id": "Crp0LSet001"}},
         zero=("content", "programRuleActionEvaluationTime", "programRuleActionEvaluationEnvironments"), boxed=("programRuleActionEvaluationTime", "programRuleActionEvaluationEnvironments"),
         invalid=(("programRule", None), ("programRule", {"id": "Crp0Nosuch1"}), ("programRuleActionType", None), ("programRuleActionType", "NOSUCH"),
                  ("programRuleActionType", "HIDEFIELD"), ("programRuleActionType", "HIDESECTION"), ("programRuleActionType", "SENDMESSAGE"),
                  ("programRuleActionEvaluationEnvironments", ["web"]), ("programRuleActionEvaluationTime", "NEVER"), ("dataElement", {"id": "Crp0Nosuch1"}))),
    Type("programRules", "programrule", "CrpWrPRu",
         {"program": {"id": "Crp0Prog010"}, "condition": "true", "programRuleActions": []},
         {"condition": "#{nosuch", "description": "about", "priority": 3, "programStage": {"id": "Crp0PStg001"}},
         zero=("condition", "programRuleActions"), boxed=("programRuleActions",), never_deleted=True,
         invalid=(("program", None), ("program", {"id": "Crp0Nosuch1"}), ("programStage", {"id": "Crp0Nosuch1"}), ("name", "corpus RULE 1"),
                  ("priority", "x"), ("description", "x" * 256), ("programRuleActions", [{"id": "Crp0Nosuch1"}]))),
    Type("sections", "section", "CrpWrSec", {"dataSet": {"id": "Crp0DSet010"}, "sortOrder": 7},
         {"description": "about", "sortOrder": 3, "showRowTotals": True, "showColumnTotals": True, "disableDataElementAutoGroup": True,
          "displayOptions": '{"b":1,  "a":[2]}', "indicators": [{"id": "Crp0Ind0000"}]},
         zero=("sortOrder", "showRowTotals", "displayOptions", "description"), has=("attributes",),
         invalid=(("dataSet", None), ("dataSet", {"id": "Crp0Nosuch1"}), ("sortOrder", "x"), ("displayOptions", "x"), ("name", "Corpus section 1"),
                  ("indicators", [{"id": "Crp0Nosuch1"}]), ("greyedFields", [{"dataElement": {"id": "Crp0DEl0000"}}])),
         members=("dataElements", ["(select sectionid, dataelementid as e, sort_order from sectiondataelements union all select sectionid, indicatorid, sort_order + 1000 from sectionindicators) m", "sectionid", "e", "sort_order"], "dataElements",
                  ("Crp0DEl0000", "Crp0DEl0001", "Crp0DEl0002"))),
    Type("dataApprovalLevels", "dataapprovallevel", "CrpWrDAL", {"orgUnitLevel": 3}, {"orgUnitLevel": 4, "level": 5},
         zero=("level",), invalid=(("level", "x"),), has=("sharing",)),
    Type("dashboards", "dashboard", "CrpWrDsh", {"description": "about"}, {"description": "else", "restrictFilters": True, "allowedFilters": ["ou"]},
         zero=("description", "restrictFilters", "allowedFilters"), boxed=("allowedFilters",), invalid=(("restrictFilters", "x"), ("allowedFilters", [None])),
         free=True, has=("sharing",)),
    Type("userRoles", "userrole", "CrpWrURo", {"authorities": ["F_METADATA_IMPORT"]},
         {"description": "about", "authorities": ["F_CONSTANT_DELETE", "M_z"], "restrictions": ["F_x"]},
         zero=("description", "authorities", "restrictions"), boxed=("authorities", "restrictions"),
         invalid=(("description", "x"), ("description", "x" * 256), ("name", "Superuser"), ("authorities", ["x" * 256])), has=("sharing",)),
    Type("userGroups", "usergroup", "CrpWrUGr", {"description": "about"}, {"description": "else"}, zero=("description",),
         invalid=(("description", "x"), ("users", [{"id": "Crp0User001"}]), ("users", [{"id": "Crp0Nosuch1"}])),
         never_deleted=True, id_column="usergroupid", has=("sharing", "attributes"), inverse=("userGroups", "managedByGroups"),
         members=("managedGroups", ["usergroupmanaged", "managedbygroupid", "managedgroupid"], "managedGroups",
                  ("Crp0Grp0001", "Crp0Grp0003", "Crp0Grp0002"))),
    Type("validationNotificationTemplates", "validationnotificationtemplate", "CrpWrVNT", {"messageTemplate": "M V{rule_name}"},
         {"subjectTemplate": "S", "notifyUsersInHierarchyOnly": True, "sendStrategy": "SINGLE_NOTIFICATION", "recipientUserGroups": [{"id": "Crp0Grp0001"}]},
         zero=("subjectTemplate", "notifyUsersInHierarchyOnly", "sendStrategy"), boxed=("sendStrategy",), free=True,
         invalid=(("messageTemplate", "x" * 1001), ("subjectTemplate", "x" * 101), ("sendStrategy", "NOSUCH"),
                  ("recipientUserGroups", [{"id": "Crp0Nosuch1"}])),
         members=("validationRules", ["(select validationnotificationtemplateid, validationruleid as e from validationnotificationtemplatevalidationrules union all select validationnotificationtemplateid, usergroupid from validationnotificationtemplate_recipientusergroups) m", "validationnotificationtemplateid", "e"],
                  "validationRules", ("Crp0VRul001", "Crp0VRul004", "Crp0VRul002"))),
    Type("trackedEntityTypes", "trackedentitytype", "CrpWrTET", {},
         {"description": "about", "formName": "form", "trackedEntityTypesLabel": "many", "featureType": "POINT", "minAttributesRequiredToSearch": 3,
          "maxTeiCountToReturn": 4, "allowAuditLog": True, "enableChangeLog": True, "style": {"color": "#fff"}},
         zero=("minAttributesRequiredToSearch", "maxTeiCountToReturn", "featureType", "trackedEntityTypesLabel", "style", "allowAuditLog"),
         free=True, has=("sharing", "attributes", "shortName"),
         invalid=(("featureType", "NOSUCH"), ("trackedEntityTypesLabel", "x"), ("minAttributesRequiredToSearch", "x"), ("name", "Corpus entity type 1"),
                  ("shortName", "x" * 51))),
    Type("dataSetNotificationTemplates", "datasetnotificationtemplate", "CrpWrDSN", {"messageTemplate": "M"},
         {"subjectTemplate": "S", "relativeScheduledDays": 2, "dataSetNotificationTrigger": "SCHEDULED_DAYS", "notificationRecipient": "USER_GROUP",
          "recipientUserGroup": {"id": "Crp0Grp0001"}, "sendStrategy": "COLLECTIVE_SUMMARY", "notifyUsersInHierarchyOnly": True,
          "notifyParentOrganisationUnitOnly": False, "deliveryChannels": ["SMS", "EMAIL", "HTTP"]},
         zero=("relativeScheduledDays", "sendStrategy", "deliveryChannels", "notifyUsersInHierarchyOnly", "recipientUserGroup"),
         boxed=("deliveryChannels",), free=True, invalid=(("messageTemplate", None), ("subjectTemplate", "x" * 101), ("sendStrategy", "NOSUCH"), ("deliveryChannels", ["NOSUCH"]),
                  ("recipientUserGroup", {"id": "Crp0Nosuch1"})),
         members=("dataSets", ["(select datasetnotificationtemplateid, datasetid::text as e from datasetnotification_datasets union all select datasetnotificationtemplateid, deliverychannel from datasetnotificationtemplate_deliverychannel) m", "datasetnotificationtemplateid", "e"],
                  "dataSets", ("Crp0DSet000", "Crp0DSet002", "Crp0DSet001"))),
    Type("relationshipTypes", "relationshiptype", "CrpWrRTy",
         {"fromToName": "parent of", "fromConstraint": {"relationshipEntity": "TRACKED_ENTITY_INSTANCE", "trackedEntityType": {"id": "Crp0TETy001"}},
          "toConstraint": {"relationshipEntity": "PROGRAM_INSTANCE", "program": {"id": "Crp0Prog010"}}},
         {"description": "about", "toFromName": "child of", "bidirectional": True, "referral": True,
          "toConstraint": {"relationshipEntity": "PROGRAM_STAGE_INSTANCE", "programStage": {"id": "Crp0PStg001"},
                           "trackerDataView": {"attributes": [], "dataElements": ["Crp0DEl0001", "Crp0DEl0000"]}}},
         zero=("description", "toFromName", "bidirectional", "referral"), never_deleted=True, has=("sharing", "attributes"),
         invalid=(("fromToName", None), ("fromToName", "x" * 256), ("name", "Corpus relationship type 1"), ("fromConstraint", None), ("toConstraint", {}))),
    Type("programSections", "programsection", "CrpWrPSc", {"program": {"id": "Crp0Prog010"}, "sortOrder": 7},
         {"description": "about", "sortOrder": 3, "formName": "form", "renderType": {"MOBILE": {"type": "MATRIX"}, "DESKTOP": {"type": "LISTING"}},
          "style": {"color": "#fff"}},
         free=True, zero=("renderType", "style", "formName"),
         invalid=(("program", {"id": "Crp0Nosuch1"}), ("sortOrder", None), ("renderType", {"TV": {"type": "LISTING"}})),
         members=("trackedEntityAttributes", ["programsection_attributes", "programsectionid", "trackedentityattributeid", "sort_order"],
                  "trackedEntityAttributes", ("Crp0TEA0000", "Crp0TEA0001", "Crp0TEA0010"))),
    Type("trackedEntityAttributes", "trackedentityattribute", "CrpWrTEA", {"valueType": "TEXT", "aggregationType": "NONE"},
         {"valueType": "NUMBER", "aggregationType": "AVERAGE", "description": "about", "formName": "form", "style": {"color": "#fff"}, "unique": True,
          "inherit": True, "orgunitScope": True, "displayInListNoProgram": True, "sortOrderInListNoProgram": 2, "minCharactersToSearch": 3,
          "preferredSearchOperator": "EQ", "blockedSearchOperators": ["SW", "LIKE"], "trigramIndexable": True, "skipAnalytics": True,
          "pattern": "x", "expression": "y"},
         zero=("blockedSearchOperators", "preferredSearchOperator", "unique", "minCharactersToSearch", "style", "pattern", "trigramIndexable"),
         boxed=("blockedSearchOperators", "unique", "trigramIndexable"), never_deleted=True, has=("sharing", "attributes", "shortName"),
         invalid=(("valueType", None), ("valueType", "NOSUCH"), ("aggregationType", None), ("generated", True), ("fieldMask", "XXX"), ("blockedSearchOperators", ["EQ"]),
                  ("preferredSearchOperator", "NE"), ("optionSet", {"id": "Crp0Nosuch1"}), ("name", "Corpus tea 0"), ("description", "x")),
         members=("legendSets", ["trackedentityattributelegendsets", "trackedentityattributeid", "legendsetid", "sort_order"], "legendSets",
                  ("Crp0LSet001", "Crp0LSet002", "Crp0LSet003"))),
    Type("programStageSections", "programstagesection", "CrpWrPSS", {"programStage": {"id": "Crp0PStg001"}, "sortOrder": 7},
         {"description": "about", "sortOrder": 3, "formName": "form", "renderType": {"MOBILE": {"type": "MATRIX"}, "DESKTOP": {"type": "LISTING"}},
          "programIndicators": [{"id": "Crp0PInd001"}], "style": {"color": "#fff"}},
         zero=("renderType", "style", "formName"), never_deleted=True,
         invalid=(("programStage", {"id": "Crp0Nosuch1"}), ("sortOrder", None), ("sortOrder", "x"), ("renderType", {"TV": {"type": "LISTING"}}),
                  ("renderType", {}), ("renderType", {"MOBILE": {"type": "NOSUCH"}}), ("programIndicators", [{"id": "Crp0Nosuch1"}])),
         members=("dataElements", ["(select programstagesectionid, dataelementid as e, sort_order from programstagesection_dataelements union all select programstagesectionid, programindicatorid, sort_order + 1000 from programstagesection_programindicators) m", "programstagesectionid", "e", "sort_order"], "dataElements",
                  ("Crp0DEl0000", "Crp0DEl0001", "Crp0DEl0002"))),
    Type("programRuleVariables", "programrulevariable", "CrpWrPRV",
         {"program": {"id": "Crp0Prog010"}, "programRuleVariableSourceType": "DATAELEMENT_CURRENT_EVENT", "dataElement": {"id": "Crp0DEl0000"}},
         {"programRuleVariableSourceType": "CALCULATED_VALUE", "dataElement": None, "valueType": "NUMBER", "useCodeForOptionSet": True},
         zero=("useCodeForOptionSet", "valueType"), boxed=("valueType",),
         invalid=(("programRuleVariableSourceType", "NOSUCH"), ("programRuleVariableSourceType", None), ("program", None),
                  ("program", {"id": "Crp0Nosuch1"}), ("dataElement", None), ("dataElement", {"id": "Crp0Nosuch1"}),
                  ("name", "this or that"), ("name", "corpus_var_1"), ("useCodeForOptionSet", "x"))),
    Type("dataApprovalWorkflows", "dataapprovalworkflow", "CrpWrDAW",
         {"periodType": "Monthly", "categoryCombo": {"id": "Crp0CCmb001"}}, {"periodType": "Weekly", "categoryCombo": {"id": "Crp0CCmb002"}},
         invalid=(("periodType", None), ("periodType", "Nosuch"), ("categoryCombo", {"id": "Crp0Nosuch1"})),
         never_deleted=True, has=("sharing",), id_column="workflowid",
         members=("dataApprovalLevels", ["dataapprovalworkflowlevels", "workflowid", "dataapprovallevelid"], "levels",
                  ("Crp0DALv001", "Crp0DALv002", "Crp0DALv002"))),
    Type("documents", "document", "CrpWrDoc", {"url": "https://example.org/a?b=1", "external": True},
         {"url": "http://x", "attachment": True, "contentType": "text/html"}, zero=("attachment", "contentType"), boxed=("attachment",),
         has=("sharing", "attributes"),
         invalid=(("url", None), ("url", "ftp://x/y"), ("url", "https://x/ y"), ("url", "https://x/y."), ("url", "https://"), ("external", False),
                  ("external", None), ("external", "x"))),
    Type("sqlViews", "sqlview", "CrpWrSQL", {"sqlQuery": "select 1", "type": "QUERY", "cacheStrategy": "NO_CACHE"},
         {"sqlQuery": "select uid\nfrom constant", "type": "MATERIALIZED_VIEW", "cacheStrategy": "CACHE_1_HOUR", "description": "about"},
         zero=("description",), never_deleted=True, attribute="Crp0Attr088", has=("sharing", "attributes"),
         invalid=(("type", "NOSUCH"), ("type", None), ("cacheStrategy", None), ("sqlQuery", "-"), ("description", "x"), ("updateJobId", "Crp0Nosuch1"))),
    Type("externalMapLayers", "externalmaplayer", "CrpWrEML",
         {"mapService": "WMS", "url": "http://localhost/{z}", "imageFormat": "PNG", "mapLayerPosition": "BASEMAP", "layers": "a,b"},
         {"mapService": "ARCGIS_FEATURE", "url": "x", "imageFormat": "JPG", "mapLayerPosition": "OVERLAY", "legendSet": {"id": "Crp0LSet001"},
          "image": "data:image/png;base64,aGk=", "attribution": "by", "description": "about", "descriptionUrl": "http://x/y", "legendSetUrl": "z"},
         zero=("layers", "legendSet", "image"), has=("sharing",),
         invalid=(("mapService", "NOSUCH"), ("mapService", None), ("imageFormat", "-"), ("url", "-"), ("image", "data:image/gif;base64,aGk="),
                  ("image", "x"), ("legendSet", {"id": "Crp0Nosuch1"}))),
    Type("organisationUnitLevels", "orgunitlevel", "CrpWrOUL", {"offlineLevels": 1}, {"offlineLevels": 3},
         zero=("offlineLevels",), never_deleted=True,
         invalid=(("level", 0), ("level", 1000), ("level", None), ("level", "-"), ("level", 1), ("level", "x"))),
    Type("legendSets", "maplegendset", "CrpWrLeS", {}, {"symbolizer": "circle"}, zero=("symbolizer",),
         attribute="Crp0Attr089", never_deleted=True, has=("sharing", "attributes")),
    Type("categories", "category", "CrpWrCat", {"description": "about", "dataDimensionType": "DISAGGREGATION"},
         {"description": "else", "dataDimension": False, "dataDimensionType": "ATTRIBUTE"}, zero=("dataDimension",),
         invalid=(("dataDimensionType", "NOSUCH"), ("dataDimensionType", None), ("dataDimension", "x")),
         attribute="Crp0Attr090", never_deleted=True, has=("sharing", "attributes", "shortName"),
         inverse=("categoryOptions", "categories"),
         members=("categoryOptions", ["categories_categoryoptions", "categoryid", "categoryoptionid", "sort_order"], "categoryOptions",
                  ("Crp0COpt000", "Crp0COpt001", "Crp0COpt002"))),
    Type("categoryCombos", "categorycombo", "CrpWrCCm", {"dataDimensionType": "DISAGGREGATION"},
         {"dataDimensionType": "ATTRIBUTE", "skipTotal": True}, zero=("skipTotal",),
         invalid=(("dataDimensionType", "NOSUCH"), ("dataDimensionType", None), ("skipTotal", "x")),
         never_deleted=True, has=("sharing",), inverse=("categories", "categoryCombos"),
         members=("categories", ["categorycombos_categories m join category c using (categoryid)", "categorycomboid", "c.uid", "sort_order"],
                  "categories", ("Crp0Cat0003", "Crp0Cat0001", "Crp0Cat0002"))),
    Type("options", "optionvalue", "CrpWrOpt", {"code": "c"},
         {"sortOrder": 4, "formName": "form", "description": "about", "style": {"color": "#fff"}},
         invalid=[("code", None), ("sortOrder", "x"), ("style", {})], zero=("sortOrder", "style", "formName"),
         never_deleted=True, attribute="Crp0Attr098", free=True, has=("attributes",)),
    Type("expressionDimensionItems", "expressiondimensionitem", "CrpWrEDI", {"expression": "#{Crp0DEl0000} + 1"},
         {"expression": "2 * 3", "slidingWindow": True, "missingValueStrategy": "NEVER_SKIP", "formName": "form", "description": "about"},
         zero=("slidingWindow", "missingValueStrategy", "description", "formName"),
         invalid=(("expression", None), ("expression", ""), ("slidingWindow", "x"), ("missingValueStrategy", "NOSUCH")),
         boxed=("missingValueStrategy",), free=True, has=("sharing", "shortName")),
    Type("eventFilters", "eventfilter", "CrpWrEvF", {"program": "Crp0Prog010"},
         {"description": "about", "programStage": "Crp0PStg001", "eventQueryCriteria": {"status": "ACTIVE"}},
         zero=("description", "programStage"), invalid=(("program", None), ("program", "Crp0Nosuch1"), ("program", {"id": "Crp0Prog010"}), ("programStage", "Crp0Nosuch1"),
                                                       ("description", "x" * 256)), free=True, has=("sharing",)),
    Type("trackedEntityInstanceFilters", "trackedentityfilter", "CrpWrTEF", {"program": {"id": "Crp0Prog010"}},
         {"description": "about", "sortOrder": 3, "style": {"color": "#fff"}, "entityQueryCriteria": {"eventStatus": "ACTIVE"}},
         zero=("description", "sortOrder", "style"), invalid=(("program", None), ("program", {"id": "Crp0Nosuch1"}), ("sortOrder", "x"), ("description", "x" * 256)), free=True, has=("sharing",)),
    Type("programStageWorkingLists", "programstageworkinglist", "CrpWrPSW", {"program": {"id": "Crp0Prog010"}, "programStage": {"id": "Crp0PStg001"}},
         {"description": "about", "programStageQueryCriteria": {"eventStatus": "ACTIVE"}},
         zero=("description",), invalid=(("program", None), ("programStage", None), ("program", {"id": "Crp0Nosuch1"}), ("programStage", {"id": "Crp0Nosuch1"})), free=True, has=("sharing",)),
    Type("programs", "program", "CrpWrPro", {"programType": "WITHOUT_REGISTRATION"},
         {"description": "about", "formName": "form", "version": 3, "style": {"color": "#fff"}, "enrollmentDateLabel": "Enrolled", "incidentDateLabel": "Happened",
          "enrollmentLabel": "En", "enrollmentsLabel": "Ens", "followUpLabel": "Fo", "orgUnitLabel": "Ou", "relationshipLabel": "Re", "relationshipsLabel": "Res",
          "noteLabel": "No", "notesLabel": "Nos", "trackedEntityAttributeLabel": "At", "trackedEntityAttributesLabel": "Ats", "programStageLabel": "St",
          "programStagesLabel": "Sts", "eventLabel": "Ev", "eventsLabel": "Evs", "programType": "WITH_REGISTRATION", "trackedEntityType": {"id": "Crp0TETy001"},
          "displayIncidentDate": False, "ignoreOverdueEvents": True, "onlyEnrollOnce": True, "selectEnrollmentDatesInFuture": True, "selectIncidentDatesInFuture": True,
          "displayFrontPageList": True, "useFirstStageDuringRegistration": True, "skipOffline": True, "enableChangeLog": True, "relatedProgram": {"id": "Crp0Prog010"},
          "dataEntryForm": {"id": "Crp0DEFm001"}, "categoryCombo": {"id": "Crp0CCmb001"}, "enrollmentCategoryCombo": {"id": "Crp0CCmb002"}, "featureType": "POINT",
          "expiryDays": 2, "expiryPeriodType": "Monthly", "completeEventsExpiryDays": 3, "openDaysAfterCoEndDate": -1, "minAttributesRequiredToSearch": 2,
          "maxTeiCountToReturn": 9, "accessLevel": "PROTECTED"},
         zero=("version", "style", "displayIncidentDate", "onlyEnrollOnce", "skipOffline", "minAttributesRequiredToSearch", "maxTeiCountToReturn", "accessLevel",
               "categoryCombo", "dataEntryForm", "expiryPeriodType", "featureType", "enrollmentLabel", "trackedEntityType"),
         invalid=(("programType", None), ("programType", "NOSUCH"), ("accessLevel", "NOSUCH"), ("featureType", "NOSUCH"), ("version", "x"), ("expiryDays", "x"),
                  ("enrollmentLabel", "x"), ("onlyEnrollOnce", "x"), ("trackedEntityType", {"id": "Crp0Nosuch1"}), ("categoryCombo", {"id": "Crp0Nosuch1"}),
                  ("expiryPeriodType", "Nosuch")),
         never_deleted=True, attribute="Crp0Attr082", has=("sharing", "attributes", "shortName"), inverse=("organisationUnits", "programs"), shared_members=False,
         members=("organisationUnits", ["program_organisationunits", "programid", "organisationunitid"], "organisationUnits",
                  ("Crp0OrgU001", "Crp0OrgU002", "Crp0OrgU003"))),
    Type("programStages", "programstage", "CrpWrPSt", {"program": {"id": "Crp0Prog011"}},
         {"description": "about", "formName": "form", "minDaysFromStart": 3, "repeatable": True, "dataEntryForm": {"id": "Crp0DEFm001"}, "standardInterval": 7,
          "executionDateLabel": "Seen on", "dueDateLabel": "Due on", "programStageLabel": "Visit", "eventLabel": "One", "eventsLabel": "Many",
          "autoGenerateEvent": False, "displayGenerateEventBox": False, "generatedByEnrollmentDate": True, "blockEntryForm": True, "remindCompleted": True,
          "allowGenerateNextVisit": True, "openAfterEnrollment": True, "reportDateToUse": "enrollmentDate", "preGenerateUID": True, "hideDueDate": True,
          "enableUserAssignment": True, "referral": True, "sortOrder": 4, "featureType": "POINT", "periodType": "Monthly",
          "validationStrategy": "ON_UPDATE_AND_INSERT", "style": {"color": "#fff"}},
         zero=("minDaysFromStart", "repeatable", "referral", "autoGenerateEvent", "hideDueDate", "enableUserAssignment", "validationStrategy", "style",
               "dataEntryForm", "periodType", "sortOrder", "featureType", "eventLabel"),
         boxed=("enableUserAssignment", "validationStrategy"),
         invalid=(("featureType", "NOSUCH"), ("validationStrategy", "NOSUCH"), ("periodType", "Nosuch"), ("eventLabel", "x"), ("repeatable", "x"),
                  ("minDaysFromStart", "x"), ("dataEntryForm", {"id": "Crp0Nosuch1"}), ("program", {"id": "Crp0Nosuch1"})),
         free=True, never_deleted=True, attribute="Crp0Attr083", has=("sharing", "attributes")),
    Type("dataSets", "dataset", "CrpWrDSe", {"periodType": "Monthly"},
         {"periodType": "Weekly", "categoryCombo": {"id": "Crp0CCmb001"}, "dataEntryForm": {"id": "Crp0DEFm001"}, "notificationRecipients": {"id": GROUP},
          "description": "about", "formName": "form", "style": {"color": "#fff"}, "displayOptions": "{\"a\": 1}", "version": 3, "expiryDays": 2.5,
          "timelyDays": 15, "openFuturePeriods": 2, "openPeriodsAfterCoEndDate": -1, "mobile": True, "notifyCompletingUser": True,
          "fieldCombinationRequired": True, "validCompleteOnly": True, "noValueRequiresComment": True, "skipOffline": True,
          "dataElementDecoration": True, "renderAsTabs": True, "renderHorizontally": True, "compulsoryFieldsCompleteOnly": True},
         invalid=(("periodType", None), ("periodType", "Nosuch"), ("version", "x"), ("expiryDays", "x"), ("dataEntryForm", {"id": "Crp0Nosuch1"}), ("mobile", "x")),
         zero=("version", "expiryDays", "openFuturePeriods", "style", "displayOptions", "categoryCombo", "dataEntryForm", "mobile", "formName"),
         never_deleted=True, attribute="Crp0Attr084", has=("sharing", "attributes", "shortName"), inverse=("indicators", "dataSets"),
         members=("indicators", ["datasetindicators", "datasetid", "indicatorid"], "indicators", ("Crp0Ind0000", "Crp0Ind0001", "Crp0Ind0002"))),
    Type("optionSets", "optionset", "CrpWrOSe", {"valueType": "TEXT"}, {"valueType": "INTEGER", "description": "about", "version": 3},
         invalid=[("valueType", None), ("valueType", "TEXTS"), ("version", "x")], zero=("version", "description"),
         never_deleted=True, attribute="Crp0Attr099", has=("sharing", "attributes")),
    Type("dataElements", "dataelement", "CrpWrDaE",
         {"domainType": "AGGREGATE", "valueType": "NUMBER", "aggregationType": "SUM"},
         {"aggregationType": "AVERAGE_SUM_ORG_UNIT", "zeroIsSignificant": True, "url": "https://x/y", "formName": "form",
          "description": "about", "style": {"color": "#fff"}, "domainType": "TRACKER"},
         invalid=[("valueType", None), ("valueType", "NUMBERS"), ("domainType", "-"), ("aggregationType", "sum"),
                  ("url", "ftp://x"), ("valueTypeOptions", {"versionNo": 1})],
         zero=("zeroIsSignificant", "style", "url", "formName"), never_deleted=True, attribute="Crp0Attr097",
         has=("sharing", "attributes", "shortName"),
         members=("legendSets", ["dataelementlegendsets", "dataelementid", "legendsetid", "sort_order"], "legendSets",
                  ("Crp0LSet001", "Crp0LSet002", "Crp0LSet003"))),
    Type("categoryOptions", "categoryoption", "CrpWrCaO", {"startDate": "2020-01-02T00:00:00.000"},
         {"startDate": "2019-12-31", "endDate": "2024-02-29T00:00:00.000", "formName": "form", "description": "about",
          "style": {"icon": "star"}},
         invalid=[("startDate", "2020-01-02T10:00:00.000"), ("startDate", "2020"), ("endDate", 7), ("style", {}), ("formName", "x")],
         zero=("startDate", "endDate", "style", "formName"), never_deleted=True, attribute="Crp0Attr096",
         has=("sharing", "attributes", "shortName"), shared_members=False, random_ids=True,
         members=("organisationUnits", ["categoryoption_organisationunits", "categoryoptionid", "organisationunitid"],
                  "organisationUnits", ("Crp0OrgU001", "Crp0OrgU002", "Crp0OrgU003"))),
    Type("indicators", "indicator", "CrpWrInd",
         {"indicatorType": {"id": "Crp0IndT001"}, "numerator": "#{Crp0DEl0000}", "denominator": "1"},
         {"numerator": "1 +  2", "numeratorDescription": "ä", "denominator": "3", "denominatorDescription": "d", "annualized": True,
          "decimals": 2, "url": "http://x/y", "formName": "form", "description": "about", "style": {"color": "#fff", "icon": "star"},
          "aggregateExportCategoryOptionCombo": "a", "aggregateExportAttributeOptionCombo": "b"},
         invalid=[("numerator", None), ("denominator", ""), ("indicatorType", None), ("indicatorType", {"id": "Crp0Nosuch1"}),
                  ("decimals", "2"), ("annualized", "true"), ("style", {"colour": "x"}), ("style", "x"), ("url", "x/y"), ("description", "x\u0000")],
         zero=("annualized", "decimals", "style", "url", "description"), never_deleted=True, attribute="Crp0Attr095",
         has=("sharing", "attributes", "shortName"),
         members=("legendSets", ["indicatorlegendsets", "indicatorid", "legendsetid", "sort_order"], "legendSets",
                  ("Crp0LSet001", "Crp0LSet002", "Crp0LSet003"))),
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
         attribute="Crp0Attr004", has=("sharing", "attributes", "shortName"), inverse=("dataElementGroups", "groupSets"),
         members=("dataElementGroups", ["dataelementgroupsetmembers", "dataelementgroupsetid", "dataelementgroupid", "sort_order"],
                  "members", ("Crp0DEGr009", "Crp0DEGr001", "Crp0DEGr002"))),
    Type("optionGroups", "optiongroup", "CrpWrOpG", {"description": "about", "optionSet": {"id": "Crp0OSet001"}},
         {"description": "else", "optionSet": {"id": "Crp0OSet002", "name": "x"}},
         invalid=(("optionSet", {"id": "Crp0Nosuch1"}), ("optionSet", {"code": "x"}), ("optionSet", "Crp0OSet001")),
         zero=("optionSet",), has=("sharing", "shortName"), shared_members=False,
         editor_without=("optionSet",), random_ids=True,
         members=("options", ["optiongroupmembers", "optiongroupid", "optionid"], "members",
                  ("Crp0Opt0000", "Crp0Opt0001", "Crp0Opt0002"))),
    Type("optionGroupSets", "optiongroupset", "CrpWrOGS",
         {"description": "about", "dataDimension": True, "optionSet": {"id": "Crp0OSet001"}},
         {"description": "else", "dataDimension": False, "optionSet": None}, zero=("dataDimension",), has=("sharing",),
         by_turns=True, editor_without=("optionSet",),
         members=("optionGroups", ["optiongroupsetmembers", "optiongroupsetid", "optiongroupid", "sort_order"], "members",
                  ("Crp0OpGr007", "Crp0OpGr008", "Crp0OpGr009"))),
    Type("categoryOptionGroups", "categoryoptiongroup", "CrpWrCOG",
         {"description": "about", "dataDimensionType": "DISAGGREGATION"},
         {"description": "else", "dataDimensionType": "ATTRIBUTE"},
         invalid=(("dataDimensionType", "NOSUCH"), ("dataDimensionType", None), ("dataDimensionType", 1)),
         attribute="Crp0Attr004", has=("sharing", "attributes", "shortName"), inverse=("categoryOptions", "categoryOptionGroups"),
         members=("categoryOptions", ["categoryoptiongroupmembers", "categoryoptiongroupid", "categoryoptionid"], "members",
                  ("Crp0COpt000", "Crp0COpt001", "Crp0COpt002"))),
    Type("categoryOptionGroupSets", "categoryoptiongroupset", "CrpWrCGS",
         {"description": "about", "dataDimension": True, "dataDimensionType": "DISAGGREGATION"},
         {"description": "else", "dataDimension": False, "dataDimensionType": "ATTRIBUTE"}, zero=("dataDimension",),
         attribute="Crp0Attr004", has=("sharing", "attributes", "shortName"), inverse=("categoryOptionGroups", "groupSets"),
         members=("categoryOptionGroups", ["categoryoptiongroupsetmembers", "categoryoptiongroupsetid",
                                           "categoryoptiongroupid", "sort_order"], "members",
                  ("Crp0COGr003", "Crp0COGr001", "Crp0COGr002"))),
    Type("organisationUnitGroups", "orgunitgroup", "CrpWrOUG", {"description": "about", "symbol": "01.png", "color": "#fff"},
         {"description": "else", "geometry": None}, handler=True,
         invalid=(("geometry", {"type": "Point", "coordinates": [1, 2]}),), shared_members=False, random_ids=True,
         has=("sharing", "attributes", "shortName"), inverse=("organisationUnits", "organisationUnitGroups"),
         members=("organisationUnits", ["orgunitgroupmembers", "orgunitgroupid", "organisationunitid"], "members",
                  ("Crp0OrgU001", "Crp0OrgU002", "Crp0OrgU003"))),
    Type("organisationUnitGroupSets", "orgunitgroupset", "CrpWrUGS", {"description": "about", "compulsory": True},
         {"description": "else", "dataDimension": False, "includeSubhierarchyInAnalytics": True},
         zero=("compulsory", "dataDimension", "includeSubhierarchyInAnalytics"), never_deleted=True,
         attribute="Crp0Attr004", has=("sharing", "attributes", "shortName"), inverse=("organisationUnitGroups", "groupSets"),
         members=("organisationUnitGroups", ["orgunitgroupsetmembers", "orgunitgroupsetid", "orgunitgroupid"],
                  "organisationUnitGroups", ("Crp0OUGr001", "Crp0OUGr009", "Crp0OUGr002"))),
]

for t in TYPES:
    file = os.path.join(os.path.dirname(os.path.abspath(__file__)), t.name + ".json")
    with open(file, "w") as out:
        out.write("[\n" + ",\n".join(json.dumps(s, ensure_ascii=False) for s in t.build()) + "\n]\n")
    print(t.name, len(t.scenarios))
