# Port status

_Read this first at the start of every session; update it at the end._

- **Last updated:** 2026-12-31 (session 4)
- **Java reference:** dhis2-core `f99d51165f` (2.44-SNAPSHOT, 2026-12-30), pinned in `ci/dhis2-core.ref`
- **Current phase:** 2 (read-only metadata). Slices 1–3 (`/api/system/{uid,id,uuid}`,
  `/api/system/info` + the `fields=` engine, the `/api/me` authorities and settings sub-resources)
  and slice 4 (`/api/schemas`, `/{type}`, `/{type}/{property}`) are `rust`. Slice 5 (the Gist
  engine: `/api/constants` via the Gist bridge and `/api/constants/gist`) is routed to Rust for
  all users with a known session identity (ADR 0009).
  Slices 6–7 (`GET /api/{type}/{uid}` and the remaining `GET /api/{type}` lists for 15 types)
  are routed to Rust as well. All of them are `rust`.
- **CI:** GitHub `kgatman/dhis2-rs`. `ci` and `e2e-through-gateway` run on pull requests and
  `main`. Beside the e2e suite, `ci/e2e/compare-java.sh` replays the phase-2 corpus and the
  session-switching steps against Java, and fails when a route in `config/routes.toml` got no
  answer from Rust: a green e2e suite alone does not show that Rust was used. `compare-writes.sh`
  does the writes, in five parts, and everything newer. Eight jobs at the same time, each with its own server.
  Java orders the members of its JSON objects differently from one start to the next, so a comparison must not
  require their order.

## Ledger

| Inventory | Total | `java` | `rust-shadow` | `rust` |
|---|---:|---:|---:|---:|
| Endpoint rows (method × path), `docs/inventory/endpoints.csv` | 3103 | 1660 | 0 | 1443 |
| — distinct handler methods | 770 | 747 | 0 | 23 |
| — controllers | 196 | 196 | 0 | 0 |
| Job types, `docs/inventory/jobs.csv` | 43 | 43 | 0 | 0 |
| Config keys read by Rust, `docs/inventory/config-keys.csv` | 194 | — | — | 194 loadable |
| Tables present after migrations, `docs/inventory/tables.csv` | 310 | — | — | 0 read/written |

Regenerate the inventory with `tools/gen-inventory.sh`. CI fails if it is stale.

## Phase 2, slice 5 (session 2): the Gist engine, on `/api/constants`

- Finding: `AbstractFullReadOnlyController#getObjectList` hands most list requests to the **Gist
  engine** (`GistBridge`; the default `fields=id,displayName` qualifies), so `/api/{type}` lists
  are usually Gist responses (`"gist":true`, json-tree JSON, not Jackson). Only `fields=*`,
  presets, `query`, `paging=false` and the like use the metadata query engine.
- `dhis-inventory` now also writes `crates/dhis-schema/data/hibernate/hbm-entities.json`
  (table, id column, column/relation per property, from the `*.hbm.xml` files; drift-checked);
  all 1694 columns verified against the Java-migrated DB. JPA-mapped classes not covered yet.
- `dhis-schema`: typed registered schemas (`registered::by_singular/by_klass`), the extra
  `Property` members (readable, sortable, translatable, relation flags, gist preferences), and
  the mappings (`hibernate::entity`).
- `dhis_query::gist` (ADR 0008): filter/order parsing, `GistBridge` decision (14 cases checked
  against Java), planner/validator/SQL builder for list queries, json-tree output (fixtures from
  the server image: `tools/gen-json-tree-fixtures.sh`, 441 doubles), Spring's pager links.
  Supported: simple/translated/`href`/reference fields, presets but `:identifiable`/`:nameable`,
  filters and orders on simple persisted properties, paging/totals/links, `headless`, `unwrap`,
  `absoluteUrls`, `references`, `auto`, `locale`. Everything else and every Java error response
  falls back.
- `dhis-web`: `metadata_controller` (generic, types listed in `GIST_TYPES`: `constant`), Spring
  binding of the Gist/list parameters (repeated string parameters joined with commas, other
  types strict). `dhis-auth`: `Probe::AuthoritiesAndSettings` (the translation locale is the
  session's `keyDbLocale`); at once on a session, sequential for basic auth (ADR 0006).
- Fixtures (`corpus/phase2/setup.sh`): 60 constants with codes, descriptions, translations and
  four sharing patterns, a user group, and a superuser `corpussuper` with database locale `fr`.
- Evidence: `corpus/phase2/constants.jsonl` **244/244** through rust routes (157 answered by
  Rust, the rest fall back by design: unported features, non-superusers, Java errors); full
  phase-2 corpus **1046/1046**; shadow **163 match / 0 mismatch**.
- Latency (release, session cookie, p95 Java vs Rust): `/api/constants` 2.4 vs 2.8 ms, 60 rows
  with 5 fields 2.7 vs 2.8, `/gist?fields=id,name` 1.9 vs 2.3, `/gist` (all fields) 2.2 vs 3.1,
  filtered+ordered page with total 8.3 vs 3.3 (G7).
- Then (same session, decided with the owner): **session identity records** (ADR 0009). Java
  fixes a session's user id and group ids at login (measured: a removed group member's old
  session still reads the group's objects); the gateway records them when it sees a session
  created (database lookup for basic auth, `/api/me` right after other logins) and drops them on
  impersonation, account creation and logout paths. Rust then applies the sharing filter
  (`JpaQueryUtils.generateHqlQueryForSharingCheck`) and the type's `READ` authorities.
  Native sessions were ruled out before cutover: Java keeps sessions in Tomcat memory.
- The mapping generator now also records collection joins (table, key and element columns; 225
  checked against the DB). `dhis_db::users::identity_by_username` is built from them.
- Evidence: corpus 259/259 with a non-superuser (basic auth) served by Rust; through the gateway
  on cookie sessions (form login and basic-auth-created sessions) served by Rust and equal to
  Java on the same session, including the stale-group case (old session 45 rows, new 30);
  sessions unknown to the gateway fall back and match. Latency, non-superuser cookie session, p95
  Java vs Rust: `/api/constants` 3.3 vs 3.1 ms, `/gist?fields=id,name` 2.8 vs 2.7, filtered page
  with total 3.5 vs 3.5; basic auth ~70 ms on both (password hashing).
- Routes `rust` in `config/routes.toml`.
- Then: **14 more types** on the same handlers (`GIST_TYPES`: dataElement, dataElementGroup,
  option, optionSet, legendSet, categoryOption, category, categoryCombo, indicator,
  indicatorType, organisationUnit, organisationUnitGroup, userGroup, userRole; their controllers
  were checked for list-hook overrides). Needed: **JPA-annotated entities** in the generated
  mappings (44 classes; fields, `@MappedSuperclass` chains, embedded `TranslationProperty`,
  `@JoinTable`/`mappedBy`/`@JoinColumn` collections, enums, secondary-table join columns,
  composite ids), hbm enum types, and in the planner: collection `size`/`ids`/`idObjects`
  (join tables, one-to-many, element collections; sharing-filtered items), required references
  as Hibernate's inner join, the Gist default order (`option`), `date` columns, enums stored by
  name. The SQL forms were taken from Hibernate's own statements (PostgreSQL statement log).
  All 2549 mapped columns verified against the DB; mapping not-null flags are not reliable (8
  differ from the DB), so nothing relies on them.
- Fixtures: option sets, a legend set, categories/combo, 12 data elements, groups, indicators,
  an org unit tree. Evidence: `corpus/phase2/gist-types.jsonl` **226/226**, with the constants
  corpus 485/485 (345 answered by Rust).
- Then: **JSONB values** (`dhis_core_model::jsonb`): `Sharing`, translation sets (Java
  `HashSet` order via `Translation#hashCode`, `java::hash::hash_order`; JPA's
  `TranslationProperty` wrapper), `AttributeValues`, read as DHIS2's Hibernate JSON types read
  them. Fixtures from DHIS2's own classes on the server image (`tools/gen-jsonb-fixtures.sh`, 88
  values incl. resizes and invalid locales). Findings: a stored access entry's `displayName` is
  never read (read-only for Jackson), unknown sharing members are ignored, invalid translation
  locales fail the request in Java. Corpus 539/539.
