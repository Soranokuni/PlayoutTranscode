//! Pairing and the check of the folder, end to end, on loopback only.

mod common;
#[path = "common/encrypted.rs"]
mod encrypted;
#[path = "common/log.rs"]
mod log;

use common::{deps_for, spawn_test_server_with, TestServer, TestServerOptions};
use encrypted::{ask, connect};
use reqwest::Method;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::time::Duration;

const TOKEN: &str = "test-token-abcdefghijklmnopqrstuvwxyz0123456789";
const LETTERS: &str = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CLIENT: (&str, &str) = ("X-Aether-Client", "aether");

async fn server() -> TestServer {
    let config = |c: &mut playout_transcode::config::AppConfig| c.server.api_token = TOKEN.into();
    spawn_test_server_with(TestServerOptions { config: Box::new(config), ..Default::default() }).await
}

async fn admin(s: &TestServer, method: Method, path: &str, body: Value) -> (u16, Value) {
    let r = s.client().request(method, s.url(path)).header("X-Api-Token", TOKEN).header("X-Confirm-Destructive", "yes");
    let r = r.json(&body).send().await.expect("send");
    (r.status().as_u16(), r.json().await.unwrap_or_default())
}

async fn opened(s: &TestServer) -> SocketAddr {
    let port = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
    let body = json!({ "enabled": true, "port": port, "bind_address": "127.0.0.1" });
    assert_eq!(admin(s, Method::PUT, "/api/v2/tls", body).await.1["state"], "on");
    ([127, 0, 0, 1], port).into()
}

/// What Aether does with the code, written from the contract and not with the
/// code of the service.
struct Typed {
    check: u64,
    secret: [u8; 5],
}

fn typed(code: &str) -> Typed {
    let all = code.replace('-', "").chars().fold(0u64, |n, c| n << 5 | LETTERS.find(c).unwrap() as u64);
    let secret = (all & ((1 << 40) - 1)).to_be_bytes()[3..].try_into().unwrap();
    Typed { check: all >> 40, secret }
}

impl Typed {
    fn mac(&self, what: &str, fingerprint: &[u8]) -> String {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &self.secret);
        let tag = ring::hmac::sign(&key, &[what.as_bytes(), b"\0", fingerprint].concat());
        tag.as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn is_shown_by(&self, fingerprint: &[u8]) -> bool {
        u64::from_str_radix(&self.mac("aether-pair-check-v1", fingerprint)[..5], 16).unwrap() == self.check
    }

    fn proof(&self, fingerprint: &[u8]) -> String {
        self.mac("aether-pair-proof-v1", fingerprint)
    }
}

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect()
}

async fn code(s: &TestServer) -> (String, Value) {
    let (status, body) = admin(s, Method::POST, "/api/v2/pairing", json!({})).await;
    assert_eq!(status, 201, "{body}");
    (body["code"].as_str().unwrap().to_string(), body)
}

async fn plain_pair(s: &TestServer, proof: &str, name: &str) -> (u16, Value) {
    let r = s.client().post(s.url("/api/v2/pair")).json(&json!({ "proof": proof, "name": name }));
    let r = r.send().await.unwrap();
    (r.status().as_u16(), r.json().await.unwrap_or_default())
}

#[tokio::test]
async fn an_aether_on_another_computer_gets_its_key_with_the_code() {
    let s = server().await;
    let at = opened(&s).await;
    let (code, shown) = code(&s).await;
    assert_eq!((&shown["port"], &shown["expires_in_secs"]), (&json!(at.port()), &json!(300)));

    // Look who is there, before anything is sent.
    let (_, seen) = connect(at, None).await.unwrap();
    assert_eq!(shown["fingerprint"], json!(seen));
    let typed = typed(&code);
    assert!(typed.is_shown_by(&bytes(&seen)));
    assert!(!typed.is_shown_by(&[7; 32]), "a certificate of somebody in between");

    // By a name that only the domain knows.
    let headers = [CLIENT, ("Host", "ingest.station.example")];
    let body = json!({ "proof": typed.proof(&bytes(&seen)), "name": "Studio 2" }).to_string();
    let (status, got) = ask(at, "POST", "/api/v2/pair", &headers, &body).await;
    assert_eq!(status, 201, "{got}");
    assert_eq!((&got["role"], &got["fingerprint"]), (&json!("aether"), &json!(seen)));
    let (_, root) = admin(&s, Method::GET, "/api/v2/media-root", json!({})).await;
    assert_eq!(got["registry_id"], root["registry_id"]);

    let key = [("X-Api-Token", got["key"].as_str().unwrap())];
    assert_eq!(ask(at, "GET", "/api/assets", &key, "").await.0, 200);
    assert_eq!(ask(at, "GET", "/api/v2/keys", &key, "").await.0, 403);
    assert_eq!(ask(at, "POST", "/api/v2/pair", &headers, &body).await.0, 403, "once");
    let (_, now) = admin(&s, Method::GET, "/api/v2/pairing", json!({})).await;
    assert_eq!(now, json!({ "open": false, "expires_in_secs": 0, "last": "paired", "key_id": got["key_id"] }));
    let (_, keys) = admin(&s, Method::GET, "/api/v2/keys", json!({})).await;
    assert_eq!((&keys["keys"][0]["name"], &keys["keys"][0]["made_by"]), (&json!("Studio 2"), &json!("pairing")));
}

