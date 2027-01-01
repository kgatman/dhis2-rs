use std::time::Duration;

use axum::Router;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use diffcheck::{Case, Outcome, Rules, Target, compare, exchange};

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

fn json(body: &'static str) -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/json;charset=UTF-8")],
        body,
    )
}

fn case(path: &str) -> Case {
    Case {
        name: path.into(),
        method: "GET".into(),
        path: path.into(),
        headers: Default::default(),
        body: None,
        tags: vec![],
        live: false,
    }
}

#[tokio::test]
async fn passes_after_normalisation_and_fails_on_real_differences() {
    let java = serve(
        Router::new()
            .route(
                "/a",
                get(|| async { json(r#"{"id":"x","lastUpdated":"2026-01-01"}"#) }),
            )
            .route("/b", get(|| async { json(r#"{"id":"x"}"#) })),
    )
    .await;
    let rust = serve(
        Router::new()
            .route(
                "/a",
                get(|| async { json(r#"{"lastUpdated":"2026-02-02","id":"x"}"#) }),
            )
            .route(
                "/b",
                get(|| async { (StatusCode::CREATED, json(r#"{"id":"y"}"#)) }),
            ),
    )
    .await;

    let t = Duration::from_secs(5);
    let j = Target::new(java.parse().unwrap(), Some(("admin", "district")), t).unwrap();
    let r = Target::new(rust.parse().unwrap(), Some(("admin", "district")), t).unwrap();
    let rules =
        Rules::parse("[[ignore_key]]\nkey = \"lastUpdated\"\nreason = \"timestamp set on write\"")
            .unwrap();

    let a = case("/a");
    let out = compare(
        &a,
        &j.send(&a).await.unwrap(),
        &r.send(&a).await.unwrap(),
        &rules,
    );
    assert_eq!(out, Outcome::Pass);

    let b = case("/b");
    let Outcome::Fail(diffs) = compare(
        &b,
        &j.send(&b).await.unwrap(),
        &r.send(&b).await.unwrap(),
        &rules,
    ) else {
        panic!("expected failure");
    };
    assert!(diffs[0].starts_with("status: java=200 OK rust=201 Created"));
    assert!(
        diffs
            .iter()
            .any(|d| d.contains("-  \"id\": \"x\"") && d.contains("+  \"id\": \"y\""))
    );
}

/// Answers from a list, the last one for ever.
async fn answers(bodies: &'static [&'static str]) -> Target {
    let n = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let url = serve(Router::new().route(
        "/a",
        get(move || {
            let i = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async move { json(bodies[i.min(bodies.len() - 1)]) }
        }),
    ))
    .await;
    Target::new(url.parse().unwrap(), None, Duration::from_secs(5)).unwrap()
}

async fn outcome(java: &Target, rust: &Target, live: bool) -> Outcome {
    let case = Case { live, ..case("/a") };
    let rules = Rules::default();
    let (j, r) = exchange(&case, java, rust, &rules, Duration::ZERO).await;
    compare(&case, &j.unwrap(), &r.unwrap(), &rules)
}

#[tokio::test]
async fn a_live_case_is_repeated_only_while_java_changes() {
    // Java logs a message between the two requests
    const JAVA: &[&str] = &["[1]", "[1,2]"];
    const RUST: &[&str] = &["[1,2]"];
    let (j, r) = (answers(JAVA).await, answers(RUST).await);
    assert_eq!(outcome(&j, &r, true).await, Outcome::Pass);
    let (j, r) = (answers(JAVA).await, answers(RUST).await);
    assert!(matches!(outcome(&j, &r, false).await, Outcome::Fail(_)));
    // a difference while Java stays the same is one, and is not tried again
    let (j, r) = (answers(&["[1]"]).await, answers(&["[2]", "[1]"]).await);
    assert!(matches!(outcome(&j, &r, true).await, Outcome::Fail(_)));
}
