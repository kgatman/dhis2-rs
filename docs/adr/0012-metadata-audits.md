# ADR 0012: Rust writes the audits of its own writes

- Status: accepted
- Date: 2027-01-01

## Context

Java audits every creation, change and deletion of a metadata object: Hibernate listeners send the
object's state through an embedded broker to a consumer, which appends a line to
`logs/dhis-audit.log` (`audit.logger`, on by default) and, with `audit.database`, inserts a row into
`audit`. Rust's writes do not pass through Hibernate, and nothing outside can reach the embedded
broker. Without audits of its own, Rust could not write under the default configuration.

## Decision

- Rust writes both itself (`metadata_audit.rs`), by the same settings: `system.audit.enabled`,
  `audit.metadata`, `audit.logger`, `audit.database`.
- The row is part of the write's transaction, so neither exists without the other. (In Java it
  follows some milliseconds later, and is lost if the server stops in between.)
- The line is appended after the commit, in one `write` to the file opened by name for each line, as
  Java renames the file at midnight. Rust only takes a write if it can append to the file Java has
  created in the shared `DHIS2_HOME`; otherwise the request goes to Java.
- Java keeps the writes whose audits Rust does not reproduce: with an external broker
  (`artemis.mode`), to which others may listen, and of objects with attribute values where the audit
  would show them.

## Measured

- An update that changes nothing but `lastUpdated` and `lastUpdatedBy` is not audited.
- The entry is the state that was given, not the row: a `PUT` shows its own `created` although the
  row keeps the old one, a deletion names the deleting user as `lastUpdatedBy`.
- Null members are left out, collections are written when empty, references are uids. Names are
  compared before and audited after trimming.
- An object whose attribute values are `NULL` in the database counts as changed by every `PUT`.

## Consequences

- The gateway needs `DHIS2_HOME/logs` mounted from Java's home directory, with write access to
  `dhis-audit.log`.
- The thread in the line is `[dhis2-rust]`, and the members inside `data` and `attributes` are
  sorted; in Java they are in the order of a hash map.

## Evidence

`ci/e2e/compare-writes.sh` runs with both audits on and compares rows and lines of every scenario.

## Amendment: types with members

Measured, and reproduced: an update that takes members out and in again is audited even if nothing
changed; a `PATCH` of a type with an inverse collection (`groupSets`) writes two entries, the first with
the values from before but the new members and code; a deletion by someone else than the last editor
writes an update first; `/sharing` and `/translations` leave the members out. Which fields are in
`attributes` depends on the class (`@AuditAttribute`) and is listed per type.

## Amendment: attribute values

Java's `data` names the attributes with a value but not the values (`[{"<uid>":{}}]`); `attributes` has
them, where the class audits them. Its check for changes goes by the same form: an update that changes
only a value is stored but not audited. Reproduced.

## Amendment: styles

An object with a `style` has it cleared first when it is updated, and that is audited as an update of
its own, with the values from before (`EmbeddedObjectObjectBundleHook`). Java leaves the style of
category options, data elements and options out of its audits, except that of a deletion. Both reproduced.

Creating or patching an option raises the `version` of its set, which Java audits as an update of the
set, without a new `lastUpdated`. Rust writes that audit as well, in the same transaction.