#[tokio::test]
async fn over_the_encrypted_port_it_takes_the_header_and_the_right_certificate() {
    let s = server().await;
    let at = opened(&s).await;
    let (code, shown) = code(&s).await;
    let typed = typed(&code);
    let right = typed.proof(&bytes(shown["fingerprint"].as_str().unwrap()));
    let body = |proof: &str| json!({ "proof": proof, "name": "a" }).to_string();
    let (status, no) = ask(at, "POST", "/api/v2/pair", &[], &body(&right)).await;
    assert_eq!((status, &no["error"]), (403, &json!("client_header_required")));
    for wrong in [typed.proof(&[0; 32]), typed.proof(&[7; 32]), String::new()] {
        let (status, no) = ask(at, "POST", "/api/v2/pair", &[CLIENT], &body(&wrong)).await;
        assert_eq!((status, &no["error"]), (403, &json!("code_not_accepted")));
    }
    // Any name leads to this one route, and to no other.
    let elsewhere = [CLIENT, ("Host", "evil.example")];
    assert_eq!(ask(at, "GET", "/api/v2/pair", &elsewhere, "").await.0, 421);
    assert_eq!(ask(at, "POST", "/api/v2/pairing", &elsewhere, "").await.0, 421);
    let nameless = json!({ "proof": right, "name": " " }).to_string();
    let (status, no) = ask(at, "POST", "/api/v2/pair", &[CLIENT], &nameless).await;
    assert_eq!((status, &no["error"]), (422, &json!("bad_name")));
    assert_eq!(ask(at, "POST", "/api/v2/pair", &[CLIENT], &body(&right)).await.0, 201);
}

#[tokio::test]
async fn on_the_same_computer_it_needs_no_certificate() {
    let s = server().await;
    let (first, shown) = code(&s).await;
    assert_eq!((&shown["port"], &shown["fingerprint"]), (&json!(s.port), &Value::Null));
    let (second, _) = code(&s).await;
    let (first, second) = (typed(&first), typed(&second));
    assert!(second.is_shown_by(&[0; 32]));
    assert_eq!(plain_pair(&s, &first.proof(&[0; 32]), "a").await.0, 403, "a new code ends the one before");
    let (status, got) = plain_pair(&s, &second.proof(&[0; 32]), "a").await;
    assert_eq!((status, &got["fingerprint"]), (201, &Value::Null), "{got}");

    // Also while the encrypted port is open for others.
    opened(&s).await;
    let (third, _) = code(&s).await;
    assert_eq!(plain_pair(&s, &typed(&third).proof(&[0; 32]), "b").await.0, 201);
}

#[tokio::test]
async fn two_at_once_get_one_key() {
    let s = server().await;
    let (code, _) = code(&s).await;
    let proof = typed(&code).proof(&[0; 32]);
    let all = four_at_once(&s, &proof).await;
    assert_eq!(all.iter().filter(|status| **status == 201).count(), 1, "{all:?}");
    assert_eq!(admin(&s, Method::GET, "/api/v2/keys", json!({})).await.1["keys"].as_array().unwrap().len(), 1);
}

