//! Who may come in from another computer, end to end: the keys and their roles.

mod common;

use common::{deps_for, insert_ready_asset, spawn_test_server_with, TestServer, TestServerOptions};
use playout_transcode::config::AppConfig;
use playout_transcode::{db, server};
use reqwest::{Method, Response};
use serde_json::{json, Value};
use std::io::Write;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN: &str = "test-token-abcdefghijklmnopqrstuvwxyz0123456789";
/// Long enough for a slow computer. Nothing waits for it when all is well.
const LONG: Duration = Duration::from_secs(20);

async fn server(config: impl FnOnce(&mut AppConfig) + 'static) -> TestServer {
    spawn_test_server_with(TestServerOptions { config: Box::new(config), ..Default::default() }).await
}

async fn with_token() -> TestServer {
    server(|c| c.server.api_token = TOKEN.into()).await
}

async fn call(s: &TestServer, method: Method, path: &str, key: &str, body: Option<Value>) -> Response {
    let mut req = s.client().request(method, s.url(path)).header("X-Confirm-Destructive", "yes");
    if !key.is_empty() {
        req = req.header("X-Api-Token", key);
    }
    if let Some(b) = body {
        req = req.json(&b);
    }
    req.send().await.expect("send")
}

async fn status(s: &TestServer, method: Method, path: &str, key: &str) -> u16 {
    call(s, method, path, key, None).await.status().as_u16()
}

async fn json_of(r: Response) -> Value {
    r.json().await.expect("json")
}

/// The id of a new key, and the key.
async fn new_key(s: &TestServer, name: &str, role: &str) -> (String, String) {
    let r = call(s, Method::POST, "/api/v2/keys", TOKEN, Some(json!({ "name": name, "role": role }))).await;
    assert_eq!(r.status(), 201);
    assert_eq!(r.headers()["cache-control"], "no-store");
    let made = json_of(r).await;
    assert_eq!((&made["name"], &made["role"]), (&json!(name), &json!(role)));
    (made["id"].as_str().unwrap().into(), made["key"].as_str().unwrap().into())
}

async fn revoke(s: &TestServer, id: &str) {
    let r = call(s, Method::DELETE, &format!("/api/v2/keys/{id}"), TOKEN, None).await;
    assert_eq!((r.status().as_u16(), json_of(r).await), (200, json!({ "success": true })));
}

async fn asset(s: &TestServer, bytes: u64) -> String {
    let uuid = uuid::Uuid::new_v4().to_string();
    let file = s.target_dir.join(format!("{uuid}.mp4"));
    std::fs::File::create(&file).unwrap().set_len(bytes).unwrap();
    insert_ready_asset(&s.pool, &uuid, 1, &file, "A").await;
    let path = file.to_string_lossy();
    db::mark_ready(&s.pool, &uuid, &path, 10_000, true, 25.0, 25, 1, 250, 50, 0, &[], "[0]", None).await.unwrap();
    uuid
}

/// Read until it ends or breaks off.
async fn drained(mut r: Response) -> Result<(), reqwest::Error> {
    let all = async {
        while r.chunk().await?.is_some() {}
        Ok(())
    };
    tokio::time::timeout(LONG, all).await.expect("it goes on")
}

