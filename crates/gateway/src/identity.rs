//! Keeps `dhis_auth::sessions` up to date from the traffic the gateway relays (ADR 0009), and
//! resolves the identity of Rust-served requests.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use dhis_auth::delegated::JavaAuthenticator;
use dhis_auth::sessions::{
    Identity, SESSION_COOKIE, SessionIdentities, basic_username, new_session_id,
    request_session_id, request_session_ids,
};
use http::{HeaderMap, HeaderValue, StatusCode, header};
use tracing::debug;

use crate::routes;

/// Paths that authenticate, re-authenticate (impersonation, account creation) or end the
/// authentication of a session, possibly without changing its id.
const IDENTITY_CHANGING: &[&str] = &[
    "/api/auth/",
    "/api/account",
    "/dhis-web-commons-security/",
    "/oauth2/",
    "/login/",
];

pub struct IdentityTracker {
    store: SessionIdentities,
    db: Option<sqlx::PgPool>,
    java: JavaAuthenticator,
    /// The authority sets in use: many users share few combinations of roles.
    authorities: Mutex<HashSet<Arc<[String]>>>,
}

/// What the tracker needs from the request, taken before it is forwarded.
#[derive(Debug, Clone)]
pub struct Observed {
    session: Option<String>,
    /// All session cookies sent (normally at most one).
    sessions: Vec<String>,
    basic_user: Option<String>,
    has_credentials: bool,
    identity_changing: bool,
}

impl std::fmt::Debug for IdentityTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityTracker")
            .field("sessions", &self.store.len())
            .finish_non_exhaustive()
    }
}

impl IdentityTracker {
    pub fn new(store: SessionIdentities, db: Option<sqlx::PgPool>, java: http::Uri) -> Self {
        Self {
            store,
            db,
            java: JavaAuthenticator::new(java),
            authorities: Mutex::default(),
        }
    }

    pub fn observe(&self, path: &str, headers: &HeaderMap) -> Observed {
        let (normalized, _) = routes::normalize(path);
        Observed {
            session: request_session_id(headers),
            sessions: request_session_ids(headers),
            basic_user: basic_username(headers),
            has_credentials: headers.contains_key(header::AUTHORIZATION),
            identity_changing: IDENTITY_CHANGING
                .iter()
                .any(|p| normalized.starts_with(p) || normalized == p.trim_end_matches('/')),
        }
    }

