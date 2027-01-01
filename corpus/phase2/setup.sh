#!/usr/bin/env bash
# Creates the fixtures the phase-2 corpus expects, through the Java API (idempotent):
#   role  "corpus basic role" (uid Crp0Role001) with F_DATAVALUE_ADD only
#   user  "corpusbasic" / "Corpus123!" (uid Crp0User001), not a superuser, with some stored
#         user settings
#   role  "corpus super role" (uid Crp0Role002) with ALL, user "corpussuper" / "Corpus123!"
#         (uid Crp0User002), a superuser whose database locale is fr (translated display names)
#
# Usage: corpus/phase2/setup.sh [java base url]   (default http://localhost:8081, admin/district)
set -euo pipefail
java=${1:-http://localhost:8081}
auth=(-u "${DIFFCHECK_USER:-admin}:${DIFFCHECK_PASSWORD:-district}")
post() {
  curl -sf "${auth[@]}" -H 'Content-Type: application/json' -X POST "$java/api/metadata" -d "$1" \
    -o /dev/null -w "%{http_code}\n"
}
post '{"userRoles":[{"id":"Crp0Role001","name":"corpus basic role","authorities":["F_DATAVALUE_ADD"]}],
       "users":[{"id":"Crp0User001","username":"corpusbasic","password":"Corpus123!",
                 "firstName":"Corpus","surname":"Basic","userRoles":[{"id":"Crp0Role001"}]}]}'
# Stored user settings for corpusbasic (admin has none), so /api/me/settings covers stored values
# next to defaults.
setting() {
  curl -sf "${auth[@]}" -X POST "$java/api/userSettings/$1?user=corpusbasic&value=$2" \
    -o /dev/null -w "%{http_code}\n"
}
setting keyUiLocale fr
setting keyDbLocale es_419
setting keyStyle green/green.css
setting keyMessageEmailNotification true
setting keyAnalysisDisplayProperty shortName
post '{"userRoles":[{"id":"Crp0Role002","name":"corpus super role","authorities":["ALL"]}],
       "users":[{"id":"Crp0User002","username":"corpussuper","password":"Corpus123!",
                 "firstName":"Corpus","surname":"Super","userRoles":[{"id":"Crp0Role002"}]}]}'
curl -sf "${auth[@]}" -X POST "$java/api/userSettings/keyDbLocale?user=corpussuper&value=fr" \
  -o /dev/null -w "%{http_code}\n"

# Metadata list fixtures (generic reads / Gist): group "corpus group" (Crp0Grp0001) with
# corpusbasic as member, and 60 constants Crp0Cnst001..060 (more than one default page) with a mix
# of codes, descriptions, translations and sharing:
#   i % 4 == 0  public r------- (readable by everyone)
#   i % 4 == 1  public --------, no other access (superuser only)
#   i % 4 == 2  public --------, corpusbasic r-------
#   i % 4 == 3  public --------, "corpus group" rw------
# Odd i have a code and a description; i % 3 == 0 has fr/es_419 translations of name and
# shortName; i % 5 == 0 has a description translation (fr).
constants=$(python3 - <<'PY'
import json
cs = []
for i in range(1, 61):
    uid = "Crp0Cnst%03d" % i
    c = {"id": uid, "name": "Corpus constant %02d" % i, "shortName": "CC %02d" % i,
         "value": round(i * 1.25 - 20, 2)}
    if i % 2:
        c["code"] = "CORPUS_C%02d" % i
        c["description"] = "Description of constant %d, with \"quotes\" & <tags>" % i
    tr = []
    if i % 3 == 0:
        tr += [{"property": "NAME", "locale": "fr", "value": "Constante corpus %02d" % i},
               {"property": "SHORT_NAME", "locale": "fr", "value": "CF %02d" % i},
               {"property": "NAME", "locale": "es_419", "value": "Constante del corpus %02d" % i}]
    if i % 5 == 0:
        tr.append({"property": "DESCRIPTION", "locale": "fr", "value": "Déscription %d" % i})
    c["translations"] = tr
    sharing = {"public": "r-------" if i % 4 == 0 else "--------", "users": {}, "userGroups": {}}
    if i % 4 == 2:
        sharing["users"] = {"Crp0User001": {"id": "Crp0User001", "access": "r-------"}}
    if i % 4 == 3:
        sharing["userGroups"] = {"Crp0Grp0001": {"id": "Crp0Grp0001", "access": "rw------"}}
    c["sharing"] = sharing
    if i % 7 == 0:
        c["attributeValues"] = [{"attribute": {"id": "Crp0Attr001"}, "value": "attr %d \"é\"" % i}]
        if i % 14 == 0:
            c["attributeValues"].append({"attribute": {"id": "Crp0Attr002"}, "value": str(i)})
    cs.append(c)
print(json.dumps({"constants": cs}))
PY
)
post '{"userGroups":[{"id":"Crp0Grp0001","name":"corpus group","users":[{"id":"Crp0User001"}]}]}'
post '{"attributes":[{"id":"Crp0Attr001","name":"Corpus attribute","valueType":"TEXT","constantAttribute":true,"dataElementAttribute":true},
                     {"id":"Crp0Attr002","name":"Corpus number attribute","valueType":"INTEGER","constantAttribute":true,"dataElementAttribute":true}]}'
post "$constants"