#[tokio::test]
async fn a_key_does_what_its_role_allows_and_no_more() {
    let s = with_token().await;
    let (_, read) = new_key(&s, "monitor", "read").await;
    let (_, aether) = new_key(&s, "Aether", "aether").await;
    let (_, admin) = new_key(&s, "desk", "admin").await;
    let u = asset(&s, 10).await;
    use Method as M;
    // The lowest role that may, for some of each kind. The whole table is
    // compared with the routes in `keys.rs`.
    for (needs, method, path) in [
        (0, M::GET, "/api/assets".to_string()),
        (0, M::GET, format!("/api/v2/assets/{u}")),
        (0, M::GET, "/api/v2/config".into()),
        (0, M::GET, "/api/v2/overview".into()),
        (0, M::HEAD, "/api/assets".into()),
        (0, M::POST, "/api/assets/batch".into()),
        (0, M::POST, "/api/v2/in-use/check".into()),
        (0, M::POST, format!("/api/v2/assets/{u}/play")),
        (1, M::PUT, format!("/api/assets/{u}/trim")),
        (1, M::PUT, format!("/api/assets/{u}/rename")),
        (1, M::POST, "/api/v2/ingest".into()),
        (1, M::PUT, format!("/api/v2/ingest/{u}?offset=0")),
        (1, M::PUT, "/api/v2/host-hint".into()),
        (1, M::DELETE, "/api/folders/purge".into()),
        (1, M::GET, "/api/diagnostics".into()),
        (2, M::PUT, "/api/config".into()),
        (2, M::GET, "/api/logs".into()),
        (2, M::GET, "/api/v2/keys".into()),
        (2, M::POST, "/api/v2/keys".into()),
        (2, M::DELETE, format!("/api/v2/keys/{u}")),
        (2, M::GET, "/api/v2/db/overview".into()),
        (2, M::POST, "/api/service/stop".into()),
        (2, M::POST, "/api/v2/queue/pause".into()),
        (2, M::PUT, "/api/v2/notifications".into()),
        // A method the path does not have: the answer of a key is no hint.
        (2, M::PATCH, "/api/v2/config".into()),
    ] {
        for (has, key) in [(0, &read), (1, &aether), (2, &admin)] {
            let r = call(&s, method.clone(), &path, key, None).await;
            let name = ["read", "aether", "admin"];
            if has >= needs {
                assert!(![401, 403].contains(&r.status().as_u16()), "{method} {path} as {}: {}", name[has], r.status());
            } else {
                assert_eq!(r.status(), 403, "{method} {path} as {}", name[has]);
                let expected = json!({ "error": "role_not_allowed", "role": name[has], "needs": name[needs] });
                assert_eq!(json_of(r).await, expected);
            }
        }
    }
    // What is not there is said to be so, also to a key.
    let nothing = "/api/v2/there-is-no-such-thing";
    assert_eq!(status(&s, M::GET, nothing, &read).await, status(&s, M::GET, nothing, TOKEN).await);
}

/// What the Aether of today asks for, with a key in the place of the token.
#[tokio::test]
async fn an_aether_works_with_a_key_where_it_has_the_token() {
    let s = with_token().await;
    let (_, key) = new_key(&s, "Aether", "aether").await;
    let u = asset(&s, 10).await;
    let ok = |method: Method, path: String, body: Option<Value>| {
        let (s, key) = (&s, &key);
        async move {
            let r = call(s, method.clone(), &path, key, body).await;
            assert!(r.status().is_success(), "{method} {path}: {}", r.status());
            r
        }
    };
    let (put, post, delete) = (|| Method::PUT, || Method::POST, || Method::DELETE);
    ok(Method::GET, "/api/assets".into(), None).await;
    ok(Method::GET, "/api/v2/media-root".into(), None).await;
    ok(Method::GET, "/api/folders/colors".into(), None).await;
    ok(put(), format!("/api/assets/{u}/trim"), Some(json!({ "trim_in_ms": 0, "trim_out_ms": 5000 }))).await;
    ok(put(), format!("/api/assets/{u}/rating"), Some(json!({ "rating": "K" }))).await;
    ok(put(), format!("/api/assets/{u}/rename"), Some(json!({ "display_name": "B" }))).await;
    ok(put(), format!("/api/assets/{u}/move"), Some(json!({ "virtual_folder": "/news" }))).await;
    ok(put(), "/api/folders/colors".into(), Some(json!({ "virtual_folder": "/news", "color": "#ff0000" }))).await;
    let clip = json!({ "display_name": "C", "trim_in_ms": 0, "trim_out_ms": 1000 });
    ok(post(), format!("/api/assets/{u}/subclip"), Some(clip)).await;
    ok(post(), format!("/api/assets/{u}/trash"), None).await;
    ok(Method::GET, "/api/recycle-bin".into(), None).await;
    ok(post(), format!("/api/assets/{u}/restore"), None).await;
    ok(post(), "/api/folders/trash".into(), Some(json!({ "folder_path": "/news" }))).await;
    ok(delete(), "/api/recycle-bin/purge".into(), None).await;
}

