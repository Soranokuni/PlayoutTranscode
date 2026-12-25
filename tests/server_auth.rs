//! End-to-end tests for API token authentication (T1-1 / F-02).

mod common;

use common::{spawn_test_server_with, TestServerOptions};
use serde_json::json;

const TOKEN: &str = "test-token-abcdefghijklmnopqrstuvwxyz0123456789";

async fn authed_server() -> common::TestServer {
    spawn_test_server_with(TestServerOptions {
        config: Box::new(|c| c.server.api_token = TOKEN.to_string()),
        ..Default::default()
    })
    .await
}

#[tokio::test]
async fn health_is_reachable_without_a_token() {
    let s = authed_server().await;

    // PlayOut polls this every 5 s as its liveness signal and the web UI needs
    // it before the operator has typed the token.
    for path in ["/api/health", "/api/v2/health"] {
        let r = s.get(path).await;
        assert_eq!(r.status(), 200, "{} must stay token-free", path);
    }
}

#[tokio::test]
async fn protected_routes_require_a_token() {
    let s = authed_server().await;

    for path in [
        "/api/jobs",
        "/api/config",
        "/api/assets",
        "/api/v2/assets",
        "/api/v2/media-root",
    ] {
        let r = s.get(path).await;
        assert_eq!(r.status(), 401, "{} must require a token", path);
        let body: serde_json::Value = r.json().await.expect("json");
        assert_eq!(body["error"], "unauthorized");
    }
}

#[tokio::test]
async fn mutating_routes_require_a_token() {
    let s = authed_server().await;

    let r = s.put_json("/api/config", json!({})).await;
    assert_eq!(r.status(), 401);

    let r = s
        .delete_json("/api/folders/purge", json!({ "folder_path": "/" }))
        .await;
    assert_eq!(r.status(), 401);
}

