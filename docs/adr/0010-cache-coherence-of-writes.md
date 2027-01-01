# ADR 0010: Telling Java about rows Rust has written

- Status: accepted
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

With `default-query-results-region` expiring after 1 ms, set in a copy of `ehcache.xml` named by
`cache.ehcache.config.file = file:///...`, the inserted object was found by uid at once (even without
a message), and updates were again seen by the first read, in 30 of 30 tries.

## Decision

1. Rust publishes the same messages after each commit, before it answers. For an update it sends
   `delete`: Java then also drops the cached queries of the class, which `update` leaves (a list
   sorted by a changed name), as it does itself after an import.
2. A write route is served by Rust only if the setting is on in `dhis.conf`, `cache.ehcache.config.file`
   names a file of its own, and a server listens on the channel at that moment (`PUBSUB NUMSUB`);
   otherwise by Java.
3. The default query region is made ineffective during the transition with a changed copy of
   `ehcache.xml` (as measured above), so that no result without a region outlives a write.

No Java code changes. When Java serves nothing any more, all three go.

## Open

- Part 3 costs nothing measurable on a small database (medians of 100 requests on a session after
  equal warm-up: constants 3.1 ms against 4.1 by default, a user 4.1/4.4, `/api/me` 5.1/4.9, a
  validating import 5.5/6.2). Not measured on a large one, nor with many users.
- The publish is not acknowledged by Java. The 90 tries show no stale read, not that there is none.
- Other in-memory state of Java (settings, sessions of changed users, `PaginationCacheManager`).

## Amendment: caches of Java's own

Besides Hibernate's, Java has caches of its own in memory (`DefaultCacheProvider`, `forceInMemory`).
Most are never cleared when an object changes, and only expire (the constants of expressions after two
minutes, option combos by category options after three hours), so that a write by Rust is seen as late
as one by Java. `metadataAttributes` is not: Java clears an attribute there with every update, and
nothing from outside can. Attributes therefore stay with Java.

## Amendment: collections

Java caches collections apart from the entities. When the members of a group change, Rust also sends
`<server id>:collection:<class>:<class>.<field>:<owner id>` for the group's own collection and, for each
member added or removed, for the other side (`Indicator.groups`), and an update of the members' class.
