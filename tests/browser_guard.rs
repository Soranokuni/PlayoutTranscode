//! What a browser may do to the API, and under which names the service answers
//! (T1, PLAN §4.3). The other half of each rule is that the Aether of
//! `baseline-2026-12`, which cannot be changed, never notices it.

mod common;

use common::{spawn_test_server_with, status_line, TestServer, TestServerOptions};
use reqwest::Method;
use serde_json::json;

const TOKEN: &str = "test-token-abcdefghijklmnopqrstuvwxyz0123456789";
const UUID: &str = "3f2504e0-4f89-41d3-9a0c-0305e82c3301";

async fn server(bind: &'static str, allowed_hosts: &[&str]) -> TestServer {
    let hosts = allowed_hosts.iter().map(|h| h.to_string()).collect();
    spawn_test_server_with(TestServerOptions {
        config: Box::new(move |c| {
            c.server.bind_address = bind.into();
            c.server.api_token = TOKEN.into();
            c.server.allowed_hosts = hosts;
        }),
        ..Default::default()
    })
    .await
}

async fn send(s: &TestServer, method: Method, path: &str, headers: &[(&str, &str)]) -> (u16, String) {
    let mut req = s.client().request(method, s.url(path)).header("X-Api-Token", TOKEN);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let r = req.json(&json!([UUID])).send().await.expect("send");
    (r.status().as_u16(), r.text().await.unwrap_or_default())
}

// ------------------------------------------------------------ client header

#[tokio::test]
async fn a_browser_change_needs_the_client_header() {
    let s = server("127.0.0.1", &[]).await;
    // Sec-Fetch-Site alone counts: a same-origin GET-turned-POST from a form
    // can arrive without Origin, and "same-origin" is no proof either, because
    // that is what a rebound name looks like.
    for marker in [
        ("Origin", "https://evil.example"),
        ("Origin", "null"),
        ("Sec-Fetch-Site", "cross-site"),
        ("Sec-Fetch-Site", "same-origin"),
    ] {
        for (method, path) in [
            (Method::POST, "/api/assets/batch"),
            (Method::POST, "/api/v2/recycle-bin/auto-purge"),
            (Method::PUT, "/api/config"),
            (Method::DELETE, "/api/recycle-bin/purge"),
        ] {
            let (status, body) = send(&s, method.clone(), path, &[marker]).await;
            assert_eq!(status, 403, "{method} {path} with {marker:?}: {body}");
            assert!(body.contains("client_header_required"), "{body}");
            // An empty value is what a proxy that strips it would leave.
            let (status, _) =
                send(&s, method.clone(), path, &[marker, ("X-Aether-Client", " ")]).await;
            assert_eq!(status, 403, "{method} {path}: empty header");
            let (status, body) =
                send(&s, method.clone(), path, &[marker, ("X-Aether-Client", "web-ui")]).await;
            assert_ne!(status, 403, "{method} {path} with the header: {body}");
        }
        let (status, _) = send(&s, Method::GET, "/api/assets", &[marker]).await;
        assert_eq!(status, 200, "reads are not affected ({marker:?})");
    }
}