#[tokio::test]
async fn header_token_is_accepted() {
    let s = authed_server().await;

    let r = s
        .client()
        .get(s.url("/api/jobs"))
        .header("X-Api-Token", TOKEN)
        .send()
        .await
        .expect("GET");
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn bearer_token_is_accepted() {
    let s = authed_server().await;

    let r = s
        .client()
        .get(s.url("/api/jobs"))
        .header("Authorization", format!("Bearer {}", TOKEN))
        .send()
        .await
        .expect("GET");
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn query_token_is_accepted_for_sse() {
    let s = authed_server().await;

    // EventSource cannot set headers, so the stream authenticates via query.
    let r = s
        .client()
        .get(format!("{}?token={}", s.url("/api/events"), TOKEN))
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await
        .expect("GET /api/events");
    assert_eq!(r.status(), 200);
    assert!(r
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .starts_with("text/event-stream"));
}

// ------------------------------------------------- failed-attempt limit (T1)

async fn status_with(s: &common::TestServer, path: &str, token: Option<&str>) -> reqwest::Response {
    let mut req = s.client().get(s.url(path));
    if let Some(t) = token {
        req = req.header("X-Api-Token", t);
    }
    req.send().await.expect("GET")
}

/// Everything here comes from 127.0.0.1, as a browser tab and Aether on the
/// same PC do.
#[tokio::test]
async fn wrong_tokens_are_limited_and_the_right_one_always_passes() {
    let s = authed_server().await;

    let mut limited = None;
    for n in 0..200 {
        let r = status_with(&s, "/api/jobs", Some("wrong")).await;
        if r.status() == 429 {
            limited = Some((n, r));
            break;
        }
        assert_eq!(r.status(), 401);
    }
    let (n, r) = limited.expect("a stream of wrong tokens must end in 429");
    // Aether tells "wrong token" from the first 401, so there must be some.
    assert!(n >= 10, "limited after only {n} attempts");
    let wait: u64 = r
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .expect("Retry-After in seconds");
    assert!((1..=60).contains(&wait), "{wait}");
    let body: serde_json::Value = r.json().await.expect("json");
    assert_eq!(body["error"], "too_many_failed_attempts");

    // Aether, same address, right token: never affected, reads and changes.
    for path in ["/api/v2/assets", "/api/assets", "/api/recycle-bin"] {
        assert_eq!(status_with(&s, path, Some(TOKEN)).await.status(), 200, "{path}");
    }
    let r = s
        .client()
        .post(s.url("/api/assets/batch"))
        .header("X-Api-Token", TOKEN)
        .json(&json!([]))
        .send()
        .await
        .expect("batch");
    assert_eq!(r.status(), 200);

    // Its success must not wipe the record of the one that is guessing.
    assert_eq!(status_with(&s, "/api/jobs", Some("wrong")).await.status(), 429);
    for path in ["/api/health", "/api/v2/health"] {
        assert_eq!(status_with(&s, path, Some("wrong")).await.status(), 200, "{path}");
    }
}

/// A tab somebody left open before a token was set polls every two seconds. It
/// guesses nothing, so it spends nothing, and it keeps getting the 401 that
/// makes the web UI ask for the token.
#[tokio::test]
async fn a_forgotten_tab_without_a_token_does_not_count() {
    let s = authed_server().await;
    for _ in 0..100 {
        assert_eq!(status_with(&s, "/api/jobs", None).await.status(), 401);
        assert_eq!(status_with(&s, "/api/health", None).await.status(), 200);
    }
    assert_eq!(status_with(&s, "/api/v2/assets", Some(TOKEN)).await.status(), 200);
    // And a first typing mistake is still "wrong token", not "too many".
    assert_eq!(status_with(&s, "/api/jobs", Some("typo")).await.status(), 401);
}

#[tokio::test]
async fn health_never_counts_as_a_failed_attempt() {
    let s = authed_server().await;
    for _ in 0..100 {
        assert_eq!(status_with(&s, "/api/v2/health", Some("wrong")).await.status(), 200);
    }
    assert_eq!(status_with(&s, "/api/jobs", Some("wrong")).await.status(), 401);
}

/// A URL ends up in browser history, proxy logs and screenshots. The stream is
/// the one place that has no alternative; everywhere else a token in the URL is
/// treated as no token at all.
#[tokio::test]
async fn query_token_is_ignored_outside_sse() {
    let s = authed_server().await;

    for path in [
        "/api/jobs",
        "/api/assets",
        "/api/v2/assets",
        "/api/config",
        "/api/v2/diagnostics",
    ] {
        let r = s.get(&format!("{path}?token={TOKEN}")).await;
        assert_eq!(r.status(), 401, "{path} must not accept a token in the URL");
    }
    let r = s
        .client()
        .get(format!("{}?token={}", s.url("/api/v2/events"), TOKEN))
        .send()
        .await
        .expect("GET /api/v2/events");
    assert_eq!(r.status(), 200, "both streams still accept it");

    // A token in the URL does not spoil a request that also has the header.
    let r = s
        .client()
        .get(s.url("/api/jobs?token=old"))
        .header("X-Api-Token", TOKEN)
        .send()
        .await
        .expect("GET");
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn sse_without_a_token_is_rejected() {
    let s = authed_server().await;

    let r = s
        .client()
        .get(s.url("/api/events"))
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await
        .expect("GET /api/events");
    assert_eq!(r.status(), 401);
}

#[tokio::test]
async fn a_wrong_token_is_rejected() {
    let s = authed_server().await;

    for bad in [
        "wrong",
        // Same length as the real token, differing in the last byte: the
        // comparison must be constant-time and still reject.
        "test-token-abcdefghijklmnopqrstuvwxyz012345678X",
        "",
    ] {
        let r = s
            .client()
            .get(s.url("/api/jobs"))
            .header("X-Api-Token", bad)
            .send()
            .await
            .expect("GET");
        assert_eq!(r.status(), 401, "token {:?} must be rejected", bad);
    }
}

#[tokio::test]
async fn static_files_do_not_require_a_token() {
    let s = authed_server().await;

    let r = s.get("/").await;
    assert_eq!(r.status(), 200);
    let r = s.get("/assets/app.js").await;
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn config_never_echoes_the_token() {
    let s = authed_server().await;

    let r = s
        .client()
        .get(s.url("/api/config"))
        .header("X-Api-Token", TOKEN)
        .send()
        .await
        .expect("GET");
    assert_eq!(r.status(), 200);
    let body = r.text().await.expect("body");
    assert!(
        !body.contains(TOKEN),
        "GET /api/config must not leak the token: {}",
        body
    );

    let json: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(json["server"]["api_token_set"], true);
    assert!(json["server"].get("api_token").is_none());
}

#[tokio::test]
async fn no_token_configured_means_open_loopback_access() {
    let s = common::spawn_test_server().await;

    let r = s.get("/api/jobs").await;
    assert_eq!(
        r.status(),
        200,
        "with no token configured, loopback access stays open"
    );

    let json = s.get_json("/api/config").await;
    assert_eq!(json["server"]["api_token_set"], false);
}

#[tokio::test]
async fn uploads_require_a_token() {
    let s = authed_server().await;
    let what = json!({ "filename": "a.mp4", "size_bytes": 5 });
    assert_eq!(s.post_json("/api/v2/ingest", what.clone()).await.status(), 401);
    let r = s.client().post(s.url("/api/v2/ingest")).header("X-Api-Token", TOKEN).json(&what).send().await.unwrap();
    assert_eq!(r.status(), 201);
    let up: serde_json::Value = r.json().await.unwrap();
    let url = format!("/api/v2/ingest/{}", up["upload_id"].as_str().unwrap());
    let r = s.client().put(s.url(&format!("{url}?offset=0"))).body("hello").send().await.unwrap();
    assert_eq!(r.status(), 401);
    assert_eq!(s.get(&url).await.status(), 401);
    assert_eq!(s.client().delete(s.url(&url)).send().await.unwrap().status(), 401);
    let r = s.client().get(s.url(&url)).header("X-Api-Token", TOKEN).send().await.unwrap();
    assert_eq!(r.json::<serde_json::Value>().await.unwrap()["offset"], 0, "nothing arrived");
}