#[tokio::test]
async fn keys_are_made_listed_and_taken_back() {
    let s = with_token().await;
    let refused = |body: Value| {
        let s = &s;
        async move {
            let r = call(s, Method::POST, "/api/v2/keys", TOKEN, Some(body)).await;
            (r.status().as_u16(), json_of(r).await["error"].as_str().unwrap_or("").to_string())
        }
    };
    for name in ["", "  ", "a\nb", &"x".repeat(65)] {
        assert_eq!(refused(json!({ "name": name, "role": "read" })).await, (422, "bad_name".into()), "{name:?}");
    }
    for role in ["", "root", "Admin"] {
        assert_eq!(refused(json!({ "name": "a", "role": role })).await, (422, "bad_role".into()), "{role:?}");
    }

    let (id, key) = new_key(&s, "Στούντιο 1", "read").await;
    assert!(key.starts_with("ak_") && key.len() == 46, "{}", key.len());
    let session = |key: String| async { json_of(call(&s, Method::GET, "/api/v2/session", &{ key }, None).await).await };
    assert_eq!(session(key.clone()).await, json!({ "role": "read", "key_id": id, "name": "Στούντιο 1", "https": false }));
    assert_eq!(session(TOKEN.into()).await, json!({ "role": "admin", "key_id": null, "name": null, "https": false }));

    let list = json_of(call(&s, Method::GET, "/api/v2/keys", TOKEN, None).await).await;
    let one = &list["keys"][0];
    assert_eq!((&one["id"], &one["role"], &one["made_by"]), (&json!(id), &json!("read"), &json!("page")));
    assert!(one["created_at"].is_string() && one["last_used_at"].is_string(), "{one}");
    assert_eq!(one.as_object().unwrap().len(), 6, "neither the key nor its hash: {one}");

    let path = format!("/api/v2/keys/{id}");
    let r = s.client().delete(s.url(&path)).header("X-Api-Token", TOKEN).send().await.unwrap();
    assert_eq!(r.status(), 428, "not without being asked twice");
    revoke(&s, &id).await;
    assert_eq!(status(&s, Method::GET, "/api/assets", &key).await, 401);
    let r = call(&s, Method::DELETE, &path, TOKEN, None).await;
    assert_eq!((r.status().as_u16(), json_of(r).await), (404, json!({ "error": "key_not_found" })));
    assert_eq!(json_of(call(&s, Method::GET, "/api/v2/keys", TOKEN, None).await).await, json!({ "keys": [] }));
}

#[tokio::test]
async fn of_many_at_once_only_as_many_as_fit_become_keys() {
    let s = with_token().await;
    let tries = (0..40).map(|n| {
        let req = s.client().post(s.url("/api/v2/keys")).header("X-Api-Token", TOKEN);
        tokio::spawn(req.json(&json!({ "name": format!("k{n}"), "role": "read" })).send())
    });
    let mut made = 0;
    for t in tries.collect::<Vec<_>>() {
        let r = t.await.unwrap().unwrap();
        match r.status().as_u16() {
            201 => made += 1,
            409 => assert_eq!(json_of(r).await, json!({ "error": "too_many_keys" })),
            other => panic!("{other}"),
        }
    }
    assert_eq!((made, db::list_keys(&s.pool).await.unwrap().len()), (32, 32));
}

