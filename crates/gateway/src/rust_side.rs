//! Running a request through the in-process Rust router.
//!
//! 1. The path is normalised the way Java normalises it before handler lookup (version prefix,
//!    trailing slash, registered extension); the original path and stripped extension travel in
//!    [`RequestContext`].
//! 2. The request is authenticated by Java (`dhis_auth::delegated`), unless disabled.
//! 3. A handler may answer [`JavaFallback`]; the caller then replays the original request to
//!    Java (ADR 0004).
//! 4. `Set-Cookie` headers Java emitted while authenticating are relayed on the Rust response.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use dhis_auth::delegated::{AuthOutcome, JavaAuthenticator};
use dhis_web::http::origin::Origin;
use dhis_web::http::{JavaFallback, RequestContext};
use http::{HeaderMap, Method, Request, Response, Uri, Version, header};
use tower::ServiceExt;
use tracing::{debug, error, info};

use crate::identity::IdentityTracker;
use crate::routes;

/// The parts of a request needed to run it again (on Rust, or on Java after a fallback).
#[derive(Debug, Clone)]
pub struct RequestHead {
    pub method: Method,
    pub uri: Uri,
    pub version: Version,
    pub headers: HeaderMap,
}

impl RequestHead {
    pub fn from_parts(p: &http::request::Parts) -> Self {
        Self {
            method: p.method.clone(),
            uri: p.uri.clone(),
            version: p.version,
            headers: p.headers.clone(),
        }
    }

    pub fn to_request<B>(&self, body: B) -> Request<B> {
        let mut r = Request::new(body);
        *r.method_mut() = self.method.clone();
        *r.uri_mut() = self.uri.clone();
        *r.version_mut() = self.version;
        *r.headers_mut() = self.headers.clone();
        r
    }
}

pub enum RustOutcome {
    Response(Response<axum::body::Body>),
    /// The handler asked for Java to answer.
    Fallback(&'static str),
    /// Java did not authenticate the request; Java should answer it (302/401/...).
    NotAuthenticated,
    /// Java ended the session and told the authentication so; it says that only once.
    SessionExpired(Response<axum::body::Body>),
    /// Authentication could not be checked (Java unreachable).
    Unavailable,
}

pub struct RustSide {
    router: axum::Router,
    auth: Option<JavaAuthenticator>,
    identity: Option<Arc<IdentityTracker>>,
    fallbacks: Mutex<BTreeMap<&'static str, u64>>,
}

impl RustSide {
    pub fn new(
        router: axum::Router,
        auth: Option<JavaAuthenticator>,
        identity: Option<Arc<IdentityTracker>>,
    ) -> Self {
        Self {
            router,
            auth,
            identity,
            fallbacks: Mutex::new(BTreeMap::new()),
        }
    }

    /// Fallbacks to Java so far, by reason. At cutover this must be empty.
    pub fn fallback_counts(&self) -> BTreeMap<&'static str, u64> {
        self.fallbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn fallback(&self, head: &RequestHead, reason: &'static str) -> RustOutcome {
        *self
            .fallbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(reason)
            .or_default() += 1;
        info!(method = %head.method, path = %head.uri.path(), reason, "fallback to Java");
        // the query can carry values worth keeping out of normal logs
        debug!(
            query = head.uri.query().unwrap_or(""),
            reason, "fallback query"
        );
        RustOutcome::Fallback(reason)
    }

    pub async fn run(&self, head: &RequestHead, body: Bytes) -> RustOutcome {
        // Java decides on the origin (`DhisCorsProcessor`) before it authenticates: it rejects
        // origins that are not allowed and adds the CORS headers for the others.
        let origin = Origin::of(&head.headers);
        if origin == Origin::Other {
            return self.fallback(head, "request with an origin");
        }
        if dhis_auth::sessions::basic_username(&head.headers)
            .is_some_and(|u| dhis_auth::sessions::has_edge_whitespace(&u))
        {
            return self.fallback(head, "username with whitespace");
        }
        let (normalized, extension) = routes::normalize(head.uri.path());
        let probe = dhis_web::auth_probe(&normalized);
        let normalized_path = normalized.clone();
        let path_and_query = match head.uri.query() {
            Some(q) => format!("{normalized}?{q}"),
            None => normalized,
        };
        let Ok(uri) = path_and_query.parse::<Uri>() else {
            return self.fallback(head, "unparseable path");
        };
        let mut req = head.to_request(axum::body::Body::from(body));
        *req.uri_mut() = uri;
        req.extensions_mut().insert(RequestContext {
            original_path: head.uri.path().to_string(),
            extension,
        });

        let mut set_cookies = Vec::new();
        let public = dhis_web::is_public(&normalized_path, head.uri.path());
        if let Some(auth) = self.auth.as_ref().filter(|_| !public) {
            match auth.authenticate(&head.headers, probe).await {
                AuthOutcome::Authenticated {
                    mut user,
                    set_cookies: c,
                } => {
                    if let Some(tracker) = &self.identity
                        && dhis_web::needs_identity(&normalized_path)
                    {
                        user.identity = tracker.resolve(&head.headers, &c).await;
                    }
                    req.extensions_mut().insert(user);
                    req.extensions_mut()
                        .insert(dhis_auth::delegated::AuthCookies(c.clone()));
                    set_cookies = c;
                }
                AuthOutcome::NotAuthenticated { .. } => return RustOutcome::NotAuthenticated,
                AuthOutcome::SessionExpired { headers } => {
                    let mut resp = Response::new(axum::body::Body::empty());
                    *resp.status_mut() = http::StatusCode::FOUND;
                    *resp.headers_mut() = headers;
                    return RustOutcome::SessionExpired(resp);
                }
                AuthOutcome::Unavailable(e) => {
                    error!("delegated authentication failed: {e}");
                    return RustOutcome::Unavailable;
                }
            }
        }

        let resp = match self.router.clone().oneshot(req).await {
            Ok(r) => r,
            Err(never) => match never {},
        };
        if let Some(fb) = resp.extensions().get::<JavaFallback>() {
            return self.fallback(head, fb.reason);
        }
        let mut resp = resp;
        for c in set_cookies {
            resp.headers_mut().append(header::SET_COOKIE, c);
        }
        origin.add_headers(&head.headers, resp.headers_mut());
        RustOutcome::Response(resp)
    }
}