- Then: **nested fields of references** (`categoryCombo[id,name]`, `lastUpdatedBy.username`): one
  inner join per referenced property, as Hibernate renders the implicit joins (so rows whose
  reference is null drop out of the page but not of the total: Java's behaviour); nested
  `displayName` reproduces Java's bug of translating from the **root** object's columns; nested
  `href`; members grouped as json-tree's layout tree does; the referenced type's read access is
  checked (public `User` fields as Java lists them). Full phase-2 corpus **1364/1364**.
- Not yet (fall back): nested filters/orders, collection item fields (`legendSets.name`),
  unwrapped nested fields, `style`, `valueTypeOptions`, `geometry`, enum filters, custom user types
  (`category.dataDimensionType`), secondary-table joins (`categoryOptionCombos`), `access`,
  `isEmpty`/`isNotEmpty`/`member`, nested fields.

## Phase 2, slice 7 (session 2): metadata lists past the Gist bridge

- `getObjectListInternal` for the requests `GistBridge` leaves to `QueryService` (`fields=*`,
  presets, collections, `access`, `query`, `paging=false`, ...) on the 15 types:
  `dhis_query::metadata` ports `splitFilters` (the `FILTER_PARTS` regex, checked in jshell),
  `DefaultQueryParser` (value parsing per type, operators), `Order.parse`,
  `DefaultQueryPlanner` (default order `name` ignoring case then `id`; anything the planner
  leaves to the in-memory engine goes to Java) and `JpaCriteriaQueryEngine` (translated orders
  through `jsonb_get_translated_value`, the JPA sharing predicate with its `'null'` checks).
  Rows are rendered by the `getObject` renderer (`metadata_object/list.rs`); the response is
  `StreamingJsonRoot` with `Pager` (`page` clamped, `pageCount`) and the `LinkService` page
  links (parameters in `HashMap` order, `URLEncoder` encoding).
- Supported filters: persisted simple root properties of type String, Integer, Double, Boolean
  and four enums whose `toString()` is checked to be `name()`; operators `eq`, `ieq`, `ne`
  family, comparisons, the `like`/`ilike` family, `in`, `!in`, `null`, `!null`; `rootJunction`;
  `query`. Everything else goes to Java: dates, nested paths, `token`, `empty`, collection sizes,
  attribute filters, `defaults=EXCLUDE`, `pageSize<1`, controller-specific parameters
  (`OrganisationUnitController` levels and hierarchy, `UserRoleController#canIssue`), any other
  parameter, and lower-casing that depends on the locale (non-ASCII, or `I`).
- Sharing for non-superusers uses the user's groups read from the database, as
  `getCurrentUserGroupInfo` does (not the session's groups).
- Mapping generator: `@SecondaryTable` key columns (`secondaryTables`), so
  `CategoryCombo#optionCombos` (an inverse many-to-one kept in `categorycombos_optioncombos`)
  is rendered; category combos no longer fall back on `fields=*`.
- Evidence: `corpus/phase2/metadata-lists.jsonl` **214/214** (15 types × 10 variants, 29
  operator cases, orders, paging and links, three users, and 14 cases that must fall back).
  Full phase-2 corpus **1863/1863**; 149 tests, clippy `-D warnings`, fmt and the inventory
  check pass.

## Phase 2, slice 6 (session 2): metadata objects (`GET /api/{type}/{uid}`)

- `AbstractFullReadOnlyController#getObject` for the 15 types (`metadata_object`): the entity is
  read with SQL from the mappings (sharing-filtered as `manager.get`: unreadable is a 404,
  E1005), turned into a field-filter tree in the order of the field filter's Jackson mapper and
  filtered by the ported `FieldPathHelper` (now over registered schemas; dynamic schemas added
  for `Sharing`, `UserAccess`, `UserGroupAccess`, `Access`, `AccessData`, `Translation`,
  `UserDto`).
- `tools/gen-jackson-properties.sh`: per class, the properties the field filter's copy of
  DHIS2's JSON mapper writes, in order (server image, JDK 21; getter-only properties follow the
  JVM's reflection order, R1).
- `dhis-acl`: `AclService#getAccess` / `canRead` ported (the `access` block; also usable by Gist).
- Values: users through `UserPropertyTransformer` (always the five fields, nulls written; `User`
  has no translations), reference ids, sharing with display names (`concat(firstname,' ',
  surname)`; group names translated), translations, attribute values (array form), display
  names via `getTranslation` (first match in the set's hash order, default trimmed only when
  translations exist), `href`, `access`.
- Found and fixed: the earlier field-filter port's `:nameable` preset wrongly included
  `lastUpdatedBy`.
- Then: **collections** (`json_agg` over the mapped join: lists by index column or `@OrderBy`,
  sets in load order since Java's own order is unspecified, measured; value collections, string
  sets in hash order, users through the transformer; collections not rendered here still work
  when empty), **per-class getters** read from the Java sources (`dimensionItem`,
  `dimensionItemType`, `legendSet`, `optionSetValue`, `isDefault`, `leaf`, `ancestors`, category
  dimension fields and `items`, indicator description translations, role `users`, ...),
  initial values of unmapped inherited fields, `EnumUserType` columns, null-only `style`,
  `valueTypeOptions` and geometries. The mapping generator now records list index/`@OrderBy`
  columns and element collections.
- Evidence: `corpus/phase2/metadata-objects.jsonl` **285/285**; all 15 types are rendered by
  Rust except legend sets with legends (embedded items), data element groups whose members
  disagree on aggregation type (Java picks an arbitrary member), and non-null `style`/geometry.
  Full phase-2 corpus **1649/1649**. diffcheck compares set-valued collections as sets.
- Java nondeterminism found: `LegendSet#legends` comes back in a different order on each request
  (diffcheck `unordered` rule).

## Delegated auth cost (session 2)

- `/api/me?fields=...` as the auth call cost 2.5–8 ms per Rust request (Java builds the whole
  `MeDto`), making small Rust responses 2–5 ms slower than Java at p95. The call is now a cheap
  probe chosen per route (`dhis_auth::delegated::Probe`, `dhis_web::auth_probe`):
  `/api/me/authorities` by default, `/api/me/settings` for the settings endpoints (0.4–0.7 ms).
  Still one Java request per Rust request (no caching, ADR 0004); ADR 0006 updated.
- Release build, session cookie, p95 Java vs Rust: `/api/system/uid` 0.8 vs 2.1 ms,
  `/api/me/authorities/ALL` 1.6 vs 2.1, `/api/me/settings` 0.7 vs 2.7, `/api/system/info` 3.7 vs
  3.4, `/api/schemas/dataElement` 2.8 vs 2.1, `/api/schemas` 36.5 vs 30.0. Remaining gap: G7.
- `/api/me/authorities` now returns Java's own order (the probe is that endpoint), so M2 is gone.
  `CurrentUser` no longer carries `id`/`username` (unused).
- Full phase-2 corpus **802/802** after the change.

## Phase 2, slice 4 (session 2): `/api/schemas`

- Ported `SchemaController#getSchemas`, `getSchema`, `getSchemaProperty` (JSON; XML and field
  transformers fall back; `validateSchema` stays on Java).
- **Registered schemas captured from Java** (ADR 0007): `tools/gen-registered-schemas.sh` records
  `/api/schemas` of the pinned build (116 schemas, Hibernate-derived values included) with a
  placeholder host; `dhis-query::json_tree` loads it as field-filter beans described by the
  dynamic schemas of `Schema`/`Property`/`Authority`/`GistPreferences` (generated with jshell).
  Refresh the capture whenever the ref moves.
- Measured Java quirks reproduced: links are request-dependent and written into shared objects;
  `getSchemaProperty` shows the last request's links (none since startup) → kept as per-schema
  state in Rust (deviation M3). `ApiVersionFilter` strips `/api/{28..44}/` before
  `getApiPath`, so versioned requests get unversioned links. Lookup is by exact singular name;
  properties by `Property#key()` (collection name for collections).
- Java reorders schemas (ties in `order`), `references` and `properties` on every restart
  (content identical): Rust serves the captured order (M4); diffcheck compares these arrays as sets
  (new `[[unordered]]` rule, reasons in `rules.toml`). diffcheck rule paths now ignore the API
  version like Java.
- `WebMessage` gained `errorCode` (after the listed properties, as Jackson orders it): 404s
  carry `E1005`.
- Evidence: `corpus/phase2/schemas.jsonl` **333/333** (all 116 types, fields variants, links with
  `X-Forwarded-*`, link-state sequences) against a Java restarted after the capture; full phase-2
  corpus **802/802** through `config/routes.toml`; shadow **1216 match / 0 mismatch**. One shadow-mode diffcheck run had 25 failures that did not
  reproduce in four later runs (output not kept).
- Latency (release build, session cookie, 60 requests): full list p95 Rust 33 ms vs Java 37 ms;
  small responses were 2–5 ms slower until the auth call was made cheap (see "Delegated auth
  cost").

## Phase 2, slice 3 (session 2): `/api/me` authorities and settings

- Ported `MeController#getAuthorities`, `hasAuthority`, `getSettings`, `getSetting`
  (`/api/me/{authorities,authorization}[/{authority}]`, `/api/me/settings[/{key}]`).
- **Session state from the delegated auth call** (ADR 0006): Java keeps user settings per session
  in memory (`SessionUserSettings`, stale after system-setting changes until the next
  authentication), so the auth call now requests `settings` too and Rust replays Java's own
  rendering, applying the `translate=true&locale=` override itself.
- `dhis-core-model`: `java::hash` (`HashSet<String>` iteration order, JDK 21 sizing; 158
  fixtures from the image, `tools/gen-hashset-fixtures.sh`), `locale` (port of
  `org.hisp.dhis.common.Locale`; fixes `Settings::as_locale`, which only lower-cased),
  `java::json` (Jackson's escaping and `Double.toString`, as a serde_json formatter),
  `java::string::trim`.
- **Latent bug fixed:** serde_json writes `\u001f`, Jackson `\u001F` (measured), so
  `/api/system/info` and `WebMessage` bodies with control characters differed. All Rust JSON now
  goes through the Jackson formatter.
- `dhis-web`: Spring's reflected-file-download header (`Content-Disposition:
  inline;filename=f.txt` for unsafe path extensions; safe list computed from the image's classes,
  `tools/gen-rfd-safe-extensions.sh`); `Params::string_set` (Spring `Set<String>` binding: one
  value is split at commas and trimmed, several are not).
- Gateway: Spring Security's `StrictHttpFirewall` rules and Tomcat's malformed-`%` check send
  requests Java rejects (400) to Java (`gateway::firewall`).
- Evidence: diffcheck `corpus/phase2/me.jsonl` **328/328** (admin, plus `corpusbasic` with stored
  settings from `setup.sh`); full phase-2 corpus **483/483**; shadow **197 match / 0 mismatch**.
  diffcheck rule paths now match whole segments (`/api/me` no longer covers `/api/metadata`); new
  rule: `lastUpdated` under `/api/me` (Java stamps it on every basic-auth login).
  Fallbacks by design: non-JSON `Accept`/q-values, setting keys without the `key` prefix that
  resolve to a stored key, keys that need JSON escaping (Java writes them raw or fails with 500).
- Deviation R1 (JDK 21 is the reference runtime). (M2, the tie order of `/api/me/authorities`,
  was removed once the auth call started returning Java's own set; see "Delegated auth cost".)

## Phase 2, slice 2 (session 2): `fields=` engine and `/api/system/info`

- `dhis-query`: `PropertyPath` + `fields=` parser (101 fixtures generated from Java's `Fields`),
  and the field-filter engine (port of `FieldPathHelper#apply` + the Jackson property filter):
  presets (`:all`, `:simple`, `:owner`, `:persisted`, `:identifiable`, `:nameable`), default
  expansion of complex/reference properties, exclusions, maps always expanded, output in
  serialisation order. Field transformers not ported yet (fall back).
- `dhis-schema`: `Schema`/`Property` model; descriptors are generated from Java
  (`tools/gen-dynamic-schemas.sh`; registered `/api/schemas` descriptors still to come).
- `dhis-core-model`: system/user settings (`LazySettings` semantics; 157 + 7 definitions generated
  by `tools/gen-settings.sh`), Java date formatting/time zone (`jiff`), Joda `getPrettyInterval`
  (JDK fixtures), time-zone display names generated with the server image's Java 21
  (`tools/gen-tz-names.sh`; they differ between JDK 17 and 27).
- `dhis-db`: system settings and `DatabaseInfo` reads.
- `/api/system/info`: native except the JVM/build snapshot, which is mirrored from Java
  (ADR 0005, decided with the owner). diffcheck `corpus/phase2/system-info.jsonl` **48/48**
  (superuser + non-superuser via `corpus/phase2/setup.sh`); full phase-2 corpus **132/132**;
  shadow **43 match / 0 mismatch**. Fallbacks: transformers, JSONP/XML, non-PostgreSQL analytics.
- diffcheck: `--host` so both servers see the same `Host` (`contextPath` depends on it).
- Server time zone follows the JDK's lookup (`TZ`, `/etc/timezone`, `/etc/localtime`, else
  **`GMT`**). Both container images have none of these, so Java reports `GMT` there (measured)
  and Rust now does too; tzdb is bundled like the JVM's.

## Phase 2, slice 1 (session 2): `/api/system/{uid,id,uuid}`

Tracer bullet that built the shared Web API layer every later endpoint reuses:

- `dhis-auth`: `CurrentUser`; authentication **delegated to Java** (`/api/me`), relaying Java's
  `Set-Cookie`s (Java creates a session per basic-auth request and refreshes `SESSION_EXPIRE`).
- `dhis-web`: Spring `Integer` binding (whitespace stripping, hex, Unicode digits; JDK messages,
  fixtures generated with jshell), `WebMessage`, security headers (`CspFilter` incl. the CORS
  whitelist in Java `HashSet` order), shallow ETag filter, conservative content negotiation.
- Gateway Rust pipeline: Java path normalisation, delegated auth, `JavaFallback` replay with
  counters (ADR 0004), Tomcat request-target and parameter-decoding checks (send Java-rejected
  requests to Java), empty reason phrase like Tomcat.
- Evidence: diffcheck `corpus/phase2/system-uid.jsonl` **84/84** against Java (67 answered by
  Rust); shadow **67 match / 0 mismatch**; raw request-target comparison (13 cases, 4 remaining
  gateway-level differences documented as G4/G6).
- Ledger: 5 rows `rust` (`e2e-through-gateway` green at `4ba1e23` with the routes flipped). Note that e2e no longer calls these endpoints, so the
  evidence is diffcheck + shadow.
- Local Java reference: `dev/java-local.sh start` (host JVM, PostGIS in Docker, :8081).

## Done in session 1

- Cargo workspace with every crate from the charter (`crates/*`), plus `dhis-config` (ADR 0001).
- `tools/inventory`: generates the four CSVs and `dhis-config`'s key table from the Java source
  (ADR 0003).
- `dhis-config`: `dhis.conf` loader matching Java: Latin-1 properties parsing, env
  substitution, DHIS2_HOME resolution, aliases, confidential map. Tested against
  `dhis-test-e2e/config/dhis2_home/dhis.conf`.
- `dhis-db`: pgjdbc-compatible URL parsing, Hikari-equivalent sqlx pool settings (lazy connect).
- `gateway`: transparent proxy plus route table with Java's path normalisation. Byte-level tests
  cover header case, Host, hop-by-hop, streaming, 502, versions and Rust dispatch (ADR 0002).
- `diffcheck`: corpus replay, rules that require reasons, structural JSON diff.
- CI: `ci.yml` (fmt, clippy, tests, inventory drift check); `e2e.yml` (builds Java at the pinned
  ref and runs `dhis-test-e2e` through the gateway, with an optional direct baseline).

## Done later in session 1

- Java image built locally at the pinned ref (`dhis2/core-dev:local`, Maven+Jib, 13 min).
- **Live cross-checks** (against Java at the pinned ref):
  - `tables.csv` vs `information_schema` of the Java-migrated DB: **309/309** after two fixes
    (tables created only inside `DO $$` blocks are now `conditional`; Flyway/PostGIS tables are
    listed).
  - `endpoints.csv` vs `/api/openapi.json`: 2462 common, **0 unexplained** rows. Fixing this
    found a generator bug (same-class overloads were dropped; +6 rows). The new `openapi` column
    marks 226 rows Spring routes but the docs hide (`@OpenApi.Ignore`/`@OpenApi.Filter`). 2
    OpenAPI-only paths are RouteController's overridden collection handlers, a docs artifact
    (to be confirmed with a live request).
- Gateway **shadow mode** (GET/HEAD only, Rust compared off the request path, no added latency).
- Phase-2 seed corpus `corpus/phase2/*.jsonl` (40 read-only cases).
- **e2e through the gateway: green.** Full `dhis-test-e2e` at the pinned ref, all routes to Java
  through the gateway: **589 run, 0 failures, 0 errors, 14 skipped**. The direct-to-Java baseline
  gives the identical result (589/0/0/14), so the gateway is transparent to the suite and there
  are no known upstream failures at this ref. Java saw the test container IP (`172.30.0.10`) on
  805 auth events. The single other IP is RouteTest's Java-to-itself call, which bypasses the
  gateway in both setups. Logs: `target/e2e/` (not committed).
- Gateway now exits on SIGTERM (it was killed with 137 on `docker stop`).

## Local e2e notes

- The e2e stack needs about 5.5 GB of Docker memory. On this machine (7.75 GB VM), stop other
  stacks for the run (about 25 min per run). `E2E_LOW_MEMORY=1` alone was not enough while
  ~5.5 GB was taken by other containers.
- Use a clone of dhis2-core at `ci/dhis2-core.ref` for `DHIS2_CORE_DIR`; Maven/compose write
  build output there. The `../dhis2-core` checkout stays untouched.

## Open problems / risks

1. **Non-controller surface is missing from `endpoints.csv`**: Spring Security filter chains
   (`/oauth2/*` authorization server, form login, logout, `/api/auth/login` filters), static
   resources and bundled apps in `dhis-web-server`. They need their own inventory pass (phase 7/8).
2. **Shared-DB cache coherence.** Java caches metadata in the Hibernate L2 cache (Ehcache) and
   Redis. Rust writes must invalidate them. Study `dhis-support-cache-invalidation` (Debezium) and
   Redis invalidation before any Rust write route is flipped (phase 3 blocker).
3. **Connection budget.** Java's pool (80) plus Rust's must fit Postgres `max_connections`.
   `dhis-db` has an override; this needs an operator-facing setting before phase 2 ships.
4. **IP-sensitive Java code sees the gateway IP** (deviation G1). This is fine in e2e thanks to
   the network-namespace wiring, but must be in deployment docs.
5. **diffcheck gaps**: no DB-row diff for writes, no snapshot/restore orchestration, no UID
   canonicalisation, no XML/CSV normalisers yet. Shadow mode covers reads.
6. **`dhis-test-e2e` upstream flakiness is unknown.** Run `e2e.yml` with `baseline: true` once to
   record which tests fail without the gateway.
7. **Delegated auth adds ~1–2 ms at p95** to the smallest Rust responses (one cheap Java request
   plus the proxy hop; deviation G7). Removed by native auth (phase 7).
9. **Latency evidence is informal** (owner decision, 2026-10-15: benchmarks after the porting
   work). The p95 figures in this file are one-off shell loops on a tiny local DB (Java on JDK
   17), not the charter's demo-DB comparison. To do later: a benchmark script with fixed
   endpoints and recorded environment, `docs/perf/latency.md` with history, and runs on the
   Sierra Leone demo DB before the cutover gate.
8. **Session identity records** (ADR 0009) depend on all traffic passing through one gateway and
   are lost on a gateway restart (those sessions fall back until their users log in again, G8).
   Token (PAT/OAuth2 bearer) requests always fall back on identity routes; supporting them needs
   the token's user (Java resolves it per request: a database lookup like basic auth).

## CSV and single properties

- For the 60 types whose lists are in Rust: the three Gist handlers as CSV (`/gist.csv` or `Accept:
  text/csv`), lists as CSV (`getObjectListCsv`) and `GET /{type}/{uid}/{property}`.
- The two kinds of CSV are written differently. Gist (`CsvBuilder`) trims, quotes only where it has to,
  writes the number of items for lists of several, and dates with the zone's offset. Lists (Jackson)
  quote every text longer than 24 characters or with a character up to the separator, leave fields out
  that are neither simple nor collections of objects, and are empty without rows, even of a header.
- A list as CSV never goes through the Gist bridge. Java orders the columns of a preset (`fields=*`)
  anew when it starts.
- Goes to Java: values that Java prints with their identity (`sharing`, `translations`), presets and
  attributes as columns of a list, every error (a page of HTML for a `.csv` path), several types in
  `Accept` with CSV among them, and presets for the `items` of a dimension, which Rust left empty
  before.
- `ci/e2e/compare-csv.py`: 11,706 of 11,706 equal, 9,440 answered by Rust, in about 20 seconds.

- Subscribing (`POST` and `DELETE /{type}/{uid}/subscriber`) is refused for all but five types, and
  Rust says so for the 76 others that need no authority. Compared as two users in `compare-csv.py`.

## Gist extras (session 3)

- New in `dhis_query::gist`: fields inside collections (`legendSets[id,name]`, `::pluck`,
  transposed into arrays of objects), `::member`, `::not-member`, `::isNotEmpty`, attribute uids
  as fields and filters, `access`, `style`, presets `:identifiable`/`:nameable`; filters on
  referenced objects and collections, by collection size, enum, date and in groups; orders by a
  property of a referenced object; collections kept in a `@SecondaryTable`.
- New routes for the 15 types: `/api/{type}/{uid}/gist` and `/api/{type}/{uid}/{property}/gist`
  (30 routes, `config/routes.toml`).
- Java behaviour found by measuring, and reproduced: the total is counted with the filters as
  given, not as planned (a bare collection or an attribute uid as filter is an error with
  `totalPages=true`; `reference.property` inner-joins in the count only); absolute URLs of a
  single object start with `null/api`; listing an owner's collection counts an empty one as 1.
- The mapping generator reads columns mapped on getters (`@Access(PROPERTY)`, e.g.
  `CategoryOptionCombo#name`), marked `getter`.
- Evidence: `corpus/phase2/gist-extras.jsonl` and `gist-objects.jsonl`, equal to the
  pinned Java in CI (212/212 and 322/322; a newer local image differs only in how `translations`
  is written, the known upstream change).
- Still answered by Java: access filters, paths of three segments (`categoryCombo.categories.id`),
  `attributeValues.attribute...` filters, collections of referenced objects, date arguments `now`
  or with a zone, `from` transformations, org unit tree/offline lists, CSV, and owner collections
  the user cannot see; plus requests Java answers with an error.

## Metadata-list extras (session 3)

- `dhis_query::metadata` splits filters as `DefaultQueryPlanner` does. In the database: dates,
  properties of referenced objects (inner joins, which also drop rows with `rootJunction=OR`),
  `null` on references, sizes and emptiness of collections, ids of collection items (`EXISTS`),
  `token`/`!token` (with translations), `identifiable`.
- `metadata::memory` is `InMemoryQueryEngine`: display names, attribute values, properties of
  collection items, filters through two different references, and everything when
  `rootJunction=OR` mixes both kinds. The compared values are selected and tested with
  `Operator#test`'s rules (a null passes `!eq`/`!in`/`!token`; strings compare by UTF-16 unit; a
  `Timestamp` never equals a `Date`, so `eq` on dates is always false and `ge` is `gt`). A page
  past the end returns the last object (`PagerUtils.pageCollection`).
- `defaults=EXCLUDE` on lists and single objects: default category objects are removed after
  paging (total and page size are not corrected), references to them are left out, or written as
  `{}` inside arrays.
- Evidence: `corpus/phase2/metadata-filters.jsonl` (826 cases), equal to the pinned Java in CI and locally
  (`dhis2/core-dev:latest`, newer than the pin); about 60 of the filter cases that Java accepts
  are still answered by Java:
  - names of users and of category option combos, `legends.*`, `userRoles` `users.*`,
    `displayFormName`, `access.*`, `sharing.*`;
  - dates with a zone or without leading zeros, enum and number properties in memory;
  - orders by computed or non-simple properties, and requests Java answers with an error.

## `/api/me` (session 3)

- `MeController#getCurrentUser` (`GET /api/me`): `me_controller::get_current_user` and
  `metadata_object/me.rs`. As in Java, the user, roles, groups and organisation units come from the
  database; the settings come from the session, and so does being a superuser for `programs`.
  Referenced objects use the object renderer, so nested fields (`organisationUnits[id,path]`)
  support what `/api/{type}/{uid}` does.
- `MeDto` is not an identifiable object: Java fills no `access`, `href` or sharing display names
  beneath it (measured).
- `impersonation`/`canImpersonate` depend on the session's authentication and the address Java
  sees. Only with `switch_user_feature.enabled` (off by default) does Rust ask Java for them: one
  extra `/api/me` call per request, so with the feature on `/api/me` is not cheaper than Java's.
  Native sessions (phase 7) remove it.
- Java remembers a user's groups for sharing filters and does not forget them when a metadata
  import adds the user to a group (seen locally: old answers until the next change through
  `/api/userGroups` or `/api/users`). Rust reads the groups from the database.
- Goes to Java: repeated or empty `settings[...]` keys, confidential settings, sessionless credentials (access tokens), nested properties the object
  renderer does not have (`patTokens[*]`), and errors.
- Evidence: `corpus/phase2/me-user.jsonl` (361 cases, four users; new fixture user `corpusme`),
  equal to Java locally; `ci/e2e/session-switch.py` now also reads `/api/me` after every step and
  impersonates a user. CI (PR #5): 361/361 equal on the pinned Java; in the e2e suite Rust
  answered 1,116 of 1,139 `GET /api/me` requests.

## Field transformers (session 3)

- `dhis_query::field_filter::select` now returns the include paths and the `Transforms`
  (`~size`, `~isEmpty`, `~isNotEmpty`, `~pluck(x)`, `~keyBy(x)`, `~rename(x)`; unknown names are
  ignored). Applied to the filtered tree by metadata objects and lists, `/api/me`,
  `/api/system/info` and `/api/schemas`.
- Rules kept from Java: each transformer of a field gets the original value; `rename` runs last and
  moves the member to the end; fields are visited in `HashMap<PropertyPath, _>` order, which
  decides the order of renamed members and whether a field beneath a renamed one is found
  (json-tree's `Text#hashCode`, the same in 1.9.5, the pinned version, and 1.15.0).
- `attributeValues` is raw JSON (`Node::Raw`): only `rename` has an effect.
- Fixed on the way: `attributeValues[attribute[name]]` lost the attribute's name on objects and
  lists; such requests then went to Java (ported since, see "Nested fields").
- Goes to Java: `~rename` without a name (an error there) and two transformed fields in the same
  hash bucket (their order depends on how another map was filled).
- Evidence: `corpus/phase2/field-transformers.jsonl` (738 cases), equal to the pinned Java in CI
  (PR #7). `~rename` without a name is not among them: Java answers it (500), and the JVM drops the
  message of exceptions it throws often, so two answers of Java can differ (the server of
  `ci/e2e/compare-java.sh` runs with `-XX:-OmitStackTraceInFastThrow` since session 4, after a
  `gist-extras` case had differed that way). diffcheck ignores member order, so the order of
  renamed members was compared byte by byte, once, locally.

## Nested fields (session 3)

- `metadata_object/nested.rs`: fields of references and collections at any depth, for objects and
  lists (`categoryCombo[name,categories[name]]`). One query per property and level for all rows.
- From Java: a referenced object is written whether or not the user can read it; `access` and the
  sharing display names are filled in at every depth; `href` only on the direct references of a
  single object, and in lists only on nested objects that are on the page themselves.
- `attributeValues[attribute[name,...]]` never writes `sharing`, `user`, `access` or `href`.
- An attribute id as a field (`fields=id,<attribute id>`) writes the value on the object itself,
  also when the id ends some other path (`foo[<attribute id>]`).
- Fixed on the way (Rust left these out before): the fields in `ancestors[...]` and
  `legendSet[...]`, and attribute ids as fields.
- Goes to Java: `href` two or more levels down in a single object, transformers inside
  `attributeValues[attribute[...]]`, `Category#items[...]`, GeoJSON attribute values, fields of
  objects nested in the nested objects of `/api/me`.
- Order of nested sets: depends on Hibernate's caches in Java (the same request changes order after
  a cache clear), so diffcheck compares them unordered on the paths listed in `rules.toml`.
- Evidence: `corpus/phase2/nested-fields.jsonl` (779 cases), equal to a local Java that is newer
  than the pinned one, with cold and with warm caches.

## Eleven more metadata types (session 4)

- `categoryOptionCombos`, `categoryOptionGroups`, `categoryOptionGroupSets`,
  `dataElementGroupSets`, `indicatorGroups`, `indicatorGroupSets`, `optionGroups`,
  `optionGroupSets`, `organisationUnitGroupSets`, `organisationUnitLevels` and `attributes` use the
  handlers of the first 15 types (`GIST_TYPES`, now 26; 55 new routes). None of their Java
  controllers overrides a read handler.
- `CategoryOptionCombo`: the reference to its category combo is kept in a secondary table
  (`gist::plan::foreign_key_sql`), its name is read through the getter (the stored name; without
  one the request goes to Java), and its access depends on its category options (`access` goes to
  Java except for superusers).
- `Attribute`: `objectTypes` and the 35 booleans derived from it (`attribute_flags`). Lists filter on
  the booleans in memory, as Java does.
- Java bug found by measuring, and reproduced: Gist always answers `false` for `mandatory` and
  `unique` of attributes, because `GistLogic#isAttributeFlagProperty` takes every `Boolean` for an
  object type flag. Filters on them work.
- Goes to Java: Gist `access` of option combos and levels (an error there), Gist filters on the
  attribute booleans (also an error), `indicatorGroupSet` of a group in several sets, paths through
  `indicatorGroupSet`, and the options of an option group as a Gist list (ambiguous order).
- Evidence: `corpus/phase2/more-types-{objects,lists,gist}.jsonl` (2198 cases, four users),
  equal to the
  pinned Java, with all other corpora (7299 cases, `ci/e2e/compare-java.sh`). The 55 rows are
  marked `rust` in `endpoints.csv`.

## Java re-pin to `f99d511` (session 4)

- Changed answers, now reproduced: Gist writes `translations` as an array, and doubles in
  single-field lists correctly (0.05 was `0.5`; json-tree 1.15); `locale` replaces the user's
  `keyDbLocale` on every endpoint unless `translate=false`
  (`with_request_locale`); metadata lists run `eq`, `in` and `like` on `collection.property` in the
  database, other operators and deeper paths in memory; `translations:empty` works;
  `Test_skipSharingCheck` is gone; option groups and their sets have no form name.
- Security: basic-auth usernames with whitespace at an end go to Java, which looks up the user
  without it. The CSP header names only valid allowlist entries, as origins. With a wildcard, IPv6
  or international entry in the CORS allowlist and `csp.enabled`, **every** request goes to Java
  (the public suffix list is not reproduced).
- Java's new `CrossOriginRequestFilter` rejects origins that are not allowed; requests with an
  `Origin` other than the server's own go to Java (ADR 0004). Its `Sec-Fetch-Site` rule and `CrossOriginGetGuard` concern
  methods and handlers that Rust does not serve: check both when porting writes, `routes/run`,
  `maintenance` or two-factor endpoints.
- The Java server is now an executable WAR, and its image is built from `docker/image` (e2e.yml,
  `tools/java-app.sh` for the generators).
- Evidence: `corpus/phase2/repin-f99d511.jsonl` (497 cases) and all other corpora are equal to Java
  at the new pin.

## Data sets, sections, program stages, rules and indicators (session 4)

- `dataSets`, `sections`, `programStages`, `programStageSections`, `programSections`,
  `programRules`, `programRuleVariables`, `programRuleActions`, `programIndicators`,
  `programIndicatorGroups`, `trackedEntityTypes` and `relationshipTypes` (`GIST_TYPES`, now 38; 60
  new routes). None of their Java controllers overrides a read handler.
- Embedded objects without a uid (`DataSetElement`, `RelationshipConstraint`) are read like
  referenced objects, by database id (`embedded_entity`), so nested fields work on them.
- New values: `style`, `renderType` of sections, `trackerDataView`, `dataInputPeriods`,
  `displayOptions` (the JSON text), period types (their name), `formType`, translated labels,
  `Section#categoryCombos`, names of tracked entity type attributes. Schemas of the embedded value
  classes come from `tools/gen-dynamic-schemas.sh`.
- `lastUpdatedBy` is written in full whatever the schema says (`Section` hides the property
  transformer from it, but Jackson still finds the serializer on the interface).
- Order of sets of entities, measured with random ids: a set just loaded and the same set from the
  second-level cache can come in different orders, so diffcheck compares sets unordered on the
  paths in `rules.toml`; lists and `@OrderBy` sets keep their order. The evaluation environments
  of rule actions are a `HashSet` of enum constants: `WEB`, `ANDROID` in some JVMs and the reverse
  in others, whatever the stored order. Rust writes the declaration order.
- Goes to Java: `compulsoryDataElementOperands`, `greyedFields` and `interpretations` that are not
  empty, Gist on relationship types with all fields and
  Gist `access` or `sharing` of types without sharing (errors there), lists of embedded items.
- Evidence: `corpus/phase2/program-types-{objects,lists,gist}.jsonl` (4304 cases, four users) and
  all other corpora, `ci/e2e/compare-java.sh`.

## Programs and tracked entity attributes (session 4)

- `GIST_TYPES` now 40; 10 new routes. `/api/programs/{uid}/metadata`, `orgUnits`, `copy` and the
  reserved values of attributes (`generate`, `generateAndReserve`, `requiredValues`) stay in Java.
- `userFilter=true` of `/api/programs` is ported for superusers only; other users go to Java.
- `trigramIndexed` is computed from `pg_indexes`, and only when the text of `fields` holds `*` or
  `trigramIndexed`; without `fields`, and for `:all`, Java writes `false`.
- New values: `categoryMappings` (in Java's hash order), `blockedSearchOperators` (enum set, any order in
  Java), `renderType` of program attributes and stage data elements (only the type; Gist writes all
  members), the 16 translated labels of a program, names of program attributes.
- Known variation of Java, no rule for it: some server starts describe `CategoryOption.aggregationType`
  in `/api/schemas` as a `BOOLEAN` without constants (4 cases of `schemas` then differ).
  `getAggregationType` and `hasAggregationType` give the same property name, and the first one
  `Class#getDeclaredMethods` lists wins; that order depends on class loading (measured: 7 of 24 JVM
  starts). Rust writes the usual `CONSTANT`; `ci/e2e/compare-java.sh` restarts Java when it starts
  with the other one.
- Evidence: `corpus/phase2/programs-attributes-{objects,lists,gist}.jsonl` (1506 cases, four
  users) and all other corpora, `ci/e2e/compare-java.sh`.

## Predictors, forms, approval, notification templates, map layers (session 4)

- `predictors`, `predictorGroups`, `dataEntryForms`, `dataApprovalLevels`, `dataApprovalWorkflows`,
  `dataSetNotificationTemplates`, `programNotificationTemplates`, `externalMapLayers` and
  `validationRuleGroups`: 45 new routes. None of their Java controllers overrides a read handler.
- The enums of `ExternalMapLayer` are Java-serialized objects in the database; their name is read in
  SQL (`gist::plan::serialized_enum`). Filters and orders on them go to Java.
- `DataApprovalLevel.orgUnitLevelName` is transient and never written by these endpoints.
- Goes to Java, which answers 400: Gist `access` or `sharing` of the types without a sharing column,
  and a single predictor in Gist with its default fields.
- Evidence: `corpus/phase2/planning-types-{objects,lists,gist}.jsonl` (2030 cases, four users) and
  all other corpora, `ci/e2e/compare-java.sh`.

## Validation rules, SQL views, documents, expression dimension items (session 4)

- 20 new routes: `validationRules`, `sqlViews`, `documents`, `expressionDimensionItems`.
- `validationRules?dataSet=` goes to Java: it needs the expression parser.
- Java's schema of `ExpressionDimensionItem` has no endpoint, so Java writes no `href`, no
  `apiEndpoints` and no page links for it (`RegisteredSchema::controller_path` mounts the routes).
- A `Set<Integer>` (`organisationUnitLevels`) is answered only when its order is the same loaded
  and from Hibernate's second-level cache (`int_set_order`); otherwise the request goes to Java.
- `SqlView` has no stored translations: `displayName` is the name, and Java answers 400 to Gist
  requests for it.
- `validationNotificationTemplates` stays on Java: its schema is registered as
  `identifiableObject`, which the generic routes cannot look up by name.
- Evidence: `corpus/phase2/rules-types-{objects,lists,gist}.jsonl` (858 cases, four users) and all
  other corpora, `ci/e2e/compare-java.sh`.

## Users (session 4)

- `users` is in `GIST_TYPES`: 5 new routes. `/api/users/{uid}/{property}`, two-factor,
  invites, replicas and all writes stay in Java.
- `metadata_object/users.rs`: the parameters of `GetUserObjectListParams`. `query` searches first and
  last name, email and username, not name, code and id as for other types. `inactiveMonths` counts
  from midnight.
- `query`, `canManage`, `authSubset`, `manage`, `userOrgUnits`, `orgUnitBoundary`, `ou`,
  `includeChildren` and `invitationStatus=EXPIRED` compare with the current user as it was at login:
  its roles, authorities, managed groups and three kinds of units, now part of the session identity
  (`Identity::details`, ADR 0009). An unknown session goes to Java. For who is not a superuser all of
  them also hide the users with one of the own roles, unless `keyCanGrantOwnUserAuthorityGroups`.
- An empty set does not restrict (as in Java): `canManage=true` without managed groups and
  `userOrgUnits=true` without units return everyone.
- Java bug found by measuring: `ou=X` does not select the users of X.
  `UserService#handleUserQueryParams` replaces X with the units of the current user (none: no
  restriction at all).
- Computed: `displayName` (the name; users are not translatable), `emailVerified`.
- `invitationStatus=EXPIRED` has no fixture (the API cannot create an expired invitation); compared
  by hand with a row changed in the database.
- Also goes to Java: requests of users without `F_USER_VIEW` past Gist (403 there), Gist
  `displayName`, `emailVerified` and unknown properties (errors there).
- Known difference: the order of the nested `users` of units and roles (a `HashSet` in Java, whose
  order may or may not be that of the database, which Rust writes).
- Evidence: `corpus/phase2/users-{objects,lists,gist}.jsonl` (1631 cases, five users) and
  `ci/e2e/session-switch.py` (roles, managed groups and units changed during a session).

## Expired sessions (session 4)

- Java ends the sessions of a user whose roles change, and answers the first request after that with
  a redirect to the logout that clears the cookies; later ones with a redirect to `/login/`. The
  gateway's authentication call took that first answer and the client got the second. It now gets
  the first (`AuthOutcome::SessionExpired`), on all Rust routes.

## Reports (session 4)

- 5 new routes for `reports`. The design, data and image endpoints stay on Java.
- `relativePeriods` is 45 flags derived from a stored list of names; `reportParams` is stored in two
  columns (`@Columns`), which the mapping export shows as one that does not exist. In Gist it also
  has Java's derived getters (`set`, `organisationUnitSet`).
- Filters on `type` and `cacheStrategy` go to Java (enum mapping not checked).
- The pinned Java refuses Jasper designs unless `jasper.reports.enabled = on`, so no fixture has one.
- Evidence: `corpus/phase2/reports-{objects,lists,gist}.jsonl` (263 cases, four users).

## Saved filters (session 4)

- 15 new routes: `eventFilters`, `trackedEntityInstanceFilters`, `programStageWorkingLists`.
- Their search criteria are JSON columns. `dhis-core-model/src/criteria.rs` describes the Java value
  classes by their fields and reads a column into them; the metadata endpoints write the result
  without nulls, Gist with nulls and with dates as milliseconds (so the gateway must run in Java's
  time zone, as for other dates). Stored values Java may read otherwise (another JSON type, empty
  strings, unknown members or constants, dates in another form) send the request to Java.
- `enrollmentStatus`, `followup` and `enrollmentCreatedPeriod` of tracked entity filters are
  derived from the criteria.
- Event filters have no `code`: `query=` and Gist `code` are errors in Java and go there, as do
  Gist requests for the three derived properties and filters on criteria.
- Interpretations are postponed: Java only creates them with random ids (the metadata import ignores
  them), which the corpora cannot name yet.
- Evidence: `corpus/phase2/filters-{objects,lists,gist}.jsonl` (1084 cases, four users).

## Dashboards (session 4)

- 10 new routes: `dashboards` and `dashboardItems`. Search (`/search`, `/q`), `metadata` and cascade
  sharing stay on Java; the first two also match the `{uid}` route, which sends them on.
- Layout, item settings and the embedded dashboard are JSON value classes, described in
  `criteria.rs`. `allowedFilters` and `favorites` are stored lists (`jbList`, `jbSet`), now read for
  every type; `favorite` is whether the user is in `favorites`.
- The type and the counts of an item are computed in SQL, in the order of Java's getters.
- On Java until those types are ported: every property of a visualization, map or event report
  nested in an item (`visualization[*]`); single properties work.
- Evidence: `corpus/phase2/dashboards-{objects,lists,gist}.jsonl` (1667 cases, four users).

## Reading settings

- `GET /api/systemSettings` and `GET /api/userSettings` with and without a key, as JSON and as text,
  and the translations of system settings (`settings_controller.rs`).
- Writes are Java's. It keeps the system settings in memory and reads them again only after a write
  of its own, and the user settings in the session: it would not notice what Rust writes.
- Java's too: confidential settings that have a value (encrypted), settings of another user unless
  `useFallback=false` asks for what is stored, and values that Java cannot read.
- `GET /api/loginConfig` (`login_config_controller.rs`) is answered without a login, as in Java:
  the gateway authenticates nobody for it (`dhis_web::is_public`). The version and the login
  providers are fixed when Java starts; Rust asks it for them once. Java's with a reCAPTCHA site
  key of one's own (encrypted).
- Java changes the order of the members when it restarts, so their order is not compared.
- `ci/e2e/compare-settings.py`: some 2,500 requests with no settings, with settings written by Java,
  and with values in the database that Java would refuse.

## Reading tracker data

- `GET /api/tracker/events/{uid}` (`tracker/events_export_controller.rs`) for events of programs
  without registration. The `fields` parameter, which has other rules than that of metadata, and
  geometries are in `dhis-tracker`, for all exports.
- Who sees an event: who can read its program and stage and the data of both, has its organisation unit in
  the search scope (in the capture scope if the program is protected or closed), and can read the
  data of its category options. Values of data elements the user cannot read are left out.
- As in Java, users without any organisation unit, superusers too, get a 400 that speaks of a bug.
- Java's: events of tracked entities, relationships where there are any, identifiers other than
  UIDs, several category options (their order is that of a set), and transformers in `fields`.
- `ci/e2e/compare-tracker.py`: some 320 requests of six users, with data that Java imports.

## Analytics

- `GET /api/analytics` (`analytics_controller.rs`, SQL and values in `dhis-analytics`) when it asks for
  data elements (`dx`), periods (`pe`) and organisation units (`ou`), the last two as dimensions or filters: numeric
  data elements with the aggregation `SUM`, `AVERAGE`, `COUNT`, `MIN` or `MAX`; months, quarters,
  half-years and years; organisation units by uid. `skipMeta`, `skipData`, `ignoreLimit` and `displayProperty` too.
- Java makes the tables. Where they are not in the database of the gateway, Java answers.
- Java's: everything else, above all indicators, relative periods, levels and groups of
  organisation units, category dimensions, averages of data of longer periods than asked for, data
  approval, users with dimension constraints, names of periods in other languages than English, and what it refuses.
- As in Java, the names of parent units are left out (it looks for them in a list it never
  fills), and the order of rows is that of a hash table. Java's depends on the number of processors too.
- `ci/e2e/compare-analytics.py`: some 1,200 requests of six users, with data and tables that Java makes.

## The data stores

- `/api/userDataStore` and `/api/dataStore` (`datastore_controller.rs`): the namespaces and keys, and an entry's
  `GET`, `POST`, `PUT` (with `path` and `roll`) and `DELETE`. As in Java, lists have no order, a
  `PUT` leaves `lastUpdated` as it was, and nothing is audited or recorded as deleted.
- Queries with `fields` (`datastore_query.rs`): fields, filters, order and pages in Java's SQL. As in
  Java, a field named twice makes invalid JSON (`"n":1,1`), keys are not escaped, and a filter with
  several parts (`empty`) has no parentheses around it, so that `and` binds tighter.
- Of `/api/dataStore`, only superusers' requests are Rust's. Apps protect namespaces when they are
  installed, which Java keeps in memory; superusers pass every protection, and all sharing. Java's
  too: `metaData`, `/protections`, and keys by `lastUpdated`.
- Java's: encrypted values, an entry without a value, and what Java refuses,
  except a namespace or key that is not there.

## Data values

- `/api/dataValues` (`data_value_controller.rs`, `dhis-aggregate`): `GET`, `POST` with parameters, a form or
  JSON, `DELETE`, and the follow-ups. Rust makes all of Java's checks of access, keys, time and values,
  and takes only what passes them (ADR 0011); what does not, Java refuses. The history in `datavalueaudit` is written by a trigger of the database.
- Java's: files, two-week periods and those that begin in November, other calendars than ISO, a value that is
  not there or has only a comment, and values that are times, addresses or coordinates.
- As in Java, an empty `value` parameter deletes the value, but an empty `value` in JSON leaves it as it was.
- `ci/e2e/compare-datavalues.py`: some 370 cases: answer, values, history, periods, audits, and what Java then returns.

## Creating, replacing and deleting metadata

- `POST`, `PUT`, `PATCH` (members of the object itself) and `DELETE` of one object, `PUT` of its
  `/sharing` and `/translations` (`metadata_object/write.rs`), driven by the captured schema;
  `WRITE_TYPES` lists the enabled types: constants, indicator types (no sharing), the groups of
  indicators, data elements, validation rules, predictors, program indicators, options, category
  options and organisation units, and the group sets of indicators, data elements, options, category
  options and organisation units; also indicators, category options, data elements, options, option sets, categories, category combos, legend sets, data entry
  forms, organisation unit levels, user roles (Java's: other authorities for a role that somebody has, whose sessions Java ends, and the deletion of a role in use), dashboards (Java's: each `PATCH`, which it answers with an error), external map layers, SQL views, reports, event filters, tracked entity filters and program stage working lists (Java's: criteria that Java would refuse, `null` for a list in them, and the old `eventFilters` of a tracked entity filter), expression dimension items (arithmetic on numbers, data elements and operands; other expressions are Java's), program indicators, programs with their attributes, organisation units and user roles (Java's: category mappings, and stages, sections and notification templates that change; the stage of an event program gets its sharing, as in Java), program stages with their data elements (Java's: sections and notification templates that change, the next schedule date, numbers in a render type), data sets with their elements (Java's: input periods and compulsory operands; a `PATCH` leaves the sections as they are, as in Java), program rules, their variables and actions (those with a notification template are Java's), documents (links; files are Java's), data approval workflows and levels (Java's: a level that is not the last one, as the others then get new numbers, and the deletion of one in use), sections of data sets, programs and program stages, tracked entity types and attributes, relationship types, notification templates of validation rules and data sets, user groups (who is in them is Java's), organisation units (moves, geometry and images are Java's), validation rules and predictors. Rust takes only what will
  succeed (ADR 0011).
- One list of references (the members) per type. Java's: unknown, repeated or unreadable references,
  the deletion of an organisation unit group with members, or of a data element group with a member that has an option set (with metadata audits on, an error 500 there after the deletion), or of a group with a member that the user may not update, any deletion of an
  organisation unit group set, an indicator (`OrgUnitProfile`), a category option, a data element, an
  option, an option set, a category, a category combo, a legend set, a data set, a program or a program stage (whose form goes with it), an organisation unit, an organisation unit level, a SQL view, a user group, a program rule, a section of a program stage, a tracked entity attribute, a relationship type, a data approval workflow, a program indicator, a validation rule or a predictor, of anything that something else still refers to, a predictor without `organisationUnitLevels` (an error 500 there), a program indicator with category mappings, a new reference for an indicator or a program indicator that had a style (with metadata audits on), a report with a Jasper design, a SQL view in a job that updates it, a category with more options than `metadata.categories.max_options`, a geometry, an
  empty `style`, a date with a time, an option set whose options or their positions change, an option in
  a `MULTI_TEXT` set or with the name or code of another one there, and data elements with a field mask, aggregation levels or value
  type options, with a new value type or `MULTI_TEXT`.
- `GET /api/sharing` and `/api/sharing/search`. As in Java, the search shows every user, but only
  the groups the current user may read. Different on purpose: Java keeps a group's display name by id
  alone, so that everyone gets the language of whoever asked first; Rust gives each user their own.
- `POST` and `PUT /api/sharing` for the types Rust writes. As in Java, users and groups that do not
  exist or that the user may not read are left out, and so is data access where the type has none.
  Java's: other types, and category options, whose sharing clears a cache of its own there.
- Reports: as in Java, a `PATCH` takes away the relative periods unless it sets them itself. Java does
  not show them to the patch, so this is a loss of data there too. Once `jasper.reports.enabled` is
  on, only superusers' writes are Rust's.
- Program indicators: as in Java, every `POST`, `PUT` and `PATCH` writes the period boundaries anew, and
  of several for the same time only the first is kept. Java does not check the expression and the
  filter. The lists of both programs are announced to Java's cache when an indicator moves.
- Validation rules and predictors: as in Java, every `POST`, `PUT` and `PATCH` writes their expressions as new rows and
  deletes the old ones. Nothing checks what the expressions say.
- Category combos: after a `POST` or `PUT` Rust makes, renames and deletes option combos as Java does;
  a `PATCH` leaves them as they are, as in Java. Java's: option combos to be deleted that something
  refers to (by foreign key), or to be changed that have a code, translations or attribute values; the
  combo and the category `default`, a category without options, an option in two of the categories,
  more than the `metadata.categories.*` limits, and other categories for a combo with data.
- Members alone: `POST`/`DELETE` of `/{uid}/{property}/{itemId}` and `POST`/`PUT`/`DELETE` of
  `/{uid}/{property}`, for the type's own collection. The object keeps its `lastUpdated`, and nothing
  is audited. Java's: collections owned by the other side (`groupSets`), several additions to a list
  (their order is the database's).
- Off unless `dhis.conf` has the settings of ADR 0010. Also Java's: requests from another origin,
  metadata audits Rust cannot write (ADR 0012), event hooks, import parameters that change something.
- With a group of indicators, data elements, validation rules or predictors, Java's `DeletionHandler`s
  update each member: when and by whom it was last updated, and an audit. So does Rust.
- Deletions are recorded in `deletedobject`, and forgotten when the uid is created again, for
  `/api/deletedObjects`.
- Attribute values: texts, whole numbers and booleans of attributes that are assigned to the type,
  readable and not unique. Other value types and empty values are Java's.
- `ci/e2e/compare-datastore.py`: some 190 cases and 4,700 queries for each data store, after the scenarios below.
- `ci/e2e/compare-writes.sh`: 6238 scenarios (`corpus/writes/`; all but the constants' generated by
  `generate.py`), each once with Java and once through the gateway: answer, rows, audits, and what
  Java then returns, of the members too.
- Findings: `PUT` always makes the creator the owner, whatever the payload says; sharing without
  `public` is reset as a whole; an absent `value` is stored as 0; `/sharing`
  without an owner leaves the object without one; `/translations` rejects an exact duplicate, `PUT` does
  not; the member order of Java's reports differs between its starts.
- Findings on members: the positions of a group set's list start at 1 (`@ListIndexBase`), and from 0
  Java can neither load nor delete the object; an absent `dataDimension` is `true`; Java refuses
  (409) a new order of an option group set's members, as an option group can be in one set only.

## Next tasks (session 4)

1. The remaining generic metadata types.
2. Writing metadata: further types, deleting groups with members.

## Earlier next-tasks (session 3, done)

1. Gist extras: done in session 3 except the last list under "Gist extras" above; more types.
   Metadata-list extras: done in session 3 except the list under "Metadata-list extras" above.
2. `/api/me`: done in session 3 except the list under "`/api/me`" above.
3. Field transformers: done in session 3, see above.
4. Attribute properties in `attributeValues[attribute[...]]`, nested collection fields: done in
   session 3, see above.

## Earlier next-tasks (slice 7 start, done or superseded)

1. CI e2e with the Gist routes on Rust (done in session 3).
2. Non-Gist metadata lists (done: slice 7).
3. Gist extras, then `/api/me` (items 1 and 2 above).

## Earlier next-tasks (start of slice 5, done or superseded)

1. CI e2e with `/api/schemas` and the probe-based auth, then the three schema rows `rust` (done:
   green at `b7f2d1f`).
2. `/api/me` (MeController GET), moved behind the metadata engine.
3. Generic metadata reads for `/api/constants` (slice 5, in shadow).

## Earlier plan for slice 2 (done)

2. **Field filtering (`fields=`) engine in `dhis-query`**, with `/api/system/info` as its first
   consumer (`SystemController#getSystemInfo`: `FieldFilterService` over `SystemInfo`, sensitive
   fields removed for non-superusers, `setNoStore`). Needs `SystemService#getSystemInfo` (system
   settings, DB info, build info) and the `fields` grammar (`*`, `:all`, `:owner`, `[...]`,
   `!exclusions`, transformers). Port `FieldFilterParser` tests from Java first.
   Scope note: DHIS2 has **three** field-filter engines. Phase 2's consumers
   (`AbstractFullReadOnlyController`, `MeController`, `SchemaController`, `SystemController`)
   use `dhis-service-field-filtering` (`org.hisp.dhis.fieldfiltering`, Jackson-based, ~1.3k LOC
   + `FieldFilterParserTest`/`FieldFilterServiceTest`). The older `dhis-service-node`
   `fieldfilter` engine (12 controllers: audits, data approval, dimensions, ...) and tracker's
   `export.fieldfiltering` (20 files) come later with their phases.
3. **`/api/me`** (MeController GET, e2e uses it on almost every test) on top of the same engine,
   then `/api/schemas`.

## Previous next-tasks (session 1, superseded)

1. **Push to a remote** so `ci.yml`/`e2e.yml` run on every change. They have only been exercised
   locally so far (same commands).
2. **Start phase 2 with `/api/system/info` and `/api/schemas`.** Read `SystemController`,
   `SchemaController`, `dhis-service-schema` and their tests. Build `dhis-schema` and the
   `WebMessage` error envelope in `dhis-web`. Mount them as `shadow` routes and drive them with
   `corpus/phase2`.
3. **Sierra Leone DB** for diffcheck/shadow runs (realistic data), and confirm the two
   RouteController OpenAPI-only paths with live requests. DB snapshot/restore for write
   comparisons is deferred to the start of phase 3, since phase 2 is read-only.

## Phase plan with sizes

Sizes come from the inventory (handler methods = distinct Java methods with a mapping;
rows = method × path after inheritance). Person-weeks assume one engineer working with an AI
agent. They are rough (±50%) and should be re-estimated at each phase start.

| Phase | Scope (from inventory) | Units | Est. person-weeks | Main risk |
|---|---|---|---:|---|
| 0 Inventory | 4 CSVs + generator | — | done | — |
| 1 Foundations | config ✓, pool ✓, gateway ✓, diffcheck ✓; still to do: e2e green, live cross-check, shadow mode, snapshots | — | 1–2 left | e2e flakiness |
| 2 Read-only metadata | generic GET/gist on 85 controllers, `/api/schemas`, `/api/me`, system info, settings reads; fields/filter/order DSL, paging, sharing read ACL | 1053 rows / 129 handlers / 84 controllers | 10–14 | Schema introspection must reproduce Java's `@JsonProperty`-driven property model for ~85 types |
| 3 Metadata writes | CRUD/patch/sharing/translations on 81 CRUD controllers, `/api/metadata` import/export (preheat, bundle, validation, atomic modes), audit, cache invalidation | 1057 rows / 122 handlers / 72 controllers | 14–20 | dxf2 import pipeline size; cache coherence with Java |
| 4 Aggregate | data values/sets (JSON/XML/CSV/ADX), complete registrations, approval, locking, min/max, data entry | 171 rows / 103 handlers / 21 controllers | 10–14 | Approval + locking rules; streaming formats |
| 5 Tracker | `/api/tracker` import/export, ownership, audit, program rules, notifications | 195 rows / 84 handlers / 15 controllers | 16–24 | Program rule engine (`rule-engine-jvm`) parity |
| 6 Expressions + analytics | expression grammar, validation/predictors, analytics tables + queries (Postgres/ClickHouse/Doris) | 286 rows / 164 handlers / 28 controllers | 20–30 | Analytics SQL generation across 3 dialects |
| 7 Native auth | sessions, PATs, OAuth2 AS + OIDC client, LDAP, 2FA, lockout, password policy; plus filter-based endpoints not in the CSV | 88 rows / 56 handlers / 10 controllers + filters | 8–12 | Spring Authorization Server parity |
| 8 Long tail | maintenance, dataStore, scheduling + 43 job types, apps, files/icons, messaging/SMS, reports/PDF, remaining endpoints | 236 rows / 204 handlers / 52 controllers; 43 jobs | 16–24 | Breadth; PDF/XLS structure parity |
| 9 Cutover | Rust alone, full e2e, Gatling no-regression, soak test | — | 4–6 | Performance (N+1 hidden by Hibernate batching) |
| **Total** | | | **~100–145** | |

The phase-to-endpoint mapping above is a path/controller heuristic made for sizing. Do the real
assignment in `endpoints.csv` when each phase starts.