    /// After Java (or Rust, relaying Java's cookies) answered: forget sessions whose
    /// authentication may have changed, and record new or re-authenticated ones.
    pub fn after_response(
        self: &Arc<Self>,
        obs: Observed,
        status: StatusCode,
        response_headers: &HeaderMap,
    ) {
        if obs.identity_changing
            && let Some(s) = &obs.session
        {
            self.store.remove(s);
        }
        // Java may have authenticated another user into the session. Only forget the old one:
        // not every path checks credentials (`/api/ping` is outside the security filters), so
        // they prove nothing here. `resolve` records the new user once Java has accepted them.
        if let Some(user) = &obs.basic_user {
            for s in &obs.sessions {
                self.store.remove_unless_user(s, user);
            }
        }
        let new_session = new_session_id(response_headers.get_all(header::SET_COOKIE));
        let target = match (&new_session, obs.identity_changing) {
            (Some(n), _) if Some(n) != obs.session.as_ref() => Some(n.clone()),
            (_, true) => obs.session.clone(),
            _ => None,
        };
        let Some(session) = target else { return };
        if status.as_u16() >= 400 || (!obs.identity_changing && self.store.contains(&session)) {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            let identity = match (
                &obs.basic_user,
                obs.session.is_some(),
                obs.identity_changing,
            ) {
                // a new session on a basic-auth request: Java built UserDetails from the DB
                (Some(user), false, false) => this.by_username(user).await,
                (None, _, _) if obs.has_credentials => None,
                _ => this.via_java(&session).await,
            };
            if let Some(i) = identity {
                debug!(uid = %i.uid, "session identity recorded");
                this.store.put(session, i);
            }
        });
    }

    async fn by_username(&self, user: &str) -> Option<Identity> {
        let db = self.db.as_ref()?;
        let mut found = dhis_db::users::identity_by_username(db, user)
            .await
            .ok()??;
        found.details.authorities = self.shared(found.details.authorities);
        Some(Identity {
            username: user.to_string(),
            uid: found.uid,
            group_ids: found.group_uids,
            details: Some(Arc::new(found.details)),
        })
    }

    /// The same authorities, in the memory other sessions already use for them.
    fn shared(&self, authorities: Arc<[String]>) -> Arc<[String]> {
        let mut known = self.authorities.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(a) = known.get(&authorities) {
            return a.clone();
        }
        // forget the sets no session has any more
        known.retain(|a| Arc::strong_count(a) > 1);
        known.insert(authorities.clone());
        authorities
    }

    async fn via_java(&self, session: &str) -> Option<Identity> {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{SESSION_COOKIE}={session}")).ok()?,
        );
        let mut identity = self.java.fetch_identity(&headers).await?;
        // The rest is read right after; only used if nothing changed in between that shows.
        if let Some(read) = self.by_username(&identity.username).await
            && read.uid == identity.uid
            && read.group_ids == identity.group_ids
        {
            identity.details = read.details;
        }
        Some(identity)
    }

    /// The identity of a request Java just authenticated (`set_cookies`: what Java set while
    /// doing so). `None` when it is not known for sure; the handlers then fall back to Java.
    ///
    /// Only to be called once Java accepted these very headers: it trusts the credentials.
    pub async fn resolve(
        &self,
        headers: &HeaderMap,
        set_cookies: &[HeaderValue],
    ) -> Option<Identity> {
        let user = basic_username(headers);
        match self.source(headers, set_cookies, user.as_deref()) {
            Source::Record(identity) => Some(identity),
            Source::Database { record_for } => {
                let identity = self.by_username(&user?).await?;
                if let Some(session) = record_for {
                    self.store.put(session, identity.clone());
                }
                Some(identity)
            }
            Source::Unknown => None,
        }
    }

    /// Where the identity of an authenticated request comes from (`BasicAuthenticationFilter`:
    /// credentials are only used when the session's user is another one or there is none).
    fn source(
        &self,
        headers: &HeaderMap,
        set_cookies: &[HeaderValue],
        basic_user: Option<&str>,
    ) -> Source {
        let sent = request_session_ids(headers);
        let Some(user) = basic_user else {
            if headers.contains_key(header::AUTHORIZATION) {
                return Source::Unknown; // tokens
            }
            return match request_session_id(headers).and_then(|s| self.store.get(&s)) {
                Some(identity) => Source::Record(identity),
                None => Source::Unknown,
            };
        };
        // Java created a session for the credentials (none sent, or not valid any more).
        if let Some(new) = new_session_id(set_cookies) {
            return Source::Database {
                record_for: Some(new),
            };
        }
        match sent.as_slice() {
            [] => Source::Database { record_for: None },
            [session] => match self.store.get(session) {
                Some(identity) if identity.username == user => Source::Record(identity),
                // another user's session: Java just authenticated this one into it
                Some(_) => Source::Database {
                    record_for: Some(session.clone()),
                },
                // authenticated at an unknown time: its groups may be older than the database's
                None => Source::Unknown,
            },
            _ => Source::Unknown,
        }
    }
}

