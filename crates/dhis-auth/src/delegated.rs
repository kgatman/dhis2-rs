//! Authentication delegated to the Java server (charter §2, "shared auth during transition").
//!
//! For each request routed to Rust, the client's credentials (all request headers minus the
//! body-related and hop-by-hop ones) are replayed to a cheap Java endpoint ([`Probe`]). Java then
//! does exactly what it does for any API request: authenticates (session cookie, basic auth, PAT, OAuth2
//! bearer, ...), creates or touches the session and emits its `Set-Cookie` headers
//! (`JSESSIONID` for new sessions, `SESSION_EXPIRE` from `SessionTimeoutHeaderFilter`), and logs
//! the authentication event. Those `Set-Cookie` headers are relayed on the Rust response, so the
//! client sees the same cookies as from Java.
//!
//! No caching: a cache would skip Java's per-request session side effects (new session per
//! basic-auth request, session expiry refresh). Revisit with native auth (phase 7).
//! (The session's user id and group ids are recorded per session, `crate::sessions`: Java fixes
//! them at login, so the record is not a cache of anything that changes.)

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, StatusCode, Uri, header};
use http_body_util::{BodyExt, Empty};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioTimer};

use crate::sessions::Identity;
use crate::{CurrentUser, Impersonation, JsonMembers};

/// What the authentication call asks Java for. Both are cheap `MeController` endpoints answered
/// from the session (`/api/me` itself builds the whole `MeDto`: measured 2.5–8 ms against
/// 0.4–0.7 ms), and both go through the same security filter chain, so authentication, session
/// and cookie side effects are those of any API request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// `GET /api/me/authorities` → [`CurrentUser::authorities`].
    Authorities,
    /// `GET /api/me/settings` → [`CurrentUser::settings`].
    Settings,
    /// Both, one after the other: the authorities call authenticates; the settings call then
    /// rides on the session it created or used (`JSESSIONID`), so Java sees one authentication
    /// (one new session per basic-auth request, as for a request Java answers itself). Without a
    /// session to ride on (e.g. a token that creates none), settings stay `None`.
    AuthoritiesAndSettings,
}

impl Probe {
    fn path(self) -> &'static str {
        match self {
            Probe::Authorities | Probe::AuthoritiesAndSettings => "/api/me/authorities",
            Probe::Settings => "/api/me/settings",
        }
    }
}

/// Request extension: the `Set-Cookie` headers Java emitted while authenticating the request, for
/// handlers that ask Java for more on the same session.
#[derive(Debug, Clone, Default)]
pub struct AuthCookies(pub Vec<HeaderValue>);

/// Tomcat's session cookie (DHIS2 keeps the default name; measured).
const SESSION_COOKIE: &str = "JSESSIONID";