/// Asks the router itself, which believes that `from` is on the other end.
async fn asked_from(router: &axum::Router, port: u16, from: &str, path: &str, body: Value) -> (u16, Value) {
    use tower::ServiceExt;
    let peer: SocketAddr = from.parse().unwrap();
    let request = axum::http::Request::post(path)
        .header("host", format!("127.0.0.1:{port}"))
        .header("content-type", "application/json")
        .header(CLIENT.0, CLIENT.1)
        .extension(axum::extract::ConnectInfo(peer));
    // Who pairs has no token yet.
    let request = if path == "/api/v2/pair" { request } else { request.header("X-Api-Token", TOKEN) };
    let answer = router.clone().oneshot(request.body(axum::body::Body::from(body.to_string())).unwrap()).await.unwrap();
    let status = answer.status().as_u16();
    let body = axum::body::to_bytes(answer.into_body(), 100_000).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

#[tokio::test]
async fn no_key_goes_to_another_computer_in_the_open() {
    let s = server().await;
    let router = playout_transcode::server::build_router(s.port, "127.0.0.1", deps_for(&s, |c| c.server.api_token = TOKEN.into()));
    let ask = async |from: &str, path: &str, body: Value| asked_from(&router, s.port, from, path, body).await;
    let (status, shown) = ask("127.0.0.1:5000", "/api/v2/pairing", json!({})).await;
    assert_eq!(status, 201, "{shown}");
    let right = json!({ "proof": typed(shown["code"].as_str().unwrap()).proof(&[0; 32]), "name": "a" });
    // More often than anybody may guess: it was no try, and the code still holds.
    for from in ["192.0.2.7:5000", "[2001:db8::7]:5000", "[::ffff:192.0.2.7]:5000"].into_iter().cycle().take(24) {
        let (status, no) = ask(from, "/api/v2/pair", right.clone()).await;
        assert_eq!((status, &no["error"]), (403, &json!("tls_required")), "{from}");
    }
    let (status, got) = ask("127.0.0.1:5000", "/api/v2/pair", right).await;
    assert_eq!((status, &got["role"]), (201, &json!("aether")), "{got}");
}

#[tokio::test]
async fn the_log_has_neither_the_code_nor_the_proof_nor_the_key() {
    let log = log::log();
    let s = server().await;
    let (code, _) = code(&s).await;
    let (proof, name) = (typed(&code).proof(&[0; 32]), format!("n-{}", uuid::Uuid::new_v4()));
    let wrong = "5".repeat(64);
    assert_eq!(plain_pair(&s, &wrong, &name).await.0, 403);
    let (status, got) = plain_pair(&s, &proof, &name).await;
    assert_eq!(status, 201, "{got}");
    let id = playout_transcode::db::registry_id(&s.pool).await.unwrap();
    playout_transcode::media_root::claim(&s.target_dir, &id).unwrap();
    let (status, check) = admin(&s, Method::POST, "/api/v2/media-root/check", json!({})).await;
    assert_eq!(status, 200, "{check}");

    let text = String::from_utf8_lossy(&log.lock()).into_owned();
    let of = |what: &str| text.lines().filter(|l| l.contains(what)).collect::<Vec<_>>();
    assert_eq!(of(&format!("is paired, with the key {name:?}")).len(), 1, "{:#?}", of(&name));
    assert_eq!(of(&format!("key_id={}", got["key_id"].as_str().unwrap())).len(), 1, "who came in is on record");
    let undashed = code.replace('-', "");
    for secret in [&code, &undashed, &proof, &wrong, got["key"].as_str().unwrap(), check["content"].as_str().unwrap()] {
        assert!(of(secret).is_empty(), "{:#?}", of(secret));
    }
}

async fn four_at_once(s: &TestServer, proof: &str) -> [u16; 4] {
    let (a, b, c, d) = tokio::join!(plain_pair(s, proof, "a"), plain_pair(s, proof, "b"), plain_pair(s, proof, "c"), plain_pair(s, proof, "d"));
    [a.0, b.0, c.0, d.0]
}

#[tokio::test]
async fn guessing_ends_and_locks_nobody_else_out() {
    let s = server().await;
    let (code, _) = code(&s).await;
    for _ in 0..5 {
        assert_eq!(plain_pair(&s, "00", "a").await.0, 403);
    }
    let right = typed(&code).proof(&[0; 32]);
    let (status, no) = plain_pair(&s, &right, "a").await;
    assert_eq!((status, &no["error"]), (429, &json!("too_many_attempts")));
    // From the same address, with the token and with a wrong one.
    let (status, now) = admin(&s, Method::GET, "/api/v2/pairing", json!({})).await;
    assert_eq!((status, &now["open"]), (200, &json!(true)));
    let r = s.client().get(s.url("/api/assets")).header("X-Api-Token", "wrong").send().await.unwrap();
    assert_eq!(r.status(), 401, "a count of its own");

    let (status, _) = admin(&s, Method::DELETE, "/api/v2/pairing", json!({})).await;
    assert_eq!(status, 200);
    let (_, now) = admin(&s, Method::GET, "/api/v2/pairing", json!({})).await;
    assert_eq!((&now["open"], &now["last"]), (&json!(false), &json!("cancelled")));
}

#[tokio::test]
async fn a_code_is_made_only_by_an_admin_and_where_a_key_fits() {
    let s = server().await;
    let r = s.client().post(s.url("/api/v2/pairing")).send().await.unwrap();
    assert_eq!(r.status(), 401);
    let mut last = Value::Null;
    for n in 0..32 {
        let (status, key) = admin(&s, Method::POST, "/api/v2/keys", json!({ "name": format!("{n}"), "role": "aether" })).await;
        assert_eq!(status, 201);
        last = key;
    }
    let r = s.client().post(s.url("/api/v2/pairing")).header("X-Api-Token", last["key"].as_str().unwrap()).send().await.unwrap();
    assert_eq!(r.status(), 403);
    let (status, no) = admin(&s, Method::POST, "/api/v2/pairing", json!({})).await;
    assert_eq!((status, &no["error"]), (409, &json!("too_many_keys")));
}

/// Four that wait for a share are all that can hang on it. The next one hears at
/// once that there is no room, and none of the others is harmed.
#[test]
fn no_more_than_four_wait_for_a_folder() {
    // One thread for files, and it is taken, as by a share that does not answer.
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().max_blocking_threads(1).build().unwrap();
    runtime.block_on(async {
        let s = server().await;
        let id = playout_transcode::db::registry_id(&s.pool).await.unwrap();
        playout_transcode::media_root::claim(&s.target_dir, &id).unwrap();
        let router = playout_transcode::server::build_router(s.port, "127.0.0.1", deps_for(&s, |c| c.server.api_token = TOKEN.into()));
        let (answers, wait) = std::sync::mpsc::channel::<()>();
        tokio::task::spawn_blocking(move || wait.recv());
        let mut all = tokio::task::JoinSet::new();
        for _ in 0..5 {
            let (router, port) = (router.clone(), s.port);
            all.spawn(async move { asked_from(&router, port, "127.0.0.1:5000", "/api/v2/media-root/check", json!({})).await });
        }
        let (status, no) = all.join_next().await.unwrap().unwrap();
        assert_eq!((status, &no["error"]), (429, &json!("too_many_checks")));
        answers.send(()).unwrap();
        while let Some(one) = all.join_next().await {
            let (status, body) = one.unwrap();
            assert_eq!(status, 200, "{body}");
        }
    });
}

#[tokio::test]
async fn a_folder_is_known_by_what_is_in_it_for_a_minute() {
    let s = server().await;
    let check = || admin(&s, Method::POST, "/api/v2/media-root/check", json!({}));
    assert_eq!(check().await.0, 503, "not ours");
    let id = playout_transcode::db::registry_id(&s.pool).await.unwrap();
    playout_transcode::media_root::claim(&s.target_dir, &id).unwrap();
    // One from a run that was cut off, and one of a person.
    let old = s.target_dir.join(format!(".playouttranscode-check-{}", uuid::Uuid::new_v4()));
    let mine = s.target_dir.join(".playouttranscode-check-mine");
    std::fs::write(&old, "x").unwrap();
    std::fs::write(&mine, "x").unwrap();

    let mut files = Vec::new();
    // Four at the same time, and again at once: that is somebody who corrects a path.
    for round in 0..8 {
        let (a, b, c, d) = tokio::join!(check(), check(), check(), check());
        for (status, body) in [a, b, c, d] {
            assert_eq!((status, &body["expires_in_secs"]), (200, &json!(60)), "{body}");
            let file = s.target_dir.join(body["file"].as_str().unwrap());
            let there = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("another check took it, in round {round}: {e}"));
            assert_eq!(body["content"], json!(there));
            files.push(file);
        }
    }
    assert!(!old.exists() && mine.exists());
    assert!(files.iter().all(|f| f.exists()), "one check does not end another");
    let (status, no) = check().await;
    assert_eq!((status, &no["error"]), (429, &json!("too_many_checks")));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    let started = std::time::Instant::now();
    while files.iter().any(|f| f.exists()) {
        assert!(started.elapsed() < Duration::from_secs(20), "they stay");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::fs::remove_dir_all(&s.target_dir).unwrap();
    let (status, no) = check().await;
    assert_eq!((status, &no["error"]), (503, &json!("target_folder_unavailable")));
    assert!(!s.target_dir.exists(), "it is not made anew");
}
