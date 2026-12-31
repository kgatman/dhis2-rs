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