# Core metadata for the Gist corpus of more types: option sets with options, a legend set,
# category options/categories/a category combo, data elements (value and aggregation types,
# option set and category combo references, legend sets, translations, sharing as above), data
# element groups, an indicator type with indicators, and an organisation unit tree with a group.
core=$(python3 - <<'PY'
import json
def sh(i):
    s = {"public": "r-------" if i % 4 == 0 else "--------", "users": {}, "userGroups": {}}
    if i % 4 == 2: s["users"] = {"Crp0User001": {"id": "Crp0User001", "access": "r-------"}}
    if i % 4 == 3: s["userGroups"] = {"Crp0Grp0001": {"id": "Crp0Grp0001", "access": "rw------"}}
    return s
tr = lambda i, n: ([{"property": "NAME", "locale": "fr", "value": n + " (fr)"}] if i % 2 else [])
m = {
  "options": [{"id": "Crp0Opt%04d" % i, "code": "OPT%d" % i, "name": "Corpus option %d" % i,
               "sortOrder": i % 3 + 1, "optionSet": {"id": "Crp0OSet%03d" % (i // 3 + 1)}}
              for i in range(6)],
  "optionSets": [{"id": "Crp0OSet%03d" % k, "name": "Corpus option set %d" % k, "valueType": "TEXT",
                  "sharing": sh(k), "translations": tr(k, "Corpus option set %d" % k),
                  "options": [{"id": "Crp0Opt%04d" % i} for i in range(6) if i // 3 + 1 == k]}
                 for k in (1, 2)],
  "legendSets": [{"id": "Crp0LSet001", "name": "Corpus legend set", "sharing": sh(0),
                  "legends": [{"id": "Crp0Lgnd%03d" % i, "name": "Legend %d" % i,
                               "startValue": i * 10, "endValue": i * 10 + 10, "color": "#00%02d00" % i}
                              for i in range(3)]}],
  "categoryOptions": [{"id": "Crp0COpt%03d" % i, "name": "Corpus category option %d" % i,
                       "shortName": "CCO %d" % i, "sharing": sh(i)} for i in range(4)],
  "categories": [{"id": "Crp0Cat0%03d" % k, "name": "Corpus category %d" % k, "shortName": "CCat %d" % k,
                  "dataDimensionType": "DISAGGREGATION", "sharing": sh(k),
                  "categoryOptions": [{"id": "Crp0COpt%03d" % i} for i in range(4) if i % 2 == k - 1]}
                 for k in (1, 2)],
  "categoryCombos": [{"id": "Crp0CCmb001", "name": "Corpus category combo", "dataDimensionType": "DISAGGREGATION",
                      "sharing": sh(0), "categories": [{"id": "Crp0Cat0001"}, {"id": "Crp0Cat0002"}]}],
  "dataElements": [{"id": "Crp0DEl%04d" % i, "name": "Corpus data element %02d" % i, "shortName": "CDE %02d" % i,
                    "code": "CDE_%02d" % i if i % 3 else None, "formName": "Form %d" % i if i % 2 else None,
                    "valueType": ["NUMBER", "INTEGER", "TEXT", "BOOLEAN"][i % 4],
                    "aggregationType": ["SUM", "AVERAGE", "NONE", "COUNT"][i % 4], "domainType": "AGGREGATE",
                    "zeroIsSignificant": i % 2 == 0, "sharing": sh(i),
                    "translations": tr(i, "Corpus data element %02d" % i),
                    **({"categoryCombo": {"id": "Crp0CCmb001"}} if i % 3 == 0 else {}),
                    **({"optionSet": {"id": "Crp0OSet001"}, "valueType": "TEXT"} if i == 5 else {}),
                    **({"legendSets": [{"id": "Crp0LSet001"}]} if i % 4 == 1 else {}),
                    **({"attributeValues": [{"attribute": {"id": "Crp0Attr001"}, "value": "de %d" % i},
                                            {"attribute": {"id": "Crp0Attr002"}, "value": str(i)}]} if i % 5 == 0 else {})}
                   for i in range(12)],
  "dataElementGroups": [{"id": "Crp0DEGr%03d" % k, "name": "Corpus data element group %d" % k,
                         "shortName": "CDEG %d" % k, "sharing": sh(k),
                         "dataElements": [{"id": "Crp0DEl%04d" % i} for i in range(12) if i % k == 0]}
                        for k in (1, 2, 3)],
  "indicatorTypes": [{"id": "Crp0IndT001", "name": "Corpus per cent", "factor": 100}],
  "indicators": [{"id": "Crp0Ind%04d" % i, "name": "Corpus indicator %d" % i, "shortName": "CInd %d" % i,
                  "indicatorType": {"id": "Crp0IndT001"}, "numerator": "#{Crp0DEl0000}", "denominator": "1",
                  "sharing": sh(i), "legendSets": [{"id": "Crp0LSet001"}] if i == 1 else []}
                 for i in range(3)],
  "organisationUnits": [{"id": "Crp0OrgU001", "name": "Corpus land", "shortName": "Corpus land", "openingDate": "2000-01-01"}]
     + [{"id": "Crp0OrgU%03d" % i, "name": "Corpus district %d" % i, "shortName": "CD %d" % i,
         "openingDate": "2001-02-03", "parent": {"id": "Crp0OrgU001"}} for i in (2, 3, 4)],
  "organisationUnitGroups": [{"id": "Crp0OUGr001", "name": "Corpus org unit group", "shortName": "COUG",
                              "organisationUnits": [{"id": "Crp0OrgU002"}, {"id": "Crp0OrgU003"}]}],
}
for de in m["dataElements"]:
    for k in [k for k, v in de.items() if v is None]: del de[k]
print(json.dumps(m))
PY
)
post "$core"

# GET /api/me: "corpusme" / "Corpus123!" (Crp0User003), not a superuser, with everything a
# profile can hold: contact details, an attribute value, organisation units of each kind, a readable
# and an unreadable role and group, French display names, data sets and programs with each kind of
# data sharing, two access tokens and an avatar. "Me" objects have "meta only" sharing where the
# user must not see the data.
me=$(python3 - <<'PY'
import json
U, G = "Crp0User003", "Crp0Grp0002"
none = {"public": "--------", "users": {}, "userGroups": {}}
def data(i):  # who reads the data: everyone, nobody (metadata only), the user, the group, nobody
    s = {"public": ["r-r-----", "rw------", "--------", "--------", "--------"][i], "users": {}, "userGroups": {}}
    if i == 2: s["users"] = {U: {"id": U, "access": "r-rw----"}}
    if i == 3: s["userGroups"] = {G: {"id": G, "access": "r-r-----"}}
    return s
fr = lambda v: [{"property": "NAME", "locale": "fr", "value": v}]
print(json.dumps({
  "attributes": [{"id": "Crp0Attr003", "name": "Corpus user attribute", "valueType": "TEXT", "userAttribute": True}],
  "userRoles": [
    {"id": "Crp0Role003", "name": "corpus me role", "description": "Readable", "translations": fr("rôle corpus"),
     "authorities": ["F_USER_VIEW", "F_DATAVALUE_ADD", "F_RUN_VALIDATION", "F_EXPORT_DATA"],
     "sharing": {"public": "--------", "users": {U: {"id": U, "access": "r-------"}}, "userGroups": {}}},
    {"id": "Crp0Role004", "name": "corpus me hidden role", "authorities": ["F_SEND_EMAIL"], "sharing": none}],
  "userGroups": [
    {"id": G, "name": "corpus me group", "code": "CORPUS_ME", "translations": fr("groupe corpus"), "users": [{"id": U}],
     "sharing": {"public": "--------", "users": {}, "userGroups": {G: {"id": G, "access": "rw------"}}}},
    {"id": "Crp0Grp0003", "name": "corpus me hidden group", "users": [{"id": U}], "sharing": none}],
  "users": [{"id": U, "username": "corpusme", "password": "Corpus123!", "firstName": "Zoë \"Z\"", "surname": "O'Me",
             "email": "corpusme@example.org", "phoneNumber": "+4712345678", "jobTitle": "Tester", "employer": "Corpus & Co",
             "introduction": "Line one\nline <two>", "gender": "gender_other", "birthday": "1990-02-28", "nationality": "NO",
             "education": "Some", "interests": "Maps", "languages": "no, fr", "whatsApp": "+4712345679",
             "facebookMessenger": "me", "skype": "me.skype", "telegram": "me_t", "twitter": "@me",
             "attributeValues": [{"attribute": {"id": "Crp0Attr003"}, "value": "user \"é\""}],
             "userRoles": [{"id": "Crp0Role003"}, {"id": "Crp0Role004"}],
             "organisationUnits": [{"id": "Crp0OrgU001"}, {"id": "Crp0OrgU002"}],
             "dataViewOrganisationUnits": [{"id": "Crp0OrgU003"}],
             "teiSearchOrganisationUnits": [{"id": "Crp0OrgU001"}, {"id": "Crp0OrgU004"}]}],
  "dataSets": [{"id": "Crp0DSet%03d" % i, "name": "Corpus data set %d" % i, "shortName": "CDS %d" % i,
                "periodType": "Monthly", "sharing": data(i)} for i in range(5)],
  "programs": [{"id": "Crp0Prog%03d" % i, "name": "Corpus program %d" % i, "shortName": "CP %d" % i,
                "programType": "WITHOUT_REGISTRATION", "sharing": data(i)} for i in range(5)],
}))
PY
)
post "$me"
curl -sf "${auth[@]}" -X POST "$java/api/userSettings/keyDbLocale?user=corpusme&value=fr" \
  -o /dev/null -w "%{http_code}\n"
self=(-u "corpusme:Corpus123!")
if curl -sf "${self[@]}" "$java/api/me?fields=patTokens" | grep -q '"patTokens":\[\]'; then
  for code in one two; do
    curl -sf "${self[@]}" -H 'Content-Type: application/json' -X POST "$java/api/apiToken" \
      -d "{\"code\":\"corpus-me-$code\"}" -o /dev/null -w "%{http_code}\n"
  done
fi
png=$(mktemp --suffix=.png)
base64 -d > "$png" <<'B64'
iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==
B64
avatar=$(curl -sf "${self[@]}" -F "file=@$png;type=image/png" "$java/api/fileResources?domain=USER_AVATAR" |
  python3 -c 'import json,sys; print(json.load(sys.stdin)["response"]["fileResource"]["id"])')
rm -f "$png"
curl -sf "${auth[@]}" -H 'Content-Type: application/json-patch+json' -X PATCH "$java/api/users/Crp0User003" \
  -d "[{\"op\":\"add\",\"path\":\"/avatar\",\"value\":{\"id\":\"$avatar\"}}]" -o /dev/null -w "%{http_code}\n"

# Groups, group sets, option combos, levels and attributes (corpus/phase2/more-types*.jsonl):
# three groups of each kind (the third in no group set, sharing as above), two group sets (the
# second empty), a category combo with fixed option combo uids, organisation unit levels, and
# attributes with object types, an option set and translations.
more=$(python3 - <<'PY'
import json
def sh(i):
    s = {"public": "r-------" if i % 4 == 0 else "--------", "users": {}, "userGroups": {}}
    if i % 4 == 2: s["users"] = {"Crp0User001": {"id": "Crp0User001", "access": "r-------"}}
    if i % 4 == 3: s["userGroups"] = {"Crp0Grp0001": {"id": "Crp0Grp0001", "access": "rw------"}}
    return s
def tr(n, short=True):
    t = [{"property": "NAME", "locale": "fr", "value": n + " (fr)"}]
    return t + ([{"property": "SHORT_NAME", "locale": "fr", "value": "fr court"},
                 {"property": "DESCRIPTION", "locale": "fr", "value": "décrit"}] if short else [])
ids = lambda *a: [{"id": i} for i in a]
def groups(prefix, name, short, member, members, extra=lambda k: {}):
    return [{"id": "%s%03d" % (prefix, k), "name": "Corpus %s %d" % (name, k), "shortName": "%s %d" % (short, k),
             "sharing": sh(k + 1), "translations": tr("Corpus %s %d" % (name, k)) if k % 2 else [],
             **({"code": "%s_%d" % (short, k), "description": "About \"%s\" & <%d>" % (name, k)} if k == 1 else {}),
             member: members[k - 1], **extra(k)} for k in (1, 2, 3)]
def sets(prefix, name, short, member, group, extra=lambda k: {}):
    return [{"id": "%s%03d" % (prefix, k), "name": "Corpus %s %d" % (name, k), "shortName": "%s %d" % (short, k),
             "sharing": sh(k + 1), "translations": tr("Corpus %s %d" % (name, k)) if k % 2 else [],
             **({"code": "%s_%d" % (short, k), "description": "All of %s" % name} if k == 1 else {}),
             member: ids(group + "002", group + "001") if k == 1 else [], **extra(k)} for k in (1, 2)]
m = {
  "attributes": [
    {"id": "Crp0Attr004", "name": "Corpus shared attribute", "shortName": "CSA", "code": "CORPUS_ATTR", "description": "On many types",
     "valueType": "TEXT", "mandatory": False, "unique": False, "sortOrder": 3, "optionSet": {"id": "Crp0OSet001"},
     "categoryOptionGroupAttribute": True, "indicatorGroupAttribute": True, "categoryOptionGroupSetAttribute": True,
     "categoryOptionComboAttribute": True, "dataElementGroupSetAttribute": True, "organisationUnitGroupSetAttribute": True,
     "trackedEntityAttributeAttribute": True, "trackedEntityTypeAttribute": True, "mapAttribute": True, "sharing": sh(2),
     "translations": tr("Corpus shared attribute")},
    {"id": "Crp0Attr005", "name": "Corpus hidden attribute", "valueType": "DATE", "mandatory": True, "unique": True, "documentAttribute": True, "sharing": sh(1)}],
  "categoryOptionGroups": groups("Crp0COGr", "category option group", "CCOG", "categoryOptions",
      [ids("Crp0COpt000", "Crp0COpt001"), ids("Crp0COpt002"), []],
      lambda k: {"dataDimensionType": "ATTRIBUTE" if k == 2 else "DISAGGREGATION",
                 "attributeValues": [{"attribute": {"id": "Crp0Attr004"}, "value": "OPT1"}] if k == 1 else []}),
  "categoryOptionGroupSets": sets("Crp0COGS", "category option group set", "CCOGS", "categoryOptionGroups", "Crp0COGr",
      lambda k: {"dataDimensionType": "DISAGGREGATION", "dataDimension": k == 1}),
  "dataElementGroupSets": sets("Crp0DEGS", "data element group set", "CDEGS", "dataElementGroups", "Crp0DEGr",
      lambda k: {"compulsory": k == 1, "dataDimension": k == 2}),
  "indicatorGroups": groups("Crp0InGr", "indicator group", "CIG", "indicators",
      [ids("Crp0Ind0000", "Crp0Ind0001"), ids("Crp0Ind0002"), []],
      lambda k: {"attributeValues": [{"attribute": {"id": "Crp0Attr004"}, "value": "OPT2"}] if k == 1 else []}),
  "indicatorGroupSets": sets("Crp0InGS", "indicator group set", "CIGS", "indicatorGroups", "Crp0InGr",
      lambda k: {"compulsory": k == 1}),
  "optionGroups": groups("Crp0OpGr", "option group", "COpG", "options",
      [ids("Crp0Opt0000", "Crp0Opt0001"), ids("Crp0Opt0002"), []], lambda k: {"optionSet": {"id": "Crp0OSet001"}}),
  "optionGroupSets": sets("Crp0OpGS", "option group set", "COpGS", "optionGroups", "Crp0OpGr",
      lambda k: {"optionSet": {"id": "Crp0OSet001"}, "dataDimension": k == 1}),
  "organisationUnitGroups": [{"id": "Crp0OUGr002", "name": "Corpus second org unit group", "shortName": "COUG 2",
                              "organisationUnits": ids("Crp0OrgU004")}],
  "organisationUnitGroupSets": sets("Crp0OUGS", "org unit group set", "COUGS", "organisationUnitGroups", "Crp0OUGr",
      lambda k: {"compulsory": k == 1, "includeSubhierarchyInAnalytics": k == 2}),
  "organisationUnitLevels": [
    {"id": "Crp0OULv001", "name": "Corpus country", "level": 1, "translations": tr("Corpus country", False)},
    {"id": "Crp0OULv002", "name": "Corpus district level", "level": 2, "offlineLevels": 1, "code": "CORPUS_L2"}],
  "categoryOptions": [{"id": "Crp0COpt01%d" % i, "name": "Corpus combo option %d" % i, "shortName": "CCoO %d" % i,
                       "sharing": sh(i)} for i in (0, 1)],
  "categories": [{"id": "Crp0Cat0003", "name": "Corpus category 3", "shortName": "CCat 3", "dataDimensionType": "DISAGGREGATION",
                  "sharing": sh(0), "categoryOptions": ids("Crp0COpt010", "Crp0COpt011")}],
  "categoryCombos": [{"id": "Crp0CCmb002", "name": "Corpus small combo", "dataDimensionType": "DISAGGREGATION",
                      "sharing": sh(0), "categories": ids("Crp0Cat0003")}],
  "categoryOptionCombos": [{"id": "Crp0COCm00%d" % i, "name": "Corpus combo option %d" % i, "categoryCombo": {"id": "Crp0CCmb002"},
                            "categoryOptions": ids("Crp0COpt01%d" % i), "ignoreApproval": i == 1,
                            **({"code": "CORPUS_COC", "translations": tr("Corpus coc"),
                                "attributeValues": [{"attribute": {"id": "Crp0Attr004"}, "value": "OPT1"}]} if i == 1 else {})}
                           for i in (0, 1)],
}
print(json.dumps(m))
PY
)
post "$more"

# Data sets, sections, program stages, rules, indicators, tracked entity and relationship types
# (corpus/phase2/program-types*.jsonl): one object of each kind with everything set, one nearly
# empty, and data sets and stages of every form type (default, section, custom).
programs=$(python3 - <<'PY'
import json
def sh(i, data="--"):
    s = {"public": "r-%s----" % data if i % 4 == 0 else "--------", "users": {}, "userGroups": {}}
    if i % 4 == 2: s["users"] = {"Crp0User001": {"id": "Crp0User001", "access": "r-%s----" % data}}
    if i % 4 == 3: s["userGroups"] = {"Crp0Grp0001": {"id": "Crp0Grp0001", "access": "rw%s----" % data}}
    return s
def tr(**kv): return [{"property": k, "locale": "fr", "value": v} for k, v in kv.items()]
ref = lambda i: {"id": i}
ids = lambda *a: [ref(i) for i in a]
style = {"color": "#ff0000", "icon": "corpus_icon"}
P, S, A = "Crp0Prog010", "Crp0PStg001", "Crp0TEA0001"
m = {
  "attributes": [{"id": "Crp0Attr006", "name": "Corpus program attribute", "valueType": "TEXT", "dataSetAttribute": True, "sectionAttribute": True,
                  "programStageAttribute": True, "programIndicatorAttribute": True, "trackedEntityTypeAttribute": True,
                  "relationshipTypeAttribute": True, "sharing": sh(0)}],
  "trackedEntityAttributes": [{"id": "Crp0TEA000%d" % i, "name": "Corpus tea %d" % i, "shortName": "CTEA %d" % i, "valueType": "TEXT",
                               "aggregationType": "NONE", "sharing": sh(i)} for i in (0, 1)],
  "trackedEntityTypes": [
    {"id": "Crp0TETy001", "name": "Corpus entity type 1", "shortName": "CTET 1", "code": "CORPUS_TET", "description": "A \"type\" & <more>",
     "trackedEntityTypesLabel": "Corpus entities", "minAttributesRequiredToSearch": 2, "maxTeiCountToReturn": 5, "allowAuditLog": True,
     "featureType": "POINT", "style": style, "sharing": sh(0, "r-"), "attributeValues": [{"attribute": ref("Crp0Attr006"), "value": "x"}],
     "translations": tr(NAME="Type d'entité", SHORT_NAME="TE", TRACKED_ENTITY_TYPES_LABEL="Entités"),
     "trackedEntityTypeAttributes": [{"id": "Crp0TETA00%d" % i, "trackedEntityAttribute": ref("Crp0TEA000%d" % i), "mandatory": i == 0,
                                      "displayInList": True, "searchable": i == 1} for i in (0, 1)]},
    {"id": "Crp0TETy002", "name": "Corpus entity type 2", "shortName": "CTET 2", "sharing": sh(1)}],
  "dataEntryForms": [{"id": "Crp0DEFm001", "name": "Corpus form 1", "htmlCode": "<p>one</p>", "style": "NORMAL"},
                     {"id": "Crp0DEFm002", "name": "Corpus form 2", "htmlCode": "<p>two</p>", "style": "NORMAL"}],
  "dataSets": [
    {"id": "Crp0DSet010", "name": "Corpus full data set", "shortName": "CFDS", "code": "CORPUS_DS", "description": "Everything \"set\"",
     "formName": "Full form", "periodType": "Monthly", "categoryCombo": ref("Crp0CCmb002"), "sharing": sh(0, "rw"), "style": style,
     "displayOptions": "{\"tabsDirection\":\"horizontal\"}", "expiryDays": 5, "openFuturePeriods": 2, "timelyDays": 10, "mobile": True, "version": 3,
     "translations": tr(NAME="Jeu complet", SHORT_NAME="JC", DESCRIPTION="décrit", FORM_NAME="Formulaire"),
     "dataSetElements": [{"dataElement": ref("Crp0DEl0000"), "dataSet": ref("Crp0DSet010")},
                         {"dataElement": ref("Crp0DEl0001"), "dataSet": ref("Crp0DSet010"), "categoryCombo": ref("Crp0CCmb002")}],
     "indicators": ids("Crp0Ind0000"), "organisationUnits": ids("Crp0OrgU001", "Crp0OrgU002"), "legendSets": [],
     "notificationRecipients": ref("Crp0Grp0001"), "attributeValues": [{"attribute": ref("Crp0Attr006"), "value": "ds"}],
     "dataInputPeriods": [{"period": {"id": "202401"}, "openingDate": "2024-01-01T00:00:00.000", "closingDate": "2024-02-01T00:00:00.000"}]},
    {"id": "Crp0DSet011", "name": "Corpus custom data set", "shortName": "CCDS", "periodType": "Weekly", "sharing": sh(2, "r-"),
     "dataEntryForm": ref("Crp0DEFm001")}],
  "sections": [
    {"id": "Crp0Sect001", "name": "Corpus section 1", "code": "CORPUS_SEC", "description": "First <section>", "sortOrder": 1, "dataSet": ref("Crp0DSet010"),
     "dataElements": ids("Crp0DEl0001", "Crp0DEl0000"), "indicators": ids("Crp0Ind0000"), "showRowTotals": True, "disableDataElementAutoGroup": True,
     "displayOptions": "{\"pivotMode\":\"n/a\"}", "translations": tr(NAME="Section (fr)", DESCRIPTION="décrite"),
     "attributeValues": [{"attribute": ref("Crp0Attr006"), "value": "sec"}]},
    {"id": "Crp0Sect002", "name": "Corpus section 2", "sortOrder": 2, "dataSet": ref("Crp0DSet010")}],
  "programs": [
    {"id": P, "name": "Corpus tracker program", "shortName": "CTP", "programType": "WITH_REGISTRATION", "trackedEntityType": ref("Crp0TETy001"),
     "sharing": sh(0, "rw"), "translations": tr(NAME="Programme (fr)"), "programStages": ids(S, "Crp0PStg002", "Crp0PStg003"),
     "programTrackedEntityAttributes": [{"id": "Crp0PTEA001", "trackedEntityAttribute": ref(A), "sortOrder": 1}]}],
  "programStages": [
    {"id": S, "name": "Corpus stage 1", "shortName": "CSt 1", "code": "CORPUS_STG", "description": "Stage \"one\"", "formName": "Stage form", "sortOrder": 1,
     "program": ref(P), "repeatable": True, "minDaysFromStart": 3, "standardInterval": 7, "periodType": "Monthly", "style": style, "featureType": "POINT",
     "validationStrategy": "ON_UPDATE_AND_INSERT", "enableUserAssignment": True, "executionDateLabel": "Seen on", "dueDateLabel": "Due on",
     "programStageLabel": "Visit kind", "eventLabel": "Visit", "eventsLabel": "Visits", "sharing": sh(0, "rw"),
     "translations": tr(NAME="Étape 1", EXECUTION_DATE_LABEL="Vu le", DUE_DATE_LABEL="Dû le", PROGRAM_STAGE_LABEL="Type", EVENT_LABEL="Visite", EVENTS_LABEL="Visites"),
     "attributeValues": [{"attribute": ref("Crp0Attr006"), "value": "st"}],
     "programStageSections": ids("Crp0PSSe001", "Crp0PSSe002"),
     "programStageDataElements": [{"id": "Crp0PSDE00%d" % i, "dataElement": ref("Crp0DEl000%d" % i), "sortOrder": i, "compulsory": i == 0,
                                   "displayInReports": True} for i in (0, 1)]},
    {"id": "Crp0PStg002", "name": "Corpus stage 2", "sortOrder": 2, "program": ref(P), "sharing": sh(2, "r-"), "dataEntryForm": ref("Crp0DEFm002")},
    {"id": "Crp0PStg003", "name": "Corpus stage 3", "sortOrder": 3, "program": ref(P), "sharing": sh(1)}],
  "programIndicators": [
    {"id": "Crp0PInd001", "name": "Corpus program indicator 1", "shortName": "CPI 1", "code": "CORPUS_PI", "description": "Counts \"events\"", "formName": "PI form",
     "program": ref(P), "expression": "V{event_count}", "filter": "V{event_count} > 0", "aggregationType": "COUNT", "analyticsType": "EVENT",
     "decimals": 2, "displayInForm": True, "style": style, "sharing": sh(0), "translations": tr(NAME="Indicateur", SHORT_NAME="IP", FORM_NAME="IF"),
     "attributeValues": [{"attribute": ref("Crp0Attr006"), "value": "pi"}],
     "analyticsPeriodBoundaries": [{"id": "Crp0APBd001", "boundaryTarget": "EVENT_DATE", "analyticsPeriodBoundaryType": "AFTER_START_OF_REPORTING_PERIOD",
                                    "offsetPeriods": 1, "offsetPeriodType": "Monthly"}]},
    {"id": "Crp0PInd002", "name": "Corpus program indicator 2", "shortName": "CPI 2", "program": ref(P), "expression": "1",
     "analyticsType": "ENROLLMENT", "sharing": sh(3)}],
  "programIndicatorGroups": [
    {"id": "Crp0PIGr001", "name": "Corpus pi group 1", "shortName": "CPIG 1", "code": "CORPUS_PIG", "description": "Group", "sharing": sh(0),
     "programIndicators": ids("Crp0PInd001", "Crp0PInd002"), "translations": tr(NAME="Groupe IP")},
    {"id": "Crp0PIGr002", "name": "Corpus pi group 2", "sharing": sh(1)}],
  "programStageSections": [
    {"id": "Crp0PSSe001", "name": "Corpus stage section 1", "code": "CORPUS_PSS", "description": "Section", "formName": "PSS form", "sortOrder": 1,
     "programStage": ref(S), "dataElements": ids("Crp0DEl0001", "Crp0DEl0000"), "programIndicators": ids("Crp0PInd001"), "style": style,
     "renderType": {"DESKTOP": {"type": "LISTING"}, "MOBILE": {"type": "SEQUENTIAL"}}, "translations": tr(NAME="Section d'étape")},
    {"id": "Crp0PSSe002", "name": "Corpus stage section 2", "sortOrder": 2, "programStage": ref(S)}],
  "programSections": [
    {"id": "Crp0PSec001", "name": "Corpus program section 1", "shortName": "CPS 1", "code": "CORPUS_PS", "description": "Section", "sortOrder": 1,
     "program": ref(P), "trackedEntityAttributes": ids(A), "style": style, "renderType": {"DESKTOP": {"type": "MATRIX"}},
     "translations": tr(NAME="Section de programme")},
    {"id": "Crp0PSec002", "name": "Corpus program section 2", "sortOrder": 2, "program": ref(P)}],
  "programRuleVariables": [
    {"id": "Crp0PRVa001", "name": "corpus_var_1", "program": ref(P), "programStage": ref(S), "dataElement": ref("Crp0DEl0000"),
     "programRuleVariableSourceType": "DATAELEMENT_NEWEST_EVENT_PROGRAM_STAGE", "useCodeForOptionSet": True, "valueType": "TEXT"},
    {"id": "Crp0PRVa002", "name": "corpus_var_2", "program": ref(P), "trackedEntityAttribute": ref(A), "programRuleVariableSourceType": "TEI_ATTRIBUTE",
     "valueType": "TEXT"}],
  "programRules": [
    {"id": "Crp0PRul001", "name": "Corpus rule 1", "code": "CORPUS_RULE", "description": "If \"so\"", "program": ref(P), "programStage": ref(S), "priority": 1,
     "condition": "true && 1 < 2", "translations": tr(NAME="Règle"), "programRuleActions": ids("Crp0PRAc001", "Crp0PRAc002", "Crp0PRAc003")},
    {"id": "Crp0PRul002", "name": "Corpus rule 2", "program": ref(P), "condition": "false"}],
  "programRuleActions": [
    {"id": "Crp0PRAc001", "programRule": ref("Crp0PRul001"), "programRuleActionType": "SHOWWARNING", "content": "Careful", "data": "'x'",
     "dataElement": ref("Crp0DEl0000"), "translations": tr(CONTENT="Attention")},
    {"id": "Crp0PRAc002", "programRule": ref("Crp0PRul001"), "programRuleActionType": "HIDESECTION", "programStageSection": ref("Crp0PSSe001")},
    {"id": "Crp0PRAc003", "programRule": ref("Crp0PRul001"), "programRuleActionType": "ASSIGN", "trackedEntityAttribute": ref(A), "data": "1 + 1"}],
  "relationshipTypes": [
    {"id": "Crp0RTyp001", "name": "Corpus relationship type 1", "code": "CORPUS_RT", "description": "From & to", "bidirectional": True, "fromToName": "Parent of",
     "toFromName": "Child of", "sharing": sh(0, "rw"), "translations": tr(NAME="Relation", RELATIONSHIP_FROM_TO_NAME="Parent de", RELATIONSHIP_TO_FROM_NAME="Enfant de"),
     "attributeValues": [{"attribute": ref("Crp0Attr006"), "value": "rt"}],
     "fromConstraint": {"relationshipEntity": "TRACKED_ENTITY_INSTANCE", "trackedEntityType": ref("Crp0TETy001"), "trackerDataView": {"attributes": [A], "dataElements": []}},
     "toConstraint": {"relationshipEntity": "PROGRAM_STAGE_INSTANCE", "programStage": ref(S)}},
    {"id": "Crp0RTyp002", "name": "Corpus relationship type 2", "fromToName": "Knows", "sharing": sh(1),
     "fromConstraint": {"relationshipEntity": "TRACKED_ENTITY_INSTANCE", "trackedEntityType": ref("Crp0TETy002")},
     "toConstraint": {"relationshipEntity": "TRACKED_ENTITY_INSTANCE", "trackedEntityType": ref("Crp0TETy001")}}],
}
print(json.dumps(m))
PY
)
# Java cannot replace a program rule that has actions: only on the first run
if ! curl -sf "${auth[@]}" "$java/api/programRules/Crp0PRul001" -o /dev/null; then
  post "$programs"
  # the import loses this reference to an object created with it
  curl -sf "${auth[@]}" -H 'Content-Type: application/json-patch+json' -X PATCH "$java/api/programStageSections/Crp0PSSe001" \
    -d '[{"op":"add","path":"/programIndicators","value":[{"id":"Crp0PInd001"}]}]' -o /dev/null -w "%{http_code}\n"
fi

# Programs and tracked entity attributes (corpus/phase2/programs-attributes*.jsonl): a tracker
# program and an attribute with everything set, programs with each kind of sharing, and an attribute with a trigram index made by Java's own job.
trackers=$(python3 - <<'PY'
import json
def sh(public, user=None, group=None):
    return {"public": public, "users": {"Crp0User001": {"id": "Crp0User001", "access": user}} if user else {},
            "userGroups": {"Crp0Grp0001": {"id": "Crp0Grp0001", "access": group}} if group else {}}
def tr(**kv): return [{"property": k, "locale": "fr", "value": v} for k, v in kv.items()]
ref = lambda i: {"id": i}
ids = lambda *a: [ref(i) for i in a]
style = {"color": "#00ff00", "icon": "corpus_program"}
labels = {n: "Corpus " + n for n in ("enrollmentDateLabel", "incidentDateLabel", "enrollmentLabel", "enrollmentsLabel", "followUpLabel", "orgUnitLabel",
          "relationshipLabel", "relationshipsLabel", "noteLabel", "notesLabel", "trackedEntityAttributeLabel", "trackedEntityAttributesLabel",
          "programStageLabel", "programStagesLabel", "eventLabel", "eventsLabel")}
def key(n): return "".join("_" + c if c.isupper() else c.upper() for c in n)
m = {
  "attributes": [{"id": "Crp0Attr007", "name": "Corpus tracker attribute", "valueType": "TEXT", "programAttribute": True,
                  "trackedEntityAttributeAttribute": True, "sharing": sh("r-------")}],
  "trackedEntityAttributes": [
    {"id": "Crp0TEA0010", "name": "Corpus full attribute", "shortName": "CFA", "code": "CORPUS_TEA", "description": "All \"set\"", "formName": "Attribute form",
     "valueType": "TEXT", "aggregationType": "NONE", "inherit": True, "optionSet": None, "displayOnVisitSchedule": True, "sortOrderInVisitSchedule": 3,
     "displayInListNoProgram": True, "sortOrderInListNoProgram": 4, "unique": True, "orgunitScope": True, "generated": True, "pattern": "SEQUENTIAL(###)",
     "fieldMask": "\\d{3}", "style": style, "skipSynchronization": True, "minCharactersToSearch": 2, "preferredSearchOperator": "EQ",
     "blockedSearchOperators": ["LIKE", "SW"], "trigramIndexable": True, "sharing": sh("r-------"),
     "translations": tr(NAME="Attribut complet", SHORT_NAME="AC", DESCRIPTION="tout", FORM_NAME="Formulaire"),
     "attributeValues": [{"attribute": ref("Crp0Attr007"), "value": "tea"}]},
    {"id": "Crp0TEA0011", "name": "Corpus user attribute", "shortName": "CUA", "valueType": "NUMBER", "aggregationType": "SUM",
     "trigramIndexable": False, "sharing": sh("--------", user="r-------")},
    {"id": "Crp0TEA0012", "name": "Corpus group attribute", "shortName": "CGA", "valueType": "DATE", "aggregationType": "NONE",
     "sharing": sh("--------", group="rw------")}],
  "programs": [
    dict(labels, **{"id": "Crp0Prog011", "name": "Corpus full program", "shortName": "CFP", "code": "CORPUS_PROG", "description": "All \"set\" & <more>",
     "formName": "Program form", "version": 4, "programType": "WITH_REGISTRATION", "trackedEntityType": ref("Crp0TETy001"),
     "displayIncidentDate": True, "ignoreOverdueEvents": True, "onlyEnrollOnce": True, "selectEnrollmentDatesInFuture": True,
     "selectIncidentDatesInFuture": True, "relatedProgram": ref("Crp0Prog010"), "dataEntryForm": ref("Crp0DEFm001"), "style": style,
     "categoryCombo": ref("Crp0CCmb002"), "skipOffline": True, "displayFrontPageList": True, "useFirstStageDuringRegistration": True,
     "featureType": "POINT", "expiryDays": 5, "expiryPeriodType": "Monthly", "completeEventsExpiryDays": 6, "openDaysAfterCoEndDate": 7,
     "minAttributesRequiredToSearch": 2, "maxTeiCountToReturn": 8, "accessLevel": "AUDITED", "enableChangeLog": True,
     "sharing": sh("rwrw----"), "organisationUnits": ids("Crp0OrgU001", "Crp0OrgU002"), "userRoles": ids("Crp0Role001"),
     "translations": tr(NAME="Programme complet", SHORT_NAME="PC", DESCRIPTION="décrit", FORM_NAME="Formulaire",
                        **{key(n): "Libellé " + n for n in labels}),
     "attributeValues": [{"attribute": ref("Crp0Attr007"), "value": "prog"}],
     "categoryMappings": [
       {"id": "Crp0PCMp00%d" % (i + 1), "categoryId": "Crp0Cat0003", "mappingName": "Mapping \"%d\"" % i,
        "optionMappings": [{"optionId": "Crp0COpt010", "filter": "1 < 2"}, {"optionId": "Crp0COpt011"}] if i == 0 else []} for i in range(3)],
     "programTrackedEntityAttributes": [
       {"id": "Crp0PTEA011", "trackedEntityAttribute": ref("Crp0TEA0010"), "sortOrder": 1, "displayInList": True, "mandatory": True,
        "allowFutureDate": True, "searchable": True, "renderOptionsAsRadio": True,
        "renderType": {"DESKTOP": {"type": "DROPDOWN"}, "MOBILE": {"type": "AUTOCOMPLETE"}}},
       {"id": "Crp0PTEA012", "trackedEntityAttribute": ref("Crp0TEA0011"), "sortOrder": 2}]}),
    {"id": "Crp0Prog012", "name": "Corpus event program", "shortName": "CEP", "programType": "WITHOUT_REGISTRATION", "sharing": sh("--rw----"),
     "translations": tr(NAME="Programme d'événements")},
    {"id": "Crp0Prog013", "name": "Corpus metadata only program", "shortName": "CMOP", "programType": "WITHOUT_REGISTRATION", "sharing": sh("r-------")},
    {"id": "Crp0Prog014", "name": "Corpus user data program", "shortName": "CUDP", "programType": "WITHOUT_REGISTRATION",
     "sharing": sh("--------", user="--r-----")},
    {"id": "Crp0Prog015", "name": "Corpus group data program", "shortName": "CGDP", "programType": "WITHOUT_REGISTRATION",
     "sharing": sh("--------", group="rwr-----")},
    {"id": "Crp0Prog016", "name": "Corpus private program", "shortName": "CPP", "programType": "WITHOUT_REGISTRATION", "sharing": sh("--------")}]}
print(json.dumps(m))
PY
)
if ! curl -sf "${auth[@]}" "$java/api/programs/Crp0Prog011" -o /dev/null; then
  post "$trackers"
fi
# The trigram index of Crp0TEA0010 (`trigramIndexed`), built by the job that does it in production
trigram() { curl -sf "${auth[@]}" "$java/api/trackedEntityAttributes/Crp0TEA0010?fields=trigramIndexed" | grep -q true; }
if ! trigram; then
  curl -sf "${auth[@]}" "$java/api/jobConfigurations/Crp0JobTrg1" -o /dev/null || curl -sf "${auth[@]}" -H 'Content-Type: application/json' \
    -X POST "$java/api/jobConfigurations" -o /dev/null -w "%{http_code}\n" \
    -d '{"id":"Crp0JobTrg1","name":"Corpus trigram index","jobType":"TRACKER_TRIGRAM_INDEX_MAINTENANCE","cronExpression":"0 0 3 ? * *","jobParameters":{}}'
  curl -sf "${auth[@]}" -X POST "$java/api/jobConfigurations/Crp0JobTrg1/execute" -o /dev/null -w "%{http_code}\n"
  for _ in $(seq 60); do trigram && break; sleep 1; done
  trigram || { echo "no trigram index" >&2; exit 1; }
fi

# Predictors, data entry forms, data approval, notification templates, external map layers and
# validation rule groups (corpus/phase2/planning-types*.jsonl): one object of each kind with
# everything set and one nearly empty.
planning=$(python3 - <<'PY'
import json
def sh(public, user=None, group=None):
    return {"public": public, "users": {"Crp0User001": {"id": "Crp0User001", "access": user}} if user else {},
            "userGroups": {"Crp0Grp0001": {"id": "Crp0Grp0001", "access": group}} if group else {}}
def tr(**kv): return [{"property": k, "locale": "fr", "value": v} for k, v in kv.items()]
ref = lambda i: {"id": i}
ids = lambda *a: [ref(i) for i in a]
expr = lambda e, d, **kv: dict({"expression": e, "description": d, "missingValueStrategy": "NEVER_SKIP", "slidingWindow": False}, **kv)
m = {
  "predictors": [
    {"id": "Crp0Pred001", "name": "Corpus predictor 1", "shortName": "CPr 1", "code": "CORPUS_PRED", "description": "Predicts \"more\"",
     "generator": expr("#{Crp0DEl0000} * 1.1", "Generator", translations=tr(DESCRIPTION="Générateur"), slidingWindow=True),
     "sampleSkipTest": expr("#{Crp0DEl0000} < 1", "Skip", missingValueStrategy="SKIP_IF_ALL_VALUES_MISSING"),
     "output": ref("Crp0DEl0001"), "periodType": "Monthly", "organisationUnitDescendants": "SELECTED", "sequentialSampleCount": 3, "annualSampleCount": 2,
     "sequentialSkipCount": 1, "organisationUnitLevels": ids("Crp0OULv001", "Crp0OULv002"), "predictorGroups": [], "translations": tr(NAME="Prédicteur", SHORT_NAME="Préd", DESCRIPTION="décrit")},
    {"id": "Crp0Pred002", "name": "Corpus predictor 2", "shortName": "CPr 2", "generator": expr("1", "One"), "output": ref("Crp0DEl0001"),
     "periodType": "Weekly", "organisationUnitDescendants": "DESCENDANTS", "sequentialSampleCount": 0, "annualSampleCount": 0, "organisationUnitLevels": [], "predictorGroups": []}],
  "predictorGroups": [
    {"id": "Crp0PrGr001", "name": "Corpus predictor group 1", "code": "CORPUS_PRG", "description": "Group", "predictors": ids("Crp0Pred001", "Crp0Pred002"),
     "sharing": sh("r-------"), "translations": tr(NAME="Groupe de prédicteurs")},
    {"id": "Crp0PrGr002", "name": "Corpus predictor group 2", "sharing": sh("--------")}],
  "dataApprovalLevels": [
    {"id": "Crp0DALv001", "name": "Corpus approval level 1", "code": "CORPUS_DAL", "level": 1, "orgUnitLevel": 1, "sharing": sh("r-------"),
     "translations": tr(NAME="Niveau d'approbation")},
    {"id": "Crp0DALv002", "name": "Corpus approval level 2", "level": 2, "orgUnitLevel": 2, "sharing": sh("--------", user="r-------")}],
  "dataApprovalWorkflows": [
    {"id": "Crp0DAWf001", "name": "Corpus workflow 1", "code": "CORPUS_DAW", "periodType": "Monthly", "categoryCombo": ref("Crp0CCmb002"),
     "dataApprovalLevels": ids("Crp0DALv001", "Crp0DALv002"), "sharing": sh("r-------"), "translations": tr(NAME="Flux d'approbation")},
    {"id": "Crp0DAWf002", "name": "Corpus workflow 2", "periodType": "Weekly", "sharing": sh("--------")}],
  "dataSetNotificationTemplates": [
    {"id": "Crp0DSNT001", "name": "Corpus data set template 1", "code": "CORPUS_DSNT", "messageTemplate": "Data set V{data_set_name} \"done\"",
     "subjectTemplate": "Subject", "dataSetNotificationTrigger": "SCHEDULED_DAYS", "relativeScheduledDays": -2, "notificationRecipient": "USER_GROUP",
     "recipientUserGroup": ref("Crp0Grp0001"), "sendStrategy": "SINGLE_NOTIFICATION", "deliveryChannels": ["SMS", "EMAIL"],
     "notifyUsersInHierarchyOnly": True, "notifyParentOrganisationUnitOnly": False, "dataSets": ids("Crp0DSet010", "Crp0DSet011"),
     "translations": tr(NAME="Modèle", MESSAGE_TEMPLATE="Jeu terminé", SUBJECT_TEMPLATE="Sujet")},
    {"id": "Crp0DSNT002", "name": "Corpus data set template 2", "messageTemplate": "Done", "dataSetNotificationTrigger": "DATA_SET_COMPLETION",
     "notificationRecipient": "ORGANISATION_UNIT_CONTACT"}],
  "programNotificationTemplates": [
    {"id": "Crp0PNTm001", "name": "Corpus program template 1", "code": "CORPUS_PNT", "messageTemplate": "Program V{program_name} \"done\"",
     "subjectTemplate": "Subject", "notificationTrigger": "SCHEDULED_DAYS_DUE_DATE", "relativeScheduledDays": 3, "notificationRecipient": "USER_GROUP",
     "recipientUserGroup": ref("Crp0Grp0001"), "deliveryChannels": ["SMS", "EMAIL"], "notifyUsersInHierarchyOnly": True,
     "notifyParentOrganisationUnitOnly": True, "sendRepeatable": True, "translations": tr(NAME="Modèle", MESSAGE_TEMPLATE="Terminé", SUBJECT_TEMPLATE="Sujet")},
    {"id": "Crp0PNTm002", "name": "Corpus program template 2", "messageTemplate": "Done", "notificationTrigger": "COMPLETION",
     "notificationRecipient": "PROGRAM_ATTRIBUTE", "recipientProgramAttribute": ref("Crp0TEA0000")}],
  "externalMapLayers": [
    {"id": "Crp0EMLy001", "name": "Corpus map layer 1", "code": "CORPUS_EML", "description": "Layer \"one\"", "mapService": "WMS", "url": "https://example.org/wms?a=1&b=2",
     "attribution": "Corpus <maps>", "layers": "a,b", "imageFormat": "PNG", "mapLayerPosition": "BASEMAP", "legendSetUrl": "https://example.org/legend",
     "sharing": sh("r-------"), "translations": tr(NAME="Couche", DESCRIPTION="décrite", ATTRIBUTION="Cartes")},
    {"id": "Crp0EMLy002", "name": "Corpus map layer 2", "mapService": "XYZ", "url": "https://example.org/{z}/{x}/{y}", "imageFormat": "JPG",
     "mapLayerPosition": "OVERLAY", "sharing": sh("--------")}],
  "validationRules": [
    {"id": "Crp0VRul00%d" % i, "name": "Corpus validation rule %d" % i, "shortName": "CVR %d" % i, "operator": "less_than_or_equal_to", "importance": "HIGH",
     "periodType": "Monthly", "leftSide": expr("#{Crp0DEl0000}", "Left"), "rightSide": expr("10", "Right")} for i in (1, 2)],
  "validationRuleGroups": [
    {"id": "Crp0VRGr001", "name": "Corpus validation group 1", "code": "CORPUS_VRG", "description": "Group", "validationRules": ids("Crp0VRul001", "Crp0VRul002"),
     "sharing": sh("r-------"), "translations": tr(NAME="Groupe de validation")},
    {"id": "Crp0VRGr002", "name": "Corpus validation group 2", "sharing": sh("--------")}]}
print(json.dumps(m))
PY
)
post "$planning"

# Validation rules, validation notification templates, SQL views, documents and expression dimension
# items (corpus/phase2/rules-types*.jsonl).
rules=$(python3 - <<'PY'
import json
def sh(public, user=None):
    return {"public": public, "users": {"Crp0User001": {"id": "Crp0User001", "access": user}} if user else {}, "userGroups": {}}
def tr(**kv): return [{"property": k, "locale": "fr", "value": v} for k, v in kv.items()]
ref = lambda i: {"id": i}
expr = lambda e, d, **kv: dict({"expression": e, "description": d, "missingValueStrategy": "NEVER_SKIP", "slidingWindow": False}, **kv)
m = {
  "validationRules": [
    {"id": "Crp0VRul003", "name": "Corpus validation rule 3", "shortName": "CVR 3", "code": "CORPUS_VRUL", "description": "Checks \"more\"",
     "instruction": "Look <again>", "operator": "compulsory_pair", "importance": "LOW", "periodType": "Weekly", "skipFormValidation": True,
     "organisationUnitLevels": [2, 1], "leftSide": expr("#{Crp0DEl0000}", "Left", translations=tr(DESCRIPTION="Gauche"), slidingWindow=True),
     "rightSide": expr("#{Crp0DEl0001}", "Right", missingValueStrategy="SKIP_IF_ANY_VALUE_MISSING"),
     "aggregateExportCategoryOptionCombo": "abc", "aggregateExportAttributeOptionCombo": "def", "sharing": sh("r-------"),
     "translations": tr(NAME="Règle", SHORT_NAME="Rgl", DESCRIPTION="décrite", INSTRUCTION="Regarder")},
    {"id": "Crp0VRul004", "name": "Corpus validation rule 4", "shortName": "CVR 4", "operator": "not_equal_to", "importance": "MEDIUM",
     "periodType": "Yearly", "leftSide": expr("1", "Left"), "rightSide": expr("2", "Right"), "sharing": sh("--------", user="r-------")}],
  "validationNotificationTemplates": [
    {"id": "Crp0VNTm001", "name": "Corpus validation template 1", "code": "CORPUS_VNT", "messageTemplate": "Rule V{rule_name} \"broken\"",
     "subjectTemplate": "Subject", "notifyUsersInHierarchyOnly": True, "notifyParentOrganisationUnitOnly": False, "sendStrategy": "COLLECTIVE_SUMMARY",
     "validationRules": [ref("Crp0VRul003"), ref("Crp0VRul004")], "recipientUserGroups": [ref("Crp0Grp0001")],
     "translations": tr(NAME="Modèle", MESSAGE_TEMPLATE="Cassée", SUBJECT_TEMPLATE="Sujet")},
    {"id": "Crp0VNTm002", "name": "Corpus validation template 2", "messageTemplate": "Broken", "sendStrategy": "SINGLE_NOTIFICATION",
     "validationRules": [], "recipientUserGroups": []}],
  "sqlViews": [
    {"id": "Crp0SqlV001", "name": "Corpus SQL view 1", "code": "CORPUS_SQL", "description": "View \"one\"", "sqlQuery": "select uid, name from dataelement where name <> 'x'",
     "type": "QUERY", "cacheStrategy": "CACHE_1_HOUR", "sharing": sh("r-------")},
    {"id": "Crp0SqlV002", "name": "Corpus SQL view 2", "sqlQuery": "select 1 as one", "type": "VIEW", "cacheStrategy": "NO_CACHE", "sharing": sh("--------")}],
  "documents": [
    {"id": "Crp0Docm001", "name": "Corpus document 1", "code": "CORPUS_DOC", "url": "https://example.org/a?b=1&c=2", "external": True, "contentType": "text/html",
     "attachment": True, "attributeValues": [{"attribute": ref("Crp0Attr005"), "value": "2024-01-01"}], "sharing": sh("r-------"), "translations": tr(NAME="Document corpus")},
    {"id": "Crp0Docm002", "name": "Corpus document 2", "url": "https://example.org/b", "external": True, "attributeValues": [{"attribute": ref("Crp0Attr005"), "value": "2024-01-02"}], "sharing": sh("--------")}],
  "expressionDimensionItems": [
    {"id": "Crp0EDIt001", "name": "Corpus expression item 1", "shortName": "CEI 1", "code": "CORPUS_EDI", "description": "Item \"one\"", "expression": "#{Crp0DEl0000} + 1",
     "slidingWindow": True, "missingValueStrategy": "SKIP_IF_ALL_VALUES_MISSING", "sharing": sh("r-------"),
     "translations": tr(NAME="Élément", SHORT_NAME="Élt", DESCRIPTION="décrit")},
    {"id": "Crp0EDIt002", "name": "Corpus expression item 2", "shortName": "CEI 2", "expression": "1", "missingValueStrategy": "NEVER_SKIP", "sharing": sh("--------")}]}
print(json.dumps(m))
PY
)
post "$rules"

# GET /api/users: "corpusinvited" (Crp0User004), an invited, self registered and disabled user with a
# name that needs case folding, who has never logged in.
post '{"users":[{"id":"Crp0User004","username":"corpusinvited","password":"Corpus123!","firstName":"Åse",
                 "surname":"Example","email":"ASE@Example.org","phoneNumber":"123","invitation":true,
                 "selfRegistered":true,"disabled":true,"userRoles":[{"id":"Crp0Role001"}],
                 "organisationUnits":[{"id":"Crp0OrgU002"}]}]}'

# "corpusmanager" / "Corpus123!" (Crp0User005) reads users but is no superuser: its group manages
# the group of corpusbasic, it has all authorities of that user but not those of corpusme, and
# different organisation units to capture and view data (none to search: those for capture).
post '{"userRoles":[{"id":"Crp0Role005","name":"corpus manager role","authorities":["F_USER_VIEW","F_DATAVALUE_ADD"]}],
       "userGroups":[{"id":"Crp0Grp0004","name":"corpus managers","users":[{"id":"Crp0User005"}],
                      "managedGroups":[{"id":"Crp0Grp0001"},{"id":"Crp0Grp0002"}]}],
       "users":[{"id":"Crp0User005","username":"corpusmanager","password":"Corpus123!","firstName":"Corpus",
                 "surname":"Manager","userRoles":[{"id":"Crp0Role005"}],
                 "organisationUnits":[{"id":"Crp0OrgU002"}],"dataViewOrganisationUnits":[{"id":"Crp0OrgU003"}]}]}'

# Reports (corpus/phase2/reports-*.jsonl), one of them on a visualization.
reports=$(python3 - <<'PY'
import json
def sh(public, user=None):
    return {"public": public, "users": {"Crp0User001": {"id": "Crp0User001", "access": user}} if user else {}, "userGroups": {}}
def tr(**kv): return [{"property": k, "locale": "fr", "value": v} for k, v in kv.items()]
m = {
  "visualizations": [
    {"id": "Crp0Visu001", "name": "Corpus visualization 1", "type": "PIVOT_TABLE", "columns": [{"dimension": "dx", "items": [{"id": "Crp0DEl0000"}]}],
     "rows": [{"dimension": "pe", "items": [{"id": "LAST_12_MONTHS"}]}], "filters": [{"dimension": "ou", "items": [{"id": "USER_ORGUNIT"}]}],
     "sharing": sh("r-------"), "translations": tr(NAME="Visualisation")}],
  "reports": [
    {"id": "Crp0Rept001", "name": "Corpus report 1", "code": "CORPUS_REP", "type": "HTML", "designContent": "<p a=\"1\">&amp;</p>",
     "visualization": {"id": "Crp0Visu001"}, "cacheStrategy": "CACHE_1_HOUR", "relativePeriods": {"last3Months": True, "thisYear": True},
     "reportParams": {"reportingPeriod": True, "organisationUnit": True, "parentOrganisationUnit": True}, "sharing": sh("r-------"),
     "translations": tr(NAME="Rapport")},
    {"id": "Crp0Rept002", "name": "Corpus report 2", "type": "HTML", "designContent": "<html>é</html>", "cacheStrategy": "NO_CACHE", "sharing": sh("--------")},
    {"id": "Crp0Rept003", "name": "Corpus report 3", "type": "JASPER_JDBC", "reportParams": {"reportingPeriod": False, "organisationUnit": False},
     "relativePeriods": {"last52Weeks": True}, "sharing": sh("--------", user="r-------")}]}
print(json.dumps(m))
PY
)
post "$reports"

# Saved filters (corpus/phase2/filters-*.jsonl): event filters, tracked entity filters and program
# stage working lists, each with every criterion, with few, and with none.
filters=$(python3 - <<'PY'
import json
def sh(public, user=None):
    return {"public": public, "users": {"Crp0User001": {"id": "Crp0User001", "access": user}} if user else {}, "userGroups": {}}
def tr(**kv): return [{"property": k, "locale": "fr", "value": v} for k, v in kv.items()]
ref = lambda i: {"id": i}
relative = {"type": "RELATIVE", "startBuffer": -5, "endBuffer": 7, "period": "TODAY"}
absolute = {"type": "ABSOLUTE", "startDate": "2024-02-03", "endDate": "2024-03-04T05:06:07.008"}
data = [{"dataItem": "Crp0DEl0000", "ge": "1", "le": "20"}, {"dataItem": "Crp0DEl0001", "in": ["b", "a", "zz"], "like": "x\"y"},
        {"dataItem": "Crp0DEl0002", "dateFilter": absolute}, {"dataItem": "Crp0DEl0003", "null": True}]
attributes = [{"attribute": "Crp0TEA0000", "eq": "1", "gt": "0", "lt": "9"}, {"attribute": "Crp0TEA0001", "sw": "a", "ew": "b", "in": ["2", "1"]},
              {"attribute": "Crp0TEA0000", "dateFilter": relative}]
m = {
  "eventFilters": [
    {"id": "Crp0EvFi001", "name": "Corpus event filter 1", "description": "Filter \"one\"", "program": "Crp0Prog010", "programStage": "Crp0PStg001",
     "eventQueryCriteria": {"followUp": True, "organisationUnit": "Crp0OrgU001", "ouMode": "SELECTED", "assignedUserMode": "PROVIDED",
       "assignedUsers": ["Crp0User002", "Crp0User001"], "order": "dueDate:asc", "displayColumnOrder": ["eventDate", "dueDate"], "dataFilters": data,
       "status": "ACTIVE", "eventDate": relative, "dueDate": absolute, "lastUpdatedDate": relative, "completedDate": absolute},
     "sharing": sh("r-------"), "translations": tr(NAME="Filtre", DESCRIPTION="décrit")},
    {"id": "Crp0EvFi002", "name": "Corpus event filter 2", "program": "Crp0Prog010", "eventQueryCriteria": {}, "sharing": sh("--------")},
    {"id": "Crp0EvFi003", "name": "Corpus event filter 3", "program": "Crp0Prog010", "sharing": sh("--------", user="r-------")}],
  "trackedEntityInstanceFilters": [
    {"id": "Crp0TEFi001", "name": "Corpus entity filter 1", "code": "CORPUS_TEF", "description": "Filter \"one\"", "program": ref("Crp0Prog010"),
     "sortOrder": 2, "style": {"color": "#fff", "icon": "star"},
     "eventFilters": [{"programStage": "Crp0PStg001", "eventStatus": "SCHEDULE", "eventCreatedPeriod": {"periodFrom": -3, "periodTo": 4},
                       "assignedUserMode": "PROVIDED", "assignedUsers": ["Crp0User002", "Crp0User001"]}, {"programStage": "Crp0PStg001"}],
     "entityQueryCriteria": {"programStage": "Crp0PStg001", "followUp": False, "organisationUnit": "Crp0OrgU001", "ouMode": "SELECTED",
       "assignedUserMode": "CURRENT", "order": "a:desc", "displayColumnOrder": ["b", "a"], "eventStatus": "COMPLETED", "enrollmentStatus": "ACTIVE",
       "eventDate": absolute, "lastUpdatedDate": relative, "enrollmentIncidentDate": relative, "enrollmentCreatedDate": relative,
       "attributeValueFilters": attributes},
     "sharing": sh("r-------"), "translations": tr(NAME="Filtre", DESCRIPTION="décrit")},
    {"id": "Crp0TEFi002", "name": "Corpus entity filter 2", "program": ref("Crp0Prog010"), "entityQueryCriteria": {"enrollmentCreatedDate": absolute}, "sharing": sh("--------")},
    {"id": "Crp0TEFi003", "name": "Corpus entity filter 3", "program": ref("Crp0Prog010"), "sharing": sh("--------", user="r-------")}],
  "programStageWorkingLists": [
    {"id": "Crp0PSWL001", "name": "Corpus working list 1", "code": "CORPUS_PSWL", "description": "List \"one\"", "program": ref("Crp0Prog010"),
     "programStage": ref("Crp0PStg001"),
     "programStageQueryCriteria": {"eventStatus": "ACTIVE", "eventCreatedAt": relative, "eventOccurredAt": absolute, "eventScheduledAt": relative,
       "enrollmentStatus": "COMPLETED", "enrolledAt": relative, "enrollmentOccurredAt": absolute, "order": "a:desc", "displayColumnOrder": ["w34", "a"],
       "orgUnit": "Crp0OrgU001", "ouMode": "SELECTED", "assignedUserMode": "PROVIDED", "assignedUsers": ["Crp0User002", "Crp0User001"],
       "dataFilters": data, "attributeValueFilters": attributes, "followUp": True},
     "sharing": sh("r-------"), "translations": tr(NAME="Liste", DESCRIPTION="décrite")},
    {"id": "Crp0PSWL002", "name": "Corpus working list 2", "program": ref("Crp0Prog010"), "programStage": ref("Crp0PStg001"),
     "programStageQueryCriteria": {}, "sharing": sh("--------")}]}
print(json.dumps(m))
PY
)
post "$filters"

# Dashboards (corpus/phase2/dashboards-*.jsonl) with an item of every kind, and an interpretation
# with a like (its id is random: only the counts on the dashboard items show it).
dashboards=$(python3 - <<'PY'
import json
def sh(public, user=None):
    return {"public": public, "users": {"Crp0User001": {"id": "Crp0User001", "access": user}} if user else {}, "userGroups": {}}
def tr(**kv): return [{"property": k, "locale": "fr", "value": v} for k, v in kv.items()]
ref = lambda i: {"id": i}
refs = lambda *i: [ref(x) for x in i]
at = lambda n: {"x": n, "y": n + 1, "width": 20, "height": 10}
m = {
  "maps": [{"id": "Crp0Map0001", "name": "Corpus map 1", "basemap": "none", "mapViews": [], "sharing": sh("r-------")}],
  "eventVisualizations": [{"id": "Crp0EVis001", "name": "Corpus event visualization 1", "type": "LINE_LIST", "program": ref("Crp0Prog010"),
                           "programStage": ref("Crp0PStg001"), "sharing": sh("--------")}],
  "dashboards": [
    {"id": "Crp0Dash001", "name": "Corpus dashboard 1", "code": "CORPUS_DASH", "description": "Board \"one\"", "restrictFilters": True,
     "allowedFilters": ["pe", "ou", "b"], "favorites": ["Crp0User001"],
     "layout": {"spacing": {"column": 5, "row": 6}, "columns": [{"index": 0, "span": 2}, {"index": 1}]},
     "itemConfig": {"insertHeight": 3, "insertPosition": "END"},
     "embedded": {"provider": "SUPERSET", "id": "abc-1", "options": {"hideTab": True, "filters": {"visible": True}},
                  "security": {"restrictOrgUnitHierarchy": True}},
     "dashboardItems": [
       {"id": "Crp0DIt0001", "visualization": ref("Crp0Visu001"), "shape": "DOUBLE_WIDTH", **at(1)},
       {"id": "Crp0DIt0002", "eventVisualization": ref("Crp0EVis001"), "shape": "NORMAL", **at(2)},
       {"id": "Crp0DIt0003", "map": ref("Crp0Map0001"), **at(3)},
       {"id": "Crp0DIt0004", "text": "Text \"four\" é", "translations": tr(TEXT="Texte"), **at(4)},
       {"id": "Crp0DIt0005", "users": refs("Crp0User002", "Crp0User001")},
       {"id": "Crp0DIt0006", "reports": refs("Crp0Rept002", "Crp0Rept001"), "shape": "FULL_WIDTH"},
       {"id": "Crp0DIt0007", "resources": refs("Crp0Docm001")},
       {"id": "Crp0DIt0008", "messages": True},
       {"id": "Crp0DIt0009", "appKey": "corpus-app", "code": "CORPUS_ITEM"}],
     "sharing": sh("r-------"), "translations": tr(NAME="Tableau", DESCRIPTION="décrit")},
    {"id": "Crp0Dash002", "name": "Corpus dashboard 2", "layout": {}, "itemConfig": {}, "embedded": {}, "sharing": sh("--------")},
    {"id": "Crp0Dash003", "name": "Corpus dashboard 3", "dashboardItems": [{"id": "Crp0DIt0010", "text": "x"}], "sharing": sh("--------", user="r-------")}]}
print(json.dumps(m))
PY
)
post "$dashboards"
if ! curl -sf "${auth[@]}" "$java/api/visualizations/Crp0Visu001?fields=interpretations" | grep -q '"id"'; then
  location=$(curl -sf "${auth[@]}" -H 'Content-Type: text/plain' -X POST -d 'corpus interpretation' \
    -D - -o /dev/null "$java/api/interpretations/visualization/Crp0Visu001" | tr -d '\r' | sed -n 's/^[Ll]ocation: *//p')
  curl -sf "${auth[@]}" -X POST "$java/api/interpretations/${location##*/}/like" -o /dev/null -w "%{http_code}\n"
fi