#[tokio::test]
async fn a_script_with_a_browser_user_agent_is_not_a_browser() {
    // Windows PowerShell sends "Mozilla/5.0 ...". It has no page to abuse.
    let s = server("127.0.0.1", &[]).await;
    let ua = ("User-Agent", "Mozilla/5.0 (Windows NT; Windows NT 10.0) WindowsPowerShell/5.1");
    let (status, body) = send(&s, Method::POST, "/api/assets/batch", &[ua]).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn the_preflight_offers_the_client_header() {
    let s = server("127.0.0.1", &[]).await;
    let r = s
        .client()
        .request(Method::OPTIONS, s.url("/api/config"))
        .header("Origin", format!("http://127.0.0.1:{}", s.port))
        .header("Access-Control-Request-Method", "PUT")
        .header("Access-Control-Request-Headers", "x-aether-client")
        .send()
        .await
        .expect("preflight");
    let allowed = r
        .headers()
        .get("access-control-allow-headers")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(allowed.contains("x-aether-client"), "{allowed}");
}

/// Every kind of call the baseline Aether makes (its `ingestor_api.rs`): from
/// Rust, `X-Api-Token`, no `Origin`, nothing it does not know about.
#[tokio::test]
async fn the_baseline_aether_works_unchanged() {
    for bind in ["127.0.0.1", "0.0.0.0"] {
        let s = server(bind, &[]).await;
        let media = s.target_dir.join("videos").join("a.mp4");
        common::insert_ready_asset(&s.pool, UUID, 1, &media, "A").await;
        let path = media.to_string_lossy();
        playout_transcode::db::mark_ready(
            &s.pool, UUID, &path, 10_000, true, 25.0, 25, 1, 250, 50, 0, &[], "[0,2000]", None,
        )
        .await
        .expect("mark_ready");

        let aether = |method: Method, path: &str| {
            s.client().request(method, s.url(path)).header("X-Api-Token", TOKEN)
        };
        for path in [
            "/api/v2/health",
            "/api/health",
            "/api/v2/assets?limit=500&offset=0",
            "/api/assets?limit=500&offset=0",
            "/api/v2/assets/3f2504e0-4f89-41d3-9a0c-0305e82c3301",
            "/api/assets/3f2504e0-4f89-41d3-9a0c-0305e82c3301",
            "/api/recycle-bin",
            "/api/folders/colors",
            "/api/v2/media-root",
            "/api/diagnostics",
        ] {
            let r = aether(Method::GET, path).send().await.expect("GET");
            assert_eq!(r.status(), 200, "{bind}: GET {path}");
        }

        let r = aether(Method::POST, "/api/assets/batch")
            .json(&json!([UUID]))
            .send()
            .await
            .expect("batch");
        assert_eq!(r.status(), 200, "{bind}: batch is how Aether reads known assets");
        let body: serde_json::Value = r.json().await.expect("json");
        assert_eq!(body[UUID]["uuid"], UUID);

        let edits = [
            (Method::PUT, format!("/api/assets/{UUID}/trim"), json!({"trim_in_ms": 1000, "trim_out_ms": 9000})),
            (Method::POST, format!("/api/assets/{UUID}/subclip"), json!({"display_name": "Part", "trim_in_ms": 2000, "trim_out_ms": 4000})),
            (Method::PUT, format!("/api/assets/{UUID}/rating"), json!({"rating": "12"})),
            (Method::PUT, format!("/api/assets/{UUID}/tp"), json!({"tp": ""})),
            (Method::PUT, format!("/api/assets/{UUID}/rename"), json!({"display_name": "B"})),
            (Method::PUT, format!("/api/assets/{UUID}/move"), json!({"virtual_folder": "/Shows"})),
            (Method::PUT, "/api/folders/colors".into(), json!({"virtual_folder": "/Shows", "color": "red"})),
            (Method::POST, format!("/api/assets/{UUID}/trash"), json!(null)),
            (Method::POST, format!("/api/assets/{UUID}/restore"), json!({"target_folder": null})),
            (Method::POST, "/api/folders/restore".into(), json!({"folder_path": "/Shows", "fallback_to_root": true})),
        ];
        for (method, path, body) in edits {
            let r = aether(method.clone(), &path).json(&body).send().await.expect("edit");
            let status = r.status();
            assert!(status.is_success(), "{bind}: {method} {path}: {status} {}", r.text().await.unwrap_or_default());
        }

        let destructive = [
            (Method::DELETE, format!("/api/assets/{UUID}/purge"), json!(null)),
            (Method::POST, "/api/folders/trash".to_string(), json!({"folder_path": "/Shows"})),
            (Method::POST, "/api/recycle-bin/auto-purge".into(), json!({"policy": "30d"})),
            (Method::DELETE, "/api/folders/purge".into(), json!({"folder_path": "/Shows"})),
            (Method::DELETE, "/api/recycle-bin/purge".into(), json!(null)),
        ];
        for (method, path, body) in destructive {
            let r = aether(method.clone(), &path)
                .header("X-Confirm-Destructive", "yes")
                .json(&body)
                .send()
                .await
                .expect("destructive");
            let status = r.status().as_u16();
            assert_eq!(status, 200, "{bind}: {method} {path}: {}", r.text().await.unwrap_or_default());
        }
    }
}

// --------------------------------------------------------------- Host guard

async fn host_status(s: &TestServer, host: &str) -> String {
    let resp = s.raw_request("GET /api/health HTTP/1.1", host).await;
    status_line(&resp).to_string()
}

#[tokio::test]
async fn a_network_bind_answers_to_addresses_its_own_name_and_the_listed_names() {
    let s = server("0.0.0.0", &["ingest.station.example"]).await;
    let own = playout_transcode::server::own_host_names();
    assert!(!own.is_empty(), "this computer has a name");

    let mut good = vec![
        "127.0.0.1".to_string(),
        "localhost".into(),
        "LOCALHOST.".into(),
        "192.168.1.20".into(),
        "[fe80::1]".into(),
        "ingest.station.example".into(),
        "Ingest.Station.Example.".into(),
    ];
    good.extend(own.iter().cloned());
    good.extend(own.iter().map(|n| n.to_ascii_uppercase()));
    for name in good {
        for host in [name.clone(), format!("{}:{}", name, s.port)] {
            let line = host_status(&s, &host).await;
            assert!(line.contains("200"), "{host}: {line}");
        }
    }

    for bad in [
        "evil.example",
        "station.example",
        "x.ingest.station.example",
        "192.168.1.20.evil.example",
        "[evil.example]",
        "127.0.0.1@evil.example",
        "127.0.0.1:80@evil.example",
        "0x7f.1",
        "0177.0.0.1",
        "127.0.0.1%00.evil.example",
        "127.0.0.1:",
        "127.0.0.1:99999",
        "..",
        "a b",
    ] {
        let line = host_status(&s, bad).await;
        assert!(line.contains("421"), "{bad}: {line}");
    }
}

#[tokio::test]
async fn the_421_says_which_key_to_change() {
    let s = server("0.0.0.0", &[]).await;
    let resp = s.raw_request("GET /api/v2/assets HTTP/1.1", "media-pc.example:4353").await;
    let body: serde_json::Value = serde_json::from_str(common::raw_body(&resp)).expect(&resp);
    assert_eq!(body["error"], "misdirected_request");
    let message = body["message"].as_str().expect("message");
    for needle in ["media-pc.example", "allowed_hosts", "[server]"] {
        assert!(message.contains(needle), "{message}");
    }
}

/// A reverse proxy on the same PC forwards the public name to a loopback bind.
#[tokio::test]
async fn a_loopback_bind_accepts_a_listed_name_and_nothing_else_new() {
    let s = server("127.0.0.1", &["ingest.station.example"]).await;
    assert!(host_status(&s, "ingest.station.example").await.contains("200"));
    assert!(host_status(&s, "192.168.1.20").await.contains("421"));
    assert!(host_status(&s, "evil.example").await.contains("421"));
}