/// On the PC itself, without a token: as before for everybody but a key.
#[tokio::test]
async fn without_a_token_a_key_counts_and_everything_else_stays_open() {
    let s = server(|_| {}).await;
    let r = call(&s, Method::POST, "/api/v2/keys", "", Some(json!({ "name": "a", "role": "read" }))).await;
    let made = json_of(r).await;
    let (id, key) = (made["id"].as_str().unwrap(), made["key"].as_str().unwrap());
    assert_eq!(status(&s, Method::GET, "/api/assets", key).await, 200);
    assert_eq!(status(&s, Method::GET, "/api/logs", key).await, 403);
    assert_eq!(status(&s, Method::DELETE, &format!("/api/v2/keys/{id}"), "").await, 200);
    assert_eq!(status(&s, Method::GET, "/api/assets", key).await, 401, "a key that was taken back is told so");
    assert_eq!(status(&s, Method::GET, "/api/assets", "").await, 200);
    assert_eq!(status(&s, Method::GET, "/api/logs", "").await, 200);
    assert_eq!(status(&s, Method::GET, "/api/assets", "left-from-an-older-setup").await, 200);
}

#[tokio::test]
async fn without_a_token_nobody_makes_a_key_that_opens_everything_later() {
    let s = server(|_| {}).await;
    let r = call(&s, Method::POST, "/api/v2/keys", "", Some(json!({ "name": "a", "role": "admin" }))).await;
    assert_eq!((r.status().as_u16(), json_of(r).await), (409, json!({ "error": "token_needed" })));
    assert!(db::list_keys(&s.pool).await.unwrap().is_empty());
}

#[tokio::test]
async fn the_token_opens_also_when_the_keys_cannot_be_read() {
    let s = with_token().await;
    let r = |sql: &'static str| sqlx::query(sql).execute(&*s.pool);
    r("ALTER TABLE api_keys RENAME TO away").await.unwrap();
    let key = format!("ak_{}", "x".repeat(43));
    let answer = call(&s, Method::GET, "/api/assets", &key, None).await;
    assert_eq!((answer.status().as_u16(), json_of(answer).await), (503, json!({ "error": "database_unavailable" })));
    assert_eq!(status(&s, Method::GET, "/api/assets", TOKEN).await, 200);
    r("ALTER TABLE away RENAME TO api_keys").await.unwrap();
    assert_eq!(status(&s, Method::GET, "/api/assets", &key).await, 401, "it reads them as soon as it can");
}