/// Headers for a follow-up call on the session of the first call: the client's headers with the
/// cookies Java just set (as a browser would apply them) and without credentials when a new
/// session was created. Basic auth on an existing session keeps both: Java answers the second
/// call exactly as the first, and does not check the password again (Spring only authenticates
/// when the session's user is another one). `None` when there is no session to use.
fn follow_up_headers(client: &HeaderMap, set_cookies: &[HeaderValue]) -> Option<HeaderMap> {
    let new: Vec<(String, String)> = set_cookies
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next())
        .filter_map(|nv| nv.split_once('='))
        .map(|(n, v)| (n.trim().to_string(), v.trim().to_string()))
        .collect();
    let new_session = new.iter().any(|(n, _)| n == SESSION_COOKIE);
    let has_credentials = client.contains_key(header::AUTHORIZATION);
    if !new_session
        && crate::sessions::basic_username(client).is_some()
        && !crate::sessions::request_session_ids(client).is_empty()
    {
        return Some(client.clone());
    }
    if !new_session && has_credentials {
        // stateless credentials (a token): another call would authenticate again
        return None;
    }
    let mut cookies: Vec<(String, String)> = client
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|nv| nv.split_once('='))
        .map(|(n, v)| (n.trim().to_string(), v.trim().to_string()))
        .collect();
    if !new_session && !cookies.iter().any(|(n, _)| n == SESSION_COOKIE) {
        return None;
    }
    for (n, v) in new {
        cookies.retain(|(c, _)| *c != n);
        cookies.push((n, v));
    }
    let mut headers = client.clone();
    headers.remove(header::AUTHORIZATION);
    headers.remove(header::COOKIE);
    let cookie = cookies
        .iter()
        .map(|(n, v)| format!("{n}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    headers.insert(header::COOKIE, HeaderValue::from_str(&cookie).ok()?);
    Some(headers)
}

#[derive(Debug)]
pub enum AuthOutcome {
    Authenticated {
        user: CurrentUser,
        /// `Set-Cookie` headers Java emitted while authenticating; relay them to the client.
        set_cookies: Vec<HeaderValue>,
    },
    /// Java did not authenticate the request (it would answer 302/401/403). Let Java answer
    /// the original request itself.
    NotAuthenticated { status: StatusCode },
    /// Java ended the session of the request (e.g. the user's roles changed) and says so once: a
    /// redirect to the logout that also clears the cookies, the same for every path. The next
    /// request gets another answer, so these headers are the client's (status 302, no body).
    SessionExpired { headers: HeaderMap },
    /// Java unreachable or answered something unexpected.
    Unavailable(String),
}

/// `DhisWebApiWebSecurityConfig#LOGOUT_URL`, the `expiredUrl` of its concurrent session control.
const LOGOUT_URL: &str = "/dhis-web-commons-security/logout.action";

/// The headers of the answer to the first request on an expired session, if this is one.
fn session_expired(status: StatusCode, headers: &HeaderMap) -> Option<HeaderMap> {
    let to_logout = headers
        .get(header::LOCATION)
        .and_then(|l| l.to_str().ok())
        .is_some_and(|l| l.ends_with(LOGOUT_URL));
    (status == StatusCode::FOUND && to_logout).then(|| {
        let mut headers = headers.clone();
        headers.remove(header::CONNECTION);
        headers.remove("keep-alive");
        headers.remove(header::TRANSFER_ENCODING);
        headers
    })
}

/// How long an unused connection to Java is kept. Java's Tomcat closes them after 20 s
/// (`CONNECTION_TIMEOUT_MILLIS`), so the gateway must do it first: a request sent on a connection
/// that Java is closing fails.
pub const JAVA_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

pub struct JavaAuthenticator {
    java: Uri,
    client: Client<HttpConnector, Empty<Bytes>>,
}

const DROPPED: &[&str] = &[
    "content-length",
    "content-type",
    "content-encoding",
    "transfer-encoding",
    "expect",
    "connection",
    "keep-alive",
    "te",
    "trailer",
    "upgrade",
    "proxy-connection",
    "accept",
    "if-none-match",
    "if-modified-since",
    "if-match",
    "if-unmodified-since",
    "range",
    "origin",
];

impl JavaAuthenticator {
    /// `java`: scheme and authority of the Java server, e.g. `http://web:8080`.
    pub fn new(java: Uri) -> Self {
        Self {
            java,
            client: Client::builder(TokioExecutor::new())
                .pool_timer(TokioTimer::new())
                .pool_idle_timeout(JAVA_IDLE_TIMEOUT)
                .build(HttpConnector::new()),
        }
    }

    /// `GET path_and_query` on Java with the client's credentials, accepting JSON.
    async fn get(
        &self,
        path_and_query: &str,
        client_headers: &HeaderMap,
    ) -> Result<http::Response<hyper::body::Incoming>, String> {
        let uri = format!(
            "{}://{}{path_and_query}",
            self.java.scheme_str().unwrap_or("http"),
            self.java
                .authority()
                .map(|a| a.as_str())
                .unwrap_or_default()
        );
        let mut req = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .body(Empty::<Bytes>::new())
            .map_err(|e| e.to_string())?;
        let headers = req.headers_mut();
        for (k, v) in client_headers {
            if !DROPPED.contains(&k.as_str()) {
                headers.append(k.clone(), v.clone());
            }
        }
        headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        // Java may still close a connection just as the request goes out (keep-alive race). It is
        // a GET: send it once more.
        match self.client.request(req.clone()).await {
            Err(e) if !e.is_connect() => {
                tracing::debug!(error = %e, "authentication request sent again");
                self.client.request(req).await
            }
            r => r,
        }
        .map_err(|e| e.to_string())
    }

    /// Reads a JSON document from Java as the requesting user, to mirror values only Java knows
    /// (e.g. its JVM details, see ADR 0005). `None` unless Java answers 200 with JSON.
    pub async fn fetch_json<T: serde::de::DeserializeOwned>(
        &self,
        path_and_query: &str,
        client_headers: &HeaderMap,
    ) -> Option<T> {
        let resp = self.get(path_and_query, client_headers).await.ok()?;
        if resp.status() != StatusCode::OK {
            return None;
        }
        let body = resp.into_body().collect().await.ok()?.to_bytes();
        serde_json::from_slice(&body).ok()
    }

    pub async fn authenticate(&self, client_headers: &HeaderMap, probe: Probe) -> AuthOutcome {
        // A request on an existing session (cookie, no credentials) needs no session from the
        // first call: both calls run at once.
        let on_session = probe == Probe::AuthoritiesAndSettings
            && !client_headers.contains_key(header::AUTHORIZATION)
            && follow_up_headers(client_headers, &[]).is_some();
        if on_session {
            let (outcome, settings) = tokio::join!(
                self.authenticate_once(client_headers, Probe::Authorities),
                self.fetch_settings(client_headers)
            );
            // Either call may have been the first on an expired session.
            let settings = match settings {
                Ok(s) => s,
                Err(headers) => return AuthOutcome::SessionExpired { headers },
            };
            return match outcome {
                AuthOutcome::Authenticated {
                    mut user,
                    set_cookies,
                } => {
                    user.settings = settings;
                    AuthOutcome::Authenticated { user, set_cookies }
                }
                other => other,
            };
        }
        self.authenticate_once(client_headers, probe).await
    }

    async fn authenticate_once(&self, client_headers: &HeaderMap, probe: Probe) -> AuthOutcome {
        let resp = match self.get(probe.path(), client_headers).await {
            Ok(r) => r,
            Err(e) => return AuthOutcome::Unavailable(e),
        };
        let status = resp.status();
        let set_cookies: Vec<HeaderValue> = resp
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .cloned()
            .collect();
        if let Some(headers) = session_expired(status, resp.headers()) {
            return AuthOutcome::SessionExpired { headers };
        }
        if status != StatusCode::OK {
            return AuthOutcome::NotAuthenticated { status };
        }
        let body = match resp.into_body().collect().await {
            Ok(b) => b.to_bytes(),
            Err(e) => return AuthOutcome::Unavailable(e.to_string()),
        };
        let user = match probe {
            Probe::Authorities | Probe::AuthoritiesAndSettings => {
                serde_json::from_slice::<Vec<String>>(&body).map(|a| CurrentUser {
                    authorities: Some(a),
                    ..CurrentUser::default()
                })
            }
            Probe::Settings => serde_json::from_slice::<JsonMembers>(&body).map(|s| CurrentUser {
                settings: Some(s),
                ..CurrentUser::default()
            }),
        };
        let mut user = match user {
            Ok(user) => user,
            Err(e) => {
                return AuthOutcome::Unavailable(format!("unexpected {} body: {e}", probe.path()));
            }
        };
        if probe == Probe::AuthoritiesAndSettings
            && let Some(headers) = follow_up_headers(client_headers, &set_cookies)
        {
            // Only a change in the moment since the first call can have expired it.
            user.settings = match self.fetch_settings(&headers).await {
                Ok(s) => s,
                Err(headers) => return AuthOutcome::SessionExpired { headers },
            };
        }
        AuthOutcome::Authenticated { user, set_cookies }
    }

    /// The user id and group ids of the session the headers name, read through `/api/me`
    /// (from the database: call it only right after the session was authenticated, when it
    /// equals the session's own snapshot, see `crate::sessions`).
    pub async fn fetch_identity(&self, headers: &HeaderMap) -> Option<Identity> {
        let me: serde_json::Value = self
            .fetch_json("/api/me?fields=id,username,userGroups%5Bid%5D", headers)
            .await?;
        let uid = me.get("id")?.as_str()?.to_string();
        let username = me.get("username")?.as_str()?.to_string();
        let mut group_ids: Vec<String> = me
            .get("userGroups")?
            .as_array()?
            .iter()
            .map(|g| g.get("id").and_then(|i| i.as_str()).map(str::to_string))
            .collect::<Option<_>>()?;
        group_ids.sort();
        group_ids.dedup();
        Some(Identity {
            username,
            uid,
            group_ids,
            details: None,
        })
    }

    /// `impersonation` and `canImpersonate` of `/api/me`, read on the session that authenticating
    /// the request (`client_headers`) used or created (`set_cookies`).
    pub async fn fetch_impersonation(
        &self,
        client_headers: &HeaderMap,
        set_cookies: &[HeaderValue],
    ) -> Option<Impersonation> {
        let headers = follow_up_headers(client_headers, set_cookies)?;
        let me: serde_json::Value = self
            .fetch_json("/api/me?fields=impersonation,canImpersonate", &headers)
            .await?;
        let me = me.as_object()?;
        Some(Impersonation {
            impersonator: match me.get("impersonation") {
                None => None,
                Some(v) => Some(v.as_str()?.to_string()),
            },
            can_impersonate: match me.get("canImpersonate") {
                None => false,
                Some(v) => v.as_bool()?,
            },
        })
    }

    /// The settings, if Java gives them; `Err` with the headers of [`AuthOutcome::SessionExpired`].
    async fn fetch_settings(&self, headers: &HeaderMap) -> Result<Option<JsonMembers>, HeaderMap> {
        let Ok(resp) = self.get(Probe::Settings.path(), headers).await else {
            return Ok(None);
        };
        if let Some(headers) = session_expired(resp.status(), resp.headers()) {
            return Err(headers);
        }
        if resp.status() != StatusCode::OK {
            return Ok(None);
        }
        let Ok(body) = resp.into_body().collect().await else {
            return Ok(None);
        };
        Ok(serde_json::from_slice(&body.to_bytes()).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.append(
                http::header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        m
    }

    #[test]
    fn follow_up_on_new_basic_auth_session() {
        let client = h(&[
            ("authorization", "Basic YWRtaW46ZGlzdHJpY3Q="),
            ("cookie", "a=1"),
        ]);
        let set = [
            HeaderValue::from_static("JSESSIONID=ABC; Path=/; HttpOnly; SameSite=Lax"),
            HeaderValue::from_static("SESSION_EXPIRE=server_time=1&expiry_time=2; Path=/"),
        ];
        let f = follow_up_headers(&client, &set).unwrap();
        assert!(!f.contains_key(header::AUTHORIZATION));
        assert_eq!(
            f.get(header::COOKIE).unwrap(),
            "a=1; JSESSIONID=ABC; SESSION_EXPIRE=server_time=1&expiry_time=2"
        );
    }

    #[test]
    fn follow_up_on_basic_auth_with_a_session() {
        let both = h(&[
            ("authorization", "Basic YWRtaW46ZGlzdHJpY3Q="),
            ("cookie", "JSESSIONID=OLD"),
        ]);
        // the session is still valid: the same request again
        assert_eq!(follow_up_headers(&both, &[]).unwrap(), both);
        // it was not, Java created another: ride on that one
        let set = [HeaderValue::from_static("JSESSIONID=NEW; Path=/")];
        let f = follow_up_headers(&both, &set).unwrap();
        assert!(!f.contains_key(header::AUTHORIZATION));
        assert_eq!(f.get(header::COOKIE).unwrap(), "JSESSIONID=NEW");
        // basic auth without a session and without a new one
        let basic = h(&[("authorization", "Basic YWRtaW46ZGlzdHJpY3Q=")]);
        assert!(follow_up_headers(&basic, &[]).is_none());
    }

    #[test]
    fn follow_up_on_existing_session_or_none() {
        let cookie = h(&[("cookie", "JSESSIONID=OLD")]);
        assert_eq!(
            follow_up_headers(&cookie, &[])
                .unwrap()
                .get(header::COOKIE)
                .unwrap(),
            "JSESSIONID=OLD"
        );
        // a token without a session: another call would authenticate again
        assert!(follow_up_headers(&h(&[("authorization", "ApiToken d2p_x")]), &[]).is_none());
        // a token next to a session: Java does not use the session
        let token = h(&[
            ("authorization", "ApiToken d2p_x"),
            ("cookie", "JSESSIONID=OLD"),
        ]);
        assert!(follow_up_headers(&token, &[]).is_none());
        // no credentials, no session
        assert!(follow_up_headers(&h(&[]), &[]).is_none());
    }

    #[test]
    fn only_the_redirect_to_the_logout_is_an_expired_session() {
        let to = |l: &str| {
            h(&[
                ("location", l),
                ("set-cookie", "JSESSIONID="),
                ("connection", "x"),
            ])
        };
        let expired = session_expired(StatusCode::FOUND, &to(LOGOUT_URL)).unwrap();
        assert!(expired.contains_key(header::SET_COOKIE));
        assert!(!expired.contains_key(header::CONNECTION));
        // a server with a context path
        let path = format!("/dhis{LOGOUT_URL}");
        assert!(session_expired(StatusCode::FOUND, &to(&path)).is_some());
        assert!(session_expired(StatusCode::FOUND, &to("/login/")).is_none());
        assert!(session_expired(StatusCode::OK, &to(LOGOUT_URL)).is_none());
    }

    /// The first answer on an expired session is given once, to whichever call comes first.
    #[tokio::test]
    async fn an_expired_session_is_noticed_by_either_call() {
        use axum::response::IntoResponse;
        for expired_at in [Probe::Authorities.path(), Probe::Settings.path()] {
            let app = axum::Router::new().fallback(move |uri: Uri| async move {
                let first = uri
                    .path_and_query()
                    .is_some_and(|p| p.as_str() == expired_at);
                let location = if first { LOGOUT_URL } else { "/login/" };
                (StatusCode::FOUND, [(header::LOCATION, location)]).into_response()
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let java = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await });
            let auth = JavaAuthenticator::new(java.parse().unwrap());
            let session = h(&[("cookie", "JSESSIONID=OLD")]);
            let outcome = auth
                .authenticate(&session, Probe::AuthoritiesAndSettings)
                .await;
            assert!(
                matches!(outcome, AuthOutcome::SessionExpired { .. }),
                "{expired_at}"
            );
        }
    }

    /// Java closes a kept-alive connection just as the next request goes out on it.
    #[tokio::test]
    async fn a_connection_closed_by_java_is_no_failure() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let java: Uri = format!("http://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    // answers one request; reads the second and closes
                    if s.read(&mut buf).await.is_ok_and(|n| n > 0) {
                        let answer = b"HTTP/1.1 200 \r\nContent-Length: 2\r\n\r\n[]";
                        s.write_all(answer).await.unwrap();
                        let _ = s.read(&mut buf).await;
                    }
                });
            }
        });
        let auth = JavaAuthenticator::new(java);
        for _ in 0..5 {
            let outcome = auth.authenticate(&h(&[]), Probe::Authorities).await;
            assert!(
                matches!(outcome, AuthOutcome::Authenticated { .. }),
                "{outcome:?}"
            );
        }
    }
}
