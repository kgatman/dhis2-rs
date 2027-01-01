# ADR 0011: Rust takes a write only when it will succeed

- Status: accepted
- Date: 2027-01-01

## Context

Java runs creating, replacing and deleting an object through its metadata import: about fifteen
validation checks, 46 hooks and 81 deletion handlers, with a report for everything that is wrong.
Reproducing all reports before the first write could be served would take long, and a write cannot be
replayed to Java once a part of it is done.

## Decision

- Rust reads and checks the whole request first. Anything Java would refuse, and anything Rust does
  not know how to store, is handed to Java untouched (ADR 0004) before a row is changed.
- All changes of a request are one transaction. A database error (a unique or foreign key
  constraint above all) rolls it back, and Java gets the request: it words the conflict.
- So Rust only has to reproduce the successful answer and the rows.
- A type is enabled in `WRITE_TYPES` after its hooks and deletion handlers were read, and only with
  properties `Target` can store. Its columns, lengths and bounds come from the captured schema.
- Writes also go to Java when something in it listens to them: metadata audits (on by default:
  `audit.logger`), event hooks, or no server on the invalidation channel (ADR 0010).

## Evidence

`ci/e2e/compare-writes.sh`: each scenario in `corpus/writes/` runs once with Java and once through the
gateway on the same database. Compared are the answer with its headers, the row, and what Java
then returns for the object, alone and in lists. The scenario names who has to answer. With the
announcement removed and the owner of an update left out, 15 of the 88 scenarios failed.

## Consequences

- Browsers send `Origin` with every write, and the gateway leaves requests with an origin to Java: for
  now only other clients (scripts, integrations) get Rust's writes.
- With the default audit settings Java still serves all metadata writes, until Rust writes audits.