/// The service and its database say the same, also when nobody waits.
#[tokio::test]
async fn keys_are_made_and_taken_back_whole_when_the_client_leaves() {
    let s = with_token().await;
    let addr = s.addr;
    let send = |request: String| async move {
        let mut wire = tokio::net::TcpStream::connect(addr).await.unwrap();
        wire.write_all(request.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_micros(300)).await;
    };
    let head = format!("Host: 127.0.0.1:{}\r\nX-Api-Token: {TOKEN}\r\nX-Confirm-Destructive: yes\r\n", s.port);
    let body = json!({ "name": "a", "role": "read" }).to_string();
    let make = format!(
        "POST /api/v2/keys HTTP/1.1\r\n{head}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let shown = || async { json_of(call(&s, Method::GET, "/api/v2/keys", TOKEN, None).await).await["keys"].as_array().unwrap().clone() };
    let same = || async {
        // Until nothing moves any more.
        let started = std::time::Instant::now();
        loop {
            let (memory, rows) = (shown().await.len(), db::list_keys(&s.pool).await.unwrap().len());
            tokio::time::sleep(Duration::from_millis(100)).await;
            if memory == rows && shown().await.len() == memory {
                return memory;
            }
            assert!(started.elapsed() < LONG, "{memory} and {rows}");
        }
    };
    for _ in 0..20 {
        send(make.clone()).await;
    }
    let made = same().await;
    assert!(made > 0, "none got as far");
    for key in shown().await {
        send(format!("DELETE /api/v2/keys/{} HTTP/1.1\r\n{head}\r\n", key["id"].as_str().unwrap())).await;
    }
    assert!(same().await < made, "none got as far");
}

#[tokio::test]
async fn wrong_keys_are_counted_and_the_right_one_still_opens() {
    let s = with_token().await;
    let (_, key) = new_key(&s, "a", "read").await;
    let wrong = format!("ak_{}", "x".repeat(43));
    for _ in 0..30 {
        assert_eq!(status(&s, Method::GET, "/api/assets", &wrong).await, 401);
    }
    assert_eq!(status(&s, Method::GET, "/api/assets", &wrong).await, 429);
    assert_eq!(status(&s, Method::GET, "/api/assets", &key).await, 200);
    assert_eq!(status(&s, Method::GET, "/api/assets", TOKEN).await, 200);
}

#[tokio::test]
async fn open_events_end_with_their_key_and_only_those() {
    let s = with_token().await;
    let (id, key) = new_key(&s, "a", "read").await;
    let (_, other) = new_key(&s, "b", "read").await;
    let open = |key: String| async {
        let mut r = s.get(&format!("/api/v2/events?token={}", { key })).await;
        assert_eq!(r.status(), 200);
        let first = r.chunk().await.unwrap().unwrap();
        assert!(first.starts_with(b"event: connected"), "{first:?}");
        r
    };
    let (gone, mut stays, mut page) = (open(key.clone()).await, open(other).await, open(TOKEN.into()).await);
    revoke(&s, &id).await;
    assert!(drained(gone).await.is_err(), "it breaks off");
    assert_eq!(s.get(&format!("/api/v2/events?token={key}")).await.status(), 401);
    // The others hear what comes next.
    let frame = playout_transcode::jobs::SseFrame { event: "notice".into(), data: "{}".into() };
    s.jobs.event_sender().send(std::sync::Arc::new(frame)).unwrap();
    for r in [&mut stays, &mut page] {
        let next = tokio::time::timeout(LONG, r.chunk()).await.expect("quiet").unwrap().unwrap();
        assert!(next.starts_with(b"event: notice"), "{next:?}");
    }
}

#[tokio::test]
async fn an_upload_stops_with_its_key_and_another_goes_on_from_there() {
    let s = with_token().await;
    let (id, key) = new_key(&s, "a", "aether").await;
    let (_, other) = new_key(&s, "b", "aether").await;
    let what = json!({ "filename": "a.mxf", "size_bytes": 3_000_000 });
    let upload = json_of(call(&s, Method::POST, "/api/v2/ingest", &key, Some(what)).await).await;
    let upload = upload["upload_id"].as_str().unwrap();

    let mut wire = tokio::net::TcpStream::connect(s.addr).await.unwrap();
    let head = format!(
        "PUT /api/v2/ingest/{upload}?offset=0 HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Api-Token: {key}\r\n\
         Content-Length: 3000000\r\n\r\n",
        s.port
    );
    wire.write_all(head.as_bytes()).await.unwrap();
    wire.write_all(&vec![7; 1_000_000]).await.unwrap();
    // Until some of it is in the file: the request is then well under way.
    let part = s.watch_dir.join(".playout-upload");
    let arrived = || {
        let files = std::fs::read_dir(&part).unwrap().flatten();
        files.map(|f| std::fs::metadata(f.path()).map_or(0, |m| m.len())).max().unwrap_or(0)
    };
    // The writer keeps up to 1 MB back, so a second one pushes it out.
    wire.write_all(&vec![7; 1_000_000]).await.unwrap();
    let started = std::time::Instant::now();
    while arrived() < 900_000 {
        assert!(started.elapsed() < LONG, "{}", arrived());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    revoke(&s, &id).await;
    let mut answer = Vec::new();
    // It ends without the rest of the file: with an answer or without one.
    let _ = tokio::time::timeout(LONG, wire.read_to_end(&mut answer)).await.expect("it waits for the rest");
    assert!(!String::from_utf8_lossy(&answer).starts_with("HTTP/1.1 200"));

    let path = format!("/api/v2/ingest/{upload}");
    assert_eq!(status(&s, Method::GET, &path, &key).await, 401);
    let at = json_of(call(&s, Method::GET, &path, &other, None).await).await;
    let offset = at["offset"].as_u64().unwrap();
    assert!((900_000..3_000_000).contains(&offset) && at["state"] == "receiving", "{at}");
    let req = s.client().put(s.url(&format!("{path}?offset={offset}"))).header("X-Api-Token", &other);
    let r = req.body(vec![7; 1000]).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(json_of(r).await["offset"], offset + 1000);
}

/// What had begun is done whole and answered, and the rest is not done at all.
#[tokio::test]
async fn a_change_that_had_begun_is_finished_when_its_key_goes() {
    let s = with_token().await;
    let (id, key) = new_key(&s, "a", "aether").await;
    let u = asset(&s, 10).await;
    // Below the number of wrong keys that would get a 429.
    let changes = (0..28).map(|n| {
        let req = s.client().post(s.url(&format!("/api/assets/{u}/subclip"))).header("X-Api-Token", &key);
        tokio::spawn(req.json(&json!({ "display_name": format!("c{n}"), "trim_in_ms": n, "trim_out_ms": 1000 })).send())
    });
    let changes: Vec<_> = changes.collect();
    revoke(&s, &id).await;
    let mut done = 0;
    for c in changes {
        let status = c.await.unwrap().expect("an answer").status().as_u16();
        done += usize::from(status == 201);
        assert!([201, 401].contains(&status), "{status}");
    }
    let all = json_of(call(&s, Method::GET, "/api/assets", TOKEN, None).await).await;
    assert_eq!(all.as_array().unwrap().len(), 1 + done, "each clip was answered, and no other is there");
}

#[tokio::test]
async fn a_change_that_was_still_on_its_way_is_not_done_and_says_why() {
    let s = with_token().await;
    let (id, key) = new_key(&s, "a", "aether").await;
    let u = asset(&s, 10).await;
    let body = json!({ "display_name": "B" }).to_string();
    let mut wire = tokio::net::TcpStream::connect(s.addr).await.unwrap();
    let head = format!(
        "PUT /api/assets/{u}/rename HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Api-Token: {key}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        s.port,
        body.len(),
        &body[..5]
    );
    wire.write_all(head.as_bytes()).await.unwrap();
    // `last_used_at` says that it is inside.
    let started = std::time::Instant::now();
    while db::list_keys(&s.pool).await.unwrap()[0].last_used_at.is_none() {
        assert!(started.elapsed() < LONG);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    revoke(&s, &id).await;
    let mut answer = vec![0; 12];
    tokio::time::timeout(LONG, wire.read_exact(&mut answer)).await.expect("it waits for the rest").unwrap();
    assert_eq!(String::from_utf8_lossy(&answer), "HTTP/1.1 401");
    let now = json_of(call(&s, Method::GET, &format!("/api/assets/{u}"), TOKEN, None).await).await;
    assert_eq!(now["display_name"], "A");
}

#[tokio::test]
async fn a_film_that_plays_ends_with_the_key_it_was_asked_with() {
    let s = with_token().await;
    let (id, key) = new_key(&s, "a", "read").await;
    // More than any buffer between the disk and a client that does not read.
    let u = asset(&s, 512 * 1024 * 1024).await;
    let ticket = |key: &str| {
        let (s, key, path) = (&s, key.to_string(), format!("/api/v2/assets/{u}/play"));
        async move { json_of(call(s, Method::POST, &path, &key, None).await).await["url"].as_str().unwrap().to_string() }
    };
    let (gone, stays) = (ticket(&key).await, ticket(TOKEN).await);
    let playing = s.get(&gone).await;
    assert_eq!(playing.status(), 200);
    revoke(&s, &id).await;
    assert!(drained(playing).await.is_err(), "it breaks off");
    assert_eq!(s.get(&gone).await.status(), 404);
    assert_eq!(s.client().head(s.url(&stays)).send().await.unwrap().status(), 200);
}

#[tokio::test]
async fn keys_outlive_a_restart_and_the_database_has_only_their_hash() {
    let s = with_token().await;
    let (_, kept) = new_key(&s, "kept", "aether").await;
    let (id, gone) = new_key(&s, "gone", "aether").await;
    revoke(&s, &id).await;
    sqlx::query("INSERT INTO api_keys VALUES ('x', 'later', 'engineer', ?1, 'page', '2030-01-01T00:00:00Z', NULL)")
        // Of `ak_later`.
        .bind(sha256_hex("ak_later"))
        .execute(&*s.pool)
        .await
        .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let again = server::build_router(port, "127.0.0.1", deps_for(&s, |c| c.server.api_token = TOKEN.into()));
    tokio::spawn(async move { axum::serve(listener, again).await });
    let ask = |key: String| async move {
        let req = s_client().get(format!("http://127.0.0.1:{port}/api/v2/session")).header("X-Api-Token", key);
        req.send().await.unwrap().status().as_u16()
    };
    assert_eq!(ask(kept.clone()).await, 200);
    assert_eq!(ask(gone).await, 401);
    assert_eq!(ask("ak_later".into()).await, 401, "a role of a newer version opens nothing");

    let rows = db::list_keys(&s.pool).await.unwrap();
    let row = rows.iter().find(|r| r.name == "kept").unwrap();
    assert_eq!(row.key_hash, sha256_hex(&kept));
    for file in std::fs::read_dir(s.root.join("data")).unwrap().flatten() {
        let bytes = std::fs::read(file.path()).unwrap_or_default();
        assert!(!bytes.windows(kept.len()).any(|w| w == kept.as_bytes()), "{:?}", file.path());
    }
}

fn s_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn log() -> &'static parking_lot::Mutex<Vec<u8>> {
    static LOG: parking_lot::Mutex<Vec<u8>> = parking_lot::Mutex::new(Vec::new());
    static ONCE: std::sync::Once = std::sync::Once::new();
    struct Sink;
    impl Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            LOG.lock().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    ONCE.call_once(|| {
        // The client of these tests is in this process too, and is not ours.
        let filter = tracing_subscriber::EnvFilter::new("trace,reqwest=off,hyper_util=off");
        tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(|| Sink).init();
    });
    &LOG
}

#[tokio::test]
async fn the_log_names_a_key_and_never_shows_it() {
    let log = log();
    let s = with_token().await;
    let name = format!("n-{}", uuid::Uuid::new_v4());
    let (id, key) = new_key(&s, &name, "aether").await;
    let u = asset(&s, 10).await;
    let body = json!({ "display_name": "B" });
    assert_eq!(call(&s, Method::PUT, &format!("/api/assets/{u}/rename"), &key, Some(body)).await.status(), 200);
    assert_eq!(status(&s, Method::GET, "/api/logs", &key).await, 403);
    assert_eq!(status(&s, Method::POST, "/api/v2/play/its-ticket", &key).await, 403);
    assert_eq!(status(&s, Method::GET, &format!("/api/v2/events?token={key}x"), "").await, 401);
    drop(s.get(&format!("/api/v2/events?token={key}")).await);
    revoke(&s, &id).await;
    assert_eq!(status(&s, Method::GET, "/api/assets", &key).await, 401);

    let text = String::from_utf8_lossy(&log.lock()).into_owned();
    let of = |what: &str| text.lines().filter(|l| l.contains(what)).collect::<Vec<_>>();
    for line in [
        format!("name=\"{name}\" role=\"aether\""),
        format!("key=\"{name}\" display_name=\"B\""),
        format!("revoked=\"{name}\""),
        format!("the key \"{name}\" may not GET /api/logs"),
    ] {
        assert_eq!(of(&line).len(), 1, "{line}: {:#?}", of(&name));
    }
    assert!(of("its-ticket").is_empty(), "{:#?}", of("its-ticket"));
    assert!(of(&key).is_empty(), "{:#?}", of(&key));
    assert!(of(&sha256_hex(&key)).is_empty(), "{:#?}", of(&sha256_hex(&key)));
}