/// See [`IdentityTracker::source`].
#[derive(Debug, PartialEq)]
enum Source {
    Record(Identity),
    /// The basic-auth user, just authenticated, from the database.
    Database {
        record_for: Option<String>,
    },
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn tracker() -> Arc<IdentityTracker> {
        Arc::new(IdentityTracker::new(
            SessionIdentities::new(10, Duration::from_secs(60)),
            None,
            // nothing listens here: captures from Java find nothing
            "http://127.0.0.1:9".parse().unwrap(),
        ))
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.append(
                http::header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        m
    }

    fn id(uid: &str) -> Identity {
        Identity {
            username: uid.to_lowercase(),
            uid: uid.into(),
            group_ids: vec![],
            details: None,
        }
    }

    #[tokio::test]
    async fn identity_changing_paths_drop_the_record() {
        let t = tracker();
        let cookie = headers(&[("cookie", "JSESSIONID=S1")]);
        for path in [
            "/api/auth/impersonate",
            "/api/auth/impersonateExit",
            "/api/41/auth/login",
            "/api/account",
            "/dhis-web-commons-security/logout.action",
        ] {
            t.store.put("S1".into(), id("U"));
            let obs = t.observe(path, &cookie);
            t.after_response(obs, StatusCode::OK, &HeaderMap::new());
            assert!(!t.store.contains("S1"), "{path}");
        }
        // other paths keep it
        t.store.put("S1".into(), id("U"));
        let obs = t.observe("/api/dataElements", &cookie);
        t.after_response(obs, StatusCode::OK, &HeaderMap::new());
        assert!(t.store.contains("S1"));
    }

    #[tokio::test]
    async fn resolve_by_kind_of_credentials() {
        let t = tracker();
        t.store.put("S1".into(), id("U"));
        assert_eq!(
            t.resolve(&headers(&[("cookie", "JSESSIONID=S1")]), &[])
                .await,
            Some(id("U"))
        );
        assert_eq!(
            t.resolve(&headers(&[("cookie", "JSESSIONID=S2")]), &[])
                .await,
            None
        );
        // tokens: not resolved
        assert_eq!(
            t.resolve(&headers(&[("authorization", "ApiToken d2p_x")]), &[])
                .await,
            None
        );
    }

    /// `Basic u:x` / `Basic v:x`.
    const BASIC_U: (&str, &str) = ("authorization", "Basic dTp4");
    const BASIC_V: (&str, &str) = ("authorization", "Basic djp4");

    #[test]
    fn basic_auth_on_a_session() {
        let t = tracker();
        let source = |h: &[(&str, &str)], set: &[HeaderValue]| {
            let h = headers(h);
            t.source(&h, set, basic_username(&h).as_deref())
        };
        let db = |s: Option<&str>| Source::Database {
            record_for: s.map(str::to_string),
        };
        let s1 = ("cookie", "JSESSIONID=S1");
        // not seen being authenticated
        assert_eq!(source(&[s1, BASIC_U], &[]), Source::Unknown);
        t.store.put("S1".into(), id("U"));
        // the session's own user: Java keeps the session's snapshot
        assert_eq!(source(&[s1, BASIC_U], &[]), Source::Record(id("U")));
        // another user, authenticated into the same session
        assert_eq!(source(&[s1, BASIC_V], &[]), db(Some("S1")));
        // the session was gone: a new one, even for the recorded user
        let set = [HeaderValue::from_static("JSESSIONID=S2; Path=/")];
        assert_eq!(source(&[s1, BASIC_U], &set), db(Some("S2")));
        assert_eq!(source(&[BASIC_U], &set), db(Some("S2")));
        assert_eq!(source(&[BASIC_U], &[]), db(None));
        // which session Tomcat used is not known
        let two = ("cookie", "JSESSIONID=S1; JSESSIONID=S3");
        assert_eq!(source(&[two, BASIC_U], &[]), Source::Unknown);
        // a token next to a session
        let token = ("authorization", "ApiToken d2p_x");
        assert_eq!(source(&[s1, token], &[]), Source::Unknown);
    }

    #[tokio::test]
    async fn relayed_credentials_only_drop_records() {
        let t = tracker();
        let s1 = ("cookie", "JSESSIONID=S1");
        t.store.put("S1".into(), id("U"));
        let relay = |h: &[(&str, &str)]| {
            let obs = t.observe("/api/ping", &headers(h));
            t.after_response(obs, StatusCode::OK, &HeaderMap::new());
        };
        relay(&[s1, BASIC_U]);
        assert_eq!(t.store.get("S1"), Some(id("U")));
        // V's credentials were not necessarily checked: neither U nor V afterwards
        relay(&[s1, BASIC_V]);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(t.store.get("S1"), None);
        t.store.put("S1".into(), id("U"));
        relay(&[("cookie", "JSESSIONID=S1; JSESSIONID=S3"), BASIC_V]);
        assert_eq!(t.store.get("S1"), None);
    }
}
