# ADR 0009: The gateway records the identity behind each Java session

- Status: accepted (decided with the owner)
- Date: 2026-10-15

## Context

Lists of shareable metadata are filtered by sharing for every user but superusers. The filter
uses the user id and group ids of the session's `UserDetails`, which Java builds when the session
is authenticated and keeps in its in-memory session (Tomcat; Redis only when `redis.enabled`, and
then as serialised Java objects). Measured: after removing a user from a group, an existing
session still reads what the group was shared; a new session does not.

Rust cannot read that memory, and no cheap Java endpoint returns the snapshot: `/api/me` reads
the database and builds the whole `MeDto` (2.5–8 ms). Native sessions (Rust issuing and checking
them) cannot coexist with Java serving the rest of the API before cutover, so they stay in
phase 7. The owner chose to record the identities instead.

## Decision

1. `dhis_auth::sessions::SessionIdentities` maps a Java session id (`JSESSIONID`) to the user id
   and sorted group ids. Entries idle longer than `system.session.timeout` are dropped (the
   session is gone in Java), and the least recently used beyond a maximum
   (`--session-records-max`, default 100 000).
2. The gateway sees every request and response (`gateway::identity`):
   - Java sets a new session on a basic-auth request (no session sent): the user is looked up
     in the database (`dhis_db::users`, exact username as `UserStore#getUserByUsername`), which
     is what Java builds `UserDetails` from for that request;
   - Java sets a new session on any other request (form login, OAuth2, ...): `/api/me` on that
     session right after the response, before the user can change. A group change in those few
     milliseconds would be missed; there is no exact source;
   - requests to paths that authenticate, re-authenticate or end the authentication of a session
     without a new id (`/api/auth/` with impersonation, `/api/account`,
     `/dhis-web-commons-security/` with logout, `/oauth2/`, `/login/`): the record is dropped, and
     taken again from `/api/me` if the response succeeded.
   Recording runs off the request path.
3. Rust requests on routes that need it (`dhis_web::needs_identity`) get
   `CurrentUser::identity` after Java has authenticated them (every request still goes through the
   cheap delegated authentication, ADR 0004):
   - basic auth without a session cookie: the database, as above (and recorded for the session
     Java created);
   - a session cookie without credentials: the record, if any;
   - both (amended 2026-12-31, below);
   - anything else (tokens, several session cookies, unknown sessions): none, and the handler
     falls back to Java.
4. Authentication itself is still not cached (`dhis_auth::delegated`): this records only what
   Java itself fixes per session.

## Consequences

- Non-superusers on known sessions and basic auth are served by Rust (sharing filter as in
  `JpaQueryUtils.generateHqlQueryForSharingCheck`).
- Sessions the gateway did not see created (created before it started, on another gateway
  instance, or directly on Java) and token requests go to Java: correct, with the cost of the
  delegated authentication added (deviation G8). After a gateway restart this holds for every
  session until its user logs in again.
- All traffic must pass through the gateway for the records to stay right (the same assumption
  as the rest of the transition; a direct request to Java that impersonates would not be seen).
- Removed at phase 7, when Rust owns sessions.

## Amendment (2026-12-31): basic auth together with a session cookie

Clients that keep cookies send both on every request after the first; dhis2-core's own e2e client
does. These requests used to fall back always (97 of the 108 fallbacks in the e2e run of
`e24ae23`), so a green run said little about the Rust handlers.

Java's `BasicAuthenticationFilter` uses the credentials only when the session has no user or one
with another name, and then saves the new user into the same session without a new id
(`HttpSessionSecurityContextRepository`, `DhisWebApiWebSecurityConfig`). Therefore, once Java has
accepted the request:

| Java set a new session | Record of the session sent | Identity |
|---|---|---|
| yes | any | the basic-auth user from the database, recorded for the new session |
| no | same username | the record (Java keeps the session's snapshot) |
| no | another username | the basic-auth user from the database, replacing the record |
| no | none | unknown: falls back (the snapshot's age is not known) |

- Records keep the username.
- A relayed request with basic credentials for another user than the record's **drops** the
  record. Before, the old user's record stayed after Java had switched the session's user, and
  later cookie-only requests would have used it.
- Relayed requests never *record* the basic-auth user on an existing session: some paths are
  outside the security filters (`/api/ping`), so a 200 does not prove the password was checked.
  Only `resolve` does, after the delegated authentication accepted the same headers.
- The settings call (ADR 0006) repeats the client's headers in this case.

Confirmed against Java (`dhis2/core-dev:latest`, 2.44-SNAPSHOT `f99d51165f`):
`ci/e2e/session-switch.py` runs the same steps on both sides (own and other credentials on a
session, unchecked and wrong credentials, a switch on a path Java answers, a superuser, group
changes during a session) and compares every answer; it also runs in the e2e workflow, against
the pinned commit. It found that `GET /api/{type}/{uid}` filtered by the session's groups; Java
uses the user's current groups from the database there, as in metadata lists (fixed).

## Amendment (2026-12-31): roles, managed groups and organisation units

`GET /api/users` compares users with the current one, by more of its `UserDetails`: role ids, all
authorities, managed group ids, and the organisation units for data capture, data view and search.
They are now recorded with the groups (`Identity::details`).

- From the database, in the same statement as the groups (one snapshot).
- For sessions recorded through `/api/me`: from the database right after it, and only if the user
  and groups it reads equal those of `/api/me`. Otherwise `details` is `None` and what needs them
  goes to Java. As before, a change within those few milliseconds could be missed.
- Changing a user's roles ends its sessions in Java; changes of units and managed groups do not.
- Authority sets are shared between sessions, as many users have few combinations of roles.
