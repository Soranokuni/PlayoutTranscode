//! HTTP hardening and caching (T1-6 / F-06, F-07, F-10).

mod common;

use common::spawn_test_server;
use serde_json::json;

#[tokio::test]
async fn toolchain_status_is_served_from_cache() {
    let s = spawn_test_server().await;

    // The bundled UI polls this every 2 s. It used to spawn `ffmpeg -version`
    // and `ffprobe -version` on every call — two process spawns per second per
    // open tab (F-06). Repeated calls must be cheap and consistent.
    let started = std::time::Instant::now();
    let first = s.get_json("/api/toolchain").await;
    for _ in 0..25 {
        let next = s.get_json("/api/toolchain").await;
        assert_eq!(next, first, "cached toolchain status must not vary");
    }
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "26 toolchain reads took {:?}; the cache is not working",
        started.elapsed()
    );
}

#[tokio::test]
async fn health_stays_cheap_under_repeated_polling() {
    let s = spawn_test_server().await;

    // PlayOut polls health every 5 s and treats it as the liveness signal
    // (handoff §3.5), so it must never do process or disk work.
    let started = std::time::Instant::now();
    for _ in 0..100 {
        let r = s.get("/api/health").await;
        assert_eq!(r.status(), 200);
    }
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "100 health polls took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn diagnostics_reports_database_health_from_quick_check() {
    let s = spawn_test_server().await;

    let first = s.get_json("/api/diagnostics").await;
    assert_eq!(first["database"]["integrity"], "ok");

    // Cached for ten minutes: a second call must not re-run the check.
    let started = std::time::Instant::now();
    let second = s.get_json("/api/diagnostics").await;
    assert_eq!(second["database"]["integrity"], "ok");
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[tokio::test]
async fn oversized_bodies_are_rejected() {
    let s = spawn_test_server().await;

    // Explicit 1 MiB cap rather than relying on axum's implicit default.
    // The limiter rejects on Content-Length and stops reading, so the client
    // sees either 413/400 or a connection abort while it is still writing.
    // Both mean the body was refused; what must never happen is a 2xx.
    let big = "x".repeat(2 * 1024 * 1024);
    let result = s
        .client()
        .post(s.url("/api/assets/batch"))
        .header("content-type", "application/json")
        .body(format!("[\"{}\"]", big))
        .send()
        .await;
    match result {
        Ok(r) => assert!(
            r.status() == 413 || r.status() == 400,
            "a 2 MiB body should be refused, got {}",
            r.status()
        ),
        Err(e) => assert!(
            e.is_request() || e.is_body(),
            "unexpected transport error: {}",
            e
        ),
    }

    // A normal body still works.
    let r = s
        .post_json(
            "/api/assets/batch",
            json!(["3f2504e0-4f89-41d3-9a0c-0305e82c3301"]),
        )
        .await;
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn sse_is_not_subject_to_the_request_timeout() {
    let s = spawn_test_server().await;

    // `/api/events` streams indefinitely; a 30 s request timeout would cut
    // every client. It is mounted outside the timed router, so the stream must
    // open and stay open.
    let r = s
        .client()
        .get(s.url("/api/events"))
        .timeout(std::time::Duration::from_secs(3))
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

    // The v2 alias is mounted the same way.
    let r = s
        .client()
        .get(s.url("/api/v2/events"))
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await
        .expect("GET /api/v2/events");
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn concurrent_requests_all_complete() {
    let s = spawn_test_server().await;

    // The concurrency limit queues rather than rejects, so well past the limit
    // everything must still succeed — and nothing may deadlock, which is what
    // a blocking call left on a Tokio worker would cause (F-07).
    let mut handles = Vec::new();
    for _ in 0..128 {
        let client = s.client().clone();
        let url = s.url("/api/health");
        handles.push(tokio::spawn(async move {
            client.get(url).send().await.map(|r| r.status().as_u16())
        }));
    }
    for h in handles {
        let status = h.await.expect("join").expect("request");
        assert_eq!(status, 200);
    }
}

/// Sent in pieces, over the limit of every other request, and kept out of the
/// watch folder until it was looked at.
#[tokio::test]
async fn an_upload_comes_in_pieces_and_goes_on_where_it_stopped() {
    let s = spawn_test_server().await;
    let size = 3 * 1024 * 1024;
    let r = s.post_json("/api/v2/ingest", json!({ "filename": "a.mp4", "size_bytes": size })).await;
    assert_eq!(r.status(), 201);
    let up: serde_json::Value = r.json().await.unwrap();
    assert_eq!((up["offset"].as_u64(), up["state"].as_str()), (Some(0), Some("receiving")));
    let url = format!("/api/v2/ingest/{}", up["upload_id"].as_str().unwrap());
    let piece = |offset: usize, len: usize| {
        let put = s.client().put(s.url(&format!("{url}?offset={offset}")));
        async move { put.body(vec![7u8; len]).send().await.unwrap() }
    };

    let half = 2 * 1024 * 1024;
    let r = piece(0, half).await;
    assert_eq!(r.status(), 200, "above the 1 MiB of the other routes");
    assert_eq!(s.get_json(&url).await, json!({ "offset": half, "size_bytes": size, "state": "receiving" }));

    let in_capitals = s.client().get(s.url(&url.to_uppercase().replace("/API/V2/INGEST", "/api/v2/ingest"))).send().await.unwrap();
    assert_eq!(in_capitals.json::<serde_json::Value>().await.unwrap()["offset"], half);
    let r = piece(0, 10).await;
    assert_eq!(r.status(), 409);
    let b: serde_json::Value = r.json().await.unwrap();
    assert_eq!((b["error"].as_str(), b["offset"].as_u64()), (Some("offset_mismatch"), Some(half as u64)));

    let r = piece(half, size - half + 1).await;
    assert_eq!(r.status(), 400, "more than was announced");
    assert_eq!(s.get_json(&url).await["offset"], half, "and nothing of it is kept");

    // Complete, but it is no media. Without FFprobe nobody can tell, and it stays.
    let r = piece(half, size - half).await;
    assert!(r.status() == 422 || r.status() == 503, "{}", r.status());
    let there: Vec<_> = std::fs::read_dir(&s.watch_dir).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(there, [playout_transcode::upload::UPLOAD_DIR]);

    let known = r.status() == 503;
    let r = s.client().delete(s.url(&url)).send().await.unwrap();
    assert_eq!(r.status(), if known { 200 } else { 404 });
    assert_eq!(s.get(&url).await.status(), 404);
    assert_eq!(std::fs::read_dir(s.watch_dir.join(playout_transcode::upload::UPLOAD_DIR)).unwrap().count(), 0);
}

#[tokio::test]
async fn an_upload_is_refused_before_anything_is_sent() {
    let s = common::spawn_test_server_with(common::TestServerOptions {
        config: Box::new(|c| c.ingestion.upload_max_gb = 1),
        ..Default::default()
    })
    .await;
    let ok = json!({ "filename": "a.mp4", "size_bytes": 5 });
    for (key, value, status, code) in [
        ("filename", json!("../a.mp4"), 400, "bad_filename"),
        ("filename", json!("..\\a.mp4"), 400, "bad_filename"),
        ("filename", json!("\\\\nas\\share\\a.mp4"), 400, "bad_filename"),
        ("filename", json!("C:a.mp4"), 400, "bad_filename"),
        ("filename", json!("CON.mp4"), 400, "bad_filename"),
        ("filename", json!("a.exe"), 415, "extension_not_accepted"),
        ("size_bytes", json!(1_000_000_001u64), 413, "too_large"),
        ("content_type", json!("nonsense"), 422, "bad_content_type"),
        ("folder", json!("a/../b"), 422, "bad_folder"),
    ] {
        let mut body = ok.clone();
        body[key] = value.clone();
        let r = s.post_json("/api/v2/ingest", body).await;
        assert_eq!(r.status(), status, "{key} {value}");
        assert_eq!(r.json::<serde_json::Value>().await.unwrap()["error"], code, "{key} {value}");
    }
    assert_eq!(std::fs::read_dir(&s.watch_dir).unwrap().count(), 0);
    assert_eq!(s.get("/api/v2/ingest/..%2f..%2fa").await.status(), 422);
    // A page of somebody else can neither announce nor send.
    let foreign = |r: reqwest::RequestBuilder| r.header("Origin", "http://evil.example").send();
    let r = foreign(s.client().post(s.url("/api/v2/ingest")).json(&ok)).await.unwrap();
    assert_eq!(r.status(), 403);
    let r = foreign(s.client().put(s.url("/api/v2/ingest/3f2504e0-4f89-41d3-9a0c-0305e82c3301?offset=0")).body("x")).await.unwrap();
    assert_eq!(r.status(), 403);
    // Every other body has its limit, with a length and without.
    let host = s.url("").trim_start_matches("http://").trim_end_matches('/').to_string();
    for path in ["/api/v2/ingest", "/api/v2/ingest/"] {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut c = tokio::net::TcpStream::connect(&host).await.unwrap();
        let head = format!("POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n");
        c.write_all(head.as_bytes()).await.unwrap();
        // The answer may come, and the line close, before all 2.5 MB are out.
        for _ in 0..40 {
            if c.write_all(format!("10000\r\n{}\r\n", " ".repeat(0x10000)).as_bytes()).await.is_err() {
                break;
            }
        }
        let _ = c.write_all(b"0\r\n\r\n").await;
        let mut said = [0; 12];
        if c.read_exact(&mut said).await.is_ok() {
            assert!(said.starts_with(b"HTTP/1.1 4"), "{path}: {}", String::from_utf8_lossy(&said));
        }
    }
    assert_eq!(s.get("/api/v2/ingest/3f2504e0-4f89-41d3-9a0c-0305e82c3301").await.status(), 404);
}
