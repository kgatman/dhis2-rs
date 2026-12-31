# ADR 0010: Telling Java about rows Rust has written

- Status: proposed (one part not measured yet, see "Open")
- Date: 2026-12-31

## Context

Java keeps entities and query results in memory (Hibernate's second-level cache, up to an hour). A
row Rust writes is not seen by the Java that serves the rest of the API: measured, `GET
/api/constants/{uid}` kept the old value after the row was changed in the database.

Java has a mechanism for several servers on one database: with
`redis.cache.invalidation.enabled = on` each server publishes its changes on the Redis channel
`dhis2_cache_invalidation` as `<server id>:<insert|update|delete>:<class>:<id>` (and
`<server id>:collection:<class>:<role>:<owner id>`), and evicts what others publish.

## Measured (Java `f99d511`, one server, messages sent by hand)

| Change in the database | Without a message | With it |
|---|---|---|
| update | old value | new value; in the first read in 60 of 60 tries |
| insert, uid never asked for | found | found |
| insert, uid asked for before | 404, not in lists | in lists, **still 404** by uid |
| delete | still in lists (that insert was only visible in lists) | gone |

- The remaining 404 is in `default-query-results-region`: `getByUid` caches its query without a
  region of its own, so `QueryCacheManager` does not know it. Java only drops it when it writes to the
  table itself, or after an hour. Java servers sharing a database have the same gap.
- With the setting on, Java sends `AUTH` even without `redis.password` and does not start if Redis
  has no password.

## Decision (proposed)

1. Rust publishes the same messages after each commit, before it answers.
2. A write route is served by Rust only if the setting is on in `dhis.conf`; otherwise by Java.
3. The default query region is made ineffective during the transition with a changed copy of
   `ehcache.xml` (`cache.ehcache.config.file`), so that no result without a region outlives a write.

No Java code changes. When Java serves nothing any more, all three go.

## Open

- Part 3 is not measured: whether it closes the gap, and what it costs in response times.
- The publish is not acknowledged by Java. The 60 tries show no stale read, not that there is none.
- Other in-memory state of Java (settings, sessions of changed users, `PaginationCacheManager`).
