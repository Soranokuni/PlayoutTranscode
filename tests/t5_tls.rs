//! The encrypted port, end to end. Only on loopback addresses: a test that
//! listens on the network makes Windows ask about the firewall.

mod common;
#[path = "common/encrypted.rs"]
mod encrypted;

use common::{deps_for, spawn_test_server_with, TestServer, TestServerOptions};
use encrypted::{ask, connect};
use playout_transcode::config::AppConfig;
use playout_transcode::server;
use reqwest::Method;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const TOKEN: &str = "test-token-abcdefghijklmnopqrstuvwxyz0123456789";
const WITH_TOKEN: (&str, &str) = ("X-Api-Token", TOKEN);
/// Long enough for a slow computer. Nothing waits for it when all is well.
const LONG: Duration = Duration::from_secs(20);

async fn server(config: impl FnOnce(&mut AppConfig) + 'static) -> TestServer {
    spawn_test_server_with(TestServerOptions { config: Box::new(config), ..Default::default() }).await
}

async fn with_token() -> TestServer {
    server(|c| c.server.api_token = TOKEN.into()).await
}

async fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port()
}

async fn plain(s: &TestServer, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
    let mut req = s.client().request(method, s.url(path)).header("X-Confirm-Destructive", "yes");
    req = req.header("X-Api-Token", TOKEN);
    if let Some(b) = body {
        req = req.json(&b);
    }
    let r = req.send().await.expect("send");
    (r.status().as_u16(), r.json().await.unwrap_or_default())
}

/// Open the port on this computer, and where it is.
async fn opened(s: &TestServer) -> (SocketAddr, Value) {
    let port = free_port().await;
    let body = json!({ "enabled": true, "port": port, "bind_address": "127.0.0.1" });
    let (status, is) = plain(s, Method::PUT, "/api/v2/tls", Some(body)).await;
    assert_eq!((status, &is["state"], &is["error"]), (200, &json!("on"), &Value::Null), "{is}");
    (([127, 0, 0, 1], port).into(), is)
}

fn identity(s: &TestServer) -> PathBuf {
    s.root.join("data").join("tls").join("identity.pem")
}

async fn state(s: &TestServer) -> (Value, Value) {
    let (_, is) = plain(s, Method::GET, "/api/v2/tls", None).await;
    (is["state"].clone(), is["error"].clone())
}

/// Let the timers of the service run out without waiting for them.
async fn later(by: Duration) {
    // What happens on the wire first gets its time.
    tokio::time::sleep(Duration::from_millis(200)).await;
    tokio::time::pause();
    tokio::time::advance(by).await;
    tokio::time::resume();
}

/// The port of `s` as after a restart of the service: another process has the
/// same data folder, and starts with what `config` says.
async fn restarted(s: &TestServer, tls_port: u16) -> u16 {
    let port = free_port().await;
    let deps = deps_for(s, |c| {
        c.server.api_token = TOKEN.into();
        (c.tls.enabled, c.tls.port, c.tls.bind_address) = (true, tls_port, "127.0.0.1".into());
    });
    tokio::spawn(async move { server::run_server(port, "127.0.0.1", deps).await });
    port
}

async fn tls_of(port: u16) -> Value {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let started = std::time::Instant::now();
    loop {
        let r = client.get(format!("http://127.0.0.1:{port}/api/v2/tls")).header("X-Api-Token", TOKEN).send().await;
        if let Ok(r) = r {
            let is: Value = r.json().await.unwrap();
            if is["state"] != "off" {
                return is;
            }
        }
        assert!(started.elapsed() < LONG, "it does not start");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn while_it_is_closed_there_is_nothing_of_it() {
    let s = with_token().await;
    let (status, is) = plain(&s, Method::GET, "/api/v2/tls", None).await;
    assert_eq!(status, 200);
    let expected = json!({ "enabled": false, "port": 4354, "bind_address": "*", "state": "off", "error": null, "fingerprint": null });
    for (key, value) in expected.as_object().unwrap() {
        assert_eq!(&is[key], value, "{key}");
    }
    assert_eq!(is["http"], json!({ "port": s.port, "bind_address": "127.0.0.1", "on_network": false }));
    assert!(!is["names"].as_array().unwrap().is_empty(), "{is}");
    assert!(!identity(&s).parent().unwrap().exists(), "no certificate");
}

#[tokio::test]
async fn it_opens_at_once_and_is_the_same_service() {
    let s = with_token().await;
    let (at, is) = opened(&s).await;
    let (_, seen) = connect(at, is["fingerprint"].as_str()).await.expect("who is there is who was said");
    assert_eq!(is["fingerprint"], json!(seen));
    assert!(connect(at, Some(&"0".repeat(64))).await.is_err(), "and nobody else");

    let (status, who) = ask(at, "GET", "/api/v2/session", &[WITH_TOKEN], "").await;
    assert_eq!((status, &who["role"], &who["https"]), (200, &json!("admin"), &json!(true)));
    assert_eq!(plain(&s, Method::GET, "/api/v2/session", None).await.1["https"], false);
    assert_eq!(ask(at, "GET", "/api/health", &[], "").await.0, 200);
    assert_eq!(ask(at, "GET", "/api/assets", &[], "").await.0, 401);

    // One state behind both: a key made here is taken back there.
    let body = json!({ "name": "a", "role": "read" }).to_string();
    let (status, key) = ask(at, "POST", "/api/v2/keys", &[WITH_TOKEN], &body).await;
    assert_eq!(status, 201);
    let with_key = [("X-Api-Token", key["key"].as_str().unwrap())];
    assert_eq!(ask(at, "GET", "/api/assets", &with_key, "").await.0, 200);
    let path = format!("/api/v2/keys/{}", key["id"].as_str().unwrap());
    assert_eq!(plain(&s, Method::DELETE, &path, None).await.0, 200);
    assert_eq!(ask(at, "GET", "/api/assets", &with_key, "").await.0, 401);
    // From a page of somebody else nothing changes, encrypted or not.
    let headers = [WITH_TOKEN, ("Origin", "https://evil.example")];
    assert_eq!(ask(at, "PUT", "/api/v2/tls", &headers, "{}").await.1["error"], "client_header_required");
    // Plain text gets no answer there.
    let mut wire = TcpStream::connect(at).await.unwrap();
    wire.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").await.unwrap();
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(LONG, wire.read_to_end(&mut answer)).await.expect("it ends");
    assert!(!answer.starts_with(b"HTTP"), "{answer:?}");
}

/// A name that a domain gave this computer, and that nobody told the service.
#[tokio::test]
async fn whoever_has_a_key_may_use_any_name_over_the_encrypted_port_only() {
    let s = with_token().await;
    let (at, _) = opened(&s).await;
    let name = ("Host", "ingest.station.example");
    assert_eq!(ask(at, "GET", "/api/assets", &[name, WITH_TOKEN], "").await.0, 200);
    for wrong in [&[name][..], &[name, ("X-Api-Token", "wrong")], &[name, ("X-Api-Token", "ak_wrong")]] {
        let (status, body) = ask(at, "GET", "/api/assets", wrong, "").await;
        assert_eq!((status, &body["error"]), (421, &json!("misdirected_request")), "{wrong:?}");
    }
    let r = s.client().get(s.url("/api/assets")).header("Host", name.1).header("X-Api-Token", TOKEN).send().await.unwrap();
    assert_eq!(r.status(), 421, "the plain port as before");
}

/// Without a token everybody on this computer may come in, and a page of
/// somebody else must not count as that.
#[tokio::test]
async fn without_a_token_a_made_up_one_does_not_open_the_name_check() {
    let s = server(|_| {}).await;
    let (at, _) = opened(&s).await;
    assert_eq!(ask(at, "GET", "/api/assets", &[], "").await.0, 200);
    for headers in [&[("Host", "evil.example")][..], &[("Host", "evil.example"), ("X-Api-Token", "x")]] {
        assert_eq!(ask(at, "GET", "/api/assets", headers, "").await.0, 421);
    }
}

#[tokio::test]
async fn it_does_not_open_to_the_network_without_a_token() {
    let s = server(|_| {}).await;
    let body = json!({ "enabled": true, "port": free_port().await });
    let r = s.put_json("/api/v2/tls", body).await;
    assert_eq!(r.status(), 200);
    assert_eq!(state(&s).await, (json!("failed"), json!("token_needed")));
    assert!(!identity(&s).exists());
    assert_eq!(s.get("/api/health").await.status(), 200);
}

#[tokio::test]
async fn what_makes_no_sense_is_refused_and_changes_nothing() {
    let s = with_token().await;
    for (body, code) in [
        (json!({ "port": 0 }), "bad_port"),
        (json!({ "bind_address": "" }), "bad_address"),
        (json!({ "bind_address": "10.0.0.1:4354" }), "bad_address"),
        (json!({ "enabled": true, "bind_address": "a b" }), "bad_address"),
    ] {
        let (status, answer) = plain(&s, Method::PUT, "/api/v2/tls", Some(body)).await;
        assert_eq!((status, &answer["error"]), (422, &json!(code)));
    }
    assert_eq!(plain(&s, Method::PUT, "/api/v2/tls", Some(json!({ "port": 70_000 }))).await.0, 422);
    assert_eq!(state(&s).await, (json!("off"), Value::Null));
    assert!(!s.config_path.exists());
}

#[tokio::test]
async fn only_its_own_lines_change_in_the_settings_and_other_settings_leave_it_alone() {
    let s = with_token().await;
    let text = format!(
        "# ours\nversion = 1\n[paths] # here\nwatch_folder = '{}'\ntarget_folder = '{}'\n[server]\napi_token = '{TOKEN}'\n",
        s.watch_dir.display(),
        s.target_dir.display()
    );
    std::fs::write(&s.config_path, &text).unwrap();
    let (at, _) = opened(&s).await;
    let now = std::fs::read_to_string(&s.config_path).unwrap();
    assert!(now.starts_with(&text), "{now}");
    let saved: toml::Table = toml::from_str(&now).unwrap();
    assert_eq!(saved["tls"]["enabled"].as_bool(), Some(true));
    assert_eq!(saved["tls"]["port"].as_integer(), Some(at.port().into()));

    // By hand, and not yet in force.
    std::fs::write(&s.config_path, now.replace("enabled = true", "enabled = false")).unwrap();
    let body = json!({ "ingestion": { "max_attempts": 4 } });
    let (status, answer) = plain(&s, Method::PUT, "/api/config", Some(body)).await;
    assert_eq!(status, 200, "{answer}");
    let (_, is) = plain(&s, Method::GET, "/api/v2/tls", None).await;
    assert_eq!((&is["enabled"], &is["state"]), (&json!(true), &json!("on")), "until the next start");
    assert!(std::fs::read_to_string(&s.config_path).unwrap().contains("enabled = false"));
    // Both at once cannot be right.
    let other = json!({ "port": free_port().await });
    let (status, answer) = plain(&s, Method::PUT, "/api/v2/tls", Some(other)).await;
    assert_eq!((status, &answer["error"]), (409, &json!("config_file_changed")));
    assert_eq!(ask(at, "GET", "/api/health", &[], "").await.0, 200);
}

/// Whoever is last, the file, the answer and the port say the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changes_at_the_same_time_leave_one_truth() {
    let s = with_token().await;
    let text = format!(
        "version = 1\n[paths]\nwatch_folder = '{}'\ntarget_folder = '{}'\n[server]\napi_token = '{TOKEN}'\n",
        s.watch_dir.display(),
        s.target_dir.display()
    );
    std::fs::write(&s.config_path, text).unwrap();
    let port = free_port().await;
    let set = |enabled: bool| json!({ "enabled": enabled, "port": port, "bind_address": "127.0.0.1" });
    for round in 0..80 {
        let other = json!({ "ingestion": { "max_attempts": 3 + round % 2 } });
        let (a, b, c, d, e) = tokio::join!(
            plain(&s, Method::PUT, "/api/v2/tls", Some(set(true))),
            plain(&s, Method::PUT, "/api/config", Some(other)),
            plain(&s, Method::PUT, "/api/v2/tls", Some(set(false))),
            plain(&s, Method::PUT, "/api/v2/tls", Some(set(round % 3 == 0))),
            plain(&s, Method::POST, "/api/v2/tls/new-certificate", None),
        );
        assert_eq!([a.0, b.0, c.0, d.0, e.0], [200; 5], "{a:?} {b:?} {c:?} {d:?} {e:?}");
        let (_, is) = plain(&s, Method::GET, "/api/v2/tls", None).await;
        let file: toml::Table = toml::from_str(&std::fs::read_to_string(&s.config_path).unwrap()).unwrap();
        let written = file.get("tls").and_then(|t| t.get("enabled")).and_then(|e| e.as_bool()).unwrap_or(false);
        // To try to connect to a closed port takes Windows two seconds.
        let open = TcpListener::bind(("127.0.0.1", port)).await.is_err();
        assert_eq!((is["enabled"] == true, is["state"] == "on", open), (written, written, written), "round {round}: {is}");
    }
}

/// The second finds nothing left to change, and still answers when it is done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_who_ask_for_the_same_both_hear_how_it_is_afterwards() {
    let s = with_token().await;
    let port = free_port().await;
    for round in 0..40 {
        let enabled = round % 2 == 0;
        let set = || plain(&s, Method::PUT, "/api/v2/tls", Some(json!({ "enabled": enabled, "port": port, "bind_address": "127.0.0.1" })));
        let (a, b) = tokio::join!(set(), set());
        let wanted = if enabled { "on" } else { "off" };
        assert_eq!((&a.1["state"], &b.1["state"]), (&json!(wanted), &json!(wanted)), "round {round}");
    }
}

#[tokio::test]
async fn a_change_is_finished_when_its_client_leaves() {
    let s = with_token().await;
    let port = free_port().await;
    let body = json!({ "enabled": true, "port": port, "bind_address": "127.0.0.1" }).to_string();
    let mut wire = TcpStream::connect(("127.0.0.1", s.port)).await.unwrap();
    let head = format!(
        "PUT /api/v2/tls HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Api-Token: {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        s.port,
        body.len()
    );
    wire.write_all(head.as_bytes()).await.unwrap();
    let started = std::time::Instant::now();
    // As soon as something of it has happened.
    while !s.config_path.exists() {
        assert!(started.elapsed() < LONG);
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    drop(wire);
    while state(&s).await.0 != "on" {
        assert!(started.elapsed() < LONG);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(plain(&s, Method::GET, "/api/v2/tls", None).await.1["enabled"], true);
}

/// Windows lets one address have a port that somebody has on every address, and
/// gives it what was meant for the other.
#[tokio::test]
async fn it_never_takes_the_number_of_the_plain_port() {
    if TcpListener::bind("[::1]:0").await.is_err() {
        return eprintln!("no IPv6 here");
    }
    let s = with_token().await;
    let body = json!({ "enabled": true, "port": s.port, "bind_address": "::1" });
    let (status, is) = plain(&s, Method::PUT, "/api/v2/tls", Some(body)).await;
    assert_eq!((status, &is["state"], &is["error"]), (200, &json!("failed"), &json!("port_taken")));
    assert_eq!(s.get("/api/health").await.status(), 200);
}

#[tokio::test]
async fn a_section_that_cannot_be_read_is_put_right_with_any_values() {
    for broken in ["enabled = true\nport = 99999", "enabled = 'yes'\nbind_address = 7 # why", "port = 0\n[notifications]\nx = "] {
        let s = with_token().await;
        std::fs::write(&s.config_path, format!("version = 1\n[paths]\nwatch_folder = ''\ntarget_folder = ''\n[tls]\n{broken}\n")).unwrap();
        // The values that the service has in the place of what it cannot read.
        let (status, is) = plain(&s, Method::PUT, "/api/v2/tls", Some(json!({ "enabled": false }))).await;
        assert_eq!((status, &is["state"]), (200, &json!("off")), "{is}");
        let text = std::fs::read_to_string(&s.config_path).unwrap();
        // What is wrong in another section stays as it is.
        assert_eq!(text.contains("x = "), broken.contains("x = "));
        let file: toml::Table = toml::from_str(text.split("[notifications]").next().unwrap()).unwrap();
        assert_eq!(json!(file["tls"]), json!({ "enabled": false, "port": 4354, "bind_address": "*" }));
    }
}

#[tokio::test]
async fn wrong_tokens_are_counted_there_too() {
    let s = with_token().await;
    let (at, _) = opened(&s).await;
    let mut last = 0;
    for _ in 0..31 {
        last = ask(at, "GET", "/api/assets", &[("X-Api-Token", "wrong")], "").await.0;
    }
    assert_eq!(last, 429, "with the address of who asks");
    assert_eq!(ask(at, "GET", "/api/assets", &[WITH_TOKEN], "").await.0, 200);
}

#[tokio::test]
async fn a_port_that_is_taken_harms_nothing_and_is_tried_again() {
    let s = with_token().await;
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = other.local_addr().unwrap().port();
    let body = json!({ "enabled": true, "port": port, "bind_address": "127.0.0.1" });
    let (status, is) = plain(&s, Method::PUT, "/api/v2/tls", Some(body)).await;
    assert_eq!((status, &is["state"], &is["error"]), (200, &json!("failed"), &json!("port_taken")));
    assert_eq!(s.get("/api/health").await.status(), 200);
    drop(other);
    later(Duration::from_secs(31)).await;
    let started = std::time::Instant::now();
    while state(&s).await.0 != "on" {
        assert!(started.elapsed() < LONG, "{:?}", state(&s).await);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(ask(([127, 0, 0, 1], port).into(), "GET", "/api/health", &[], "").await.0, 200);
}

/// It is tried again every 30 s, for as long as it takes.
#[tokio::test]
async fn what_is_wrong_is_in_the_log_once_and_not_at_every_try() {
    #[derive(Clone, Default)]
    struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend(line);
            Ok(line.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = Log::default();
    let writer = log.clone();
    // With only the one below, a test on another thread that comes to a line first
    // decides for all of them that nobody reads it.
    let nobody = tracing_subscriber::fmt().with_writer(std::io::sink).finish();
    let _ = tracing::subscriber::set_global_default(nobody);
    // Of this thread, which is the one that the service has here.
    let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(move || writer.clone()).finish();
    let _here = tracing::subscriber::set_default(subscriber);
    let lines = || {
        let all = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        all.lines().filter(|l| l.contains("ERROR")).map(String::from).collect::<Vec<_>>()
    };

    let s = with_token().await;
    // Something that cannot be read as a file.
    std::fs::create_dir_all(identity(&s)).unwrap();
    let body = json!({ "enabled": true, "port": free_port().await, "bind_address": "127.0.0.1" });
    let (_, is) = plain(&s, Method::PUT, "/api/v2/tls", Some(body)).await;
    assert_eq!(is["error"], "certificate_unreadable");
    for _ in 0..3 {
        later(Duration::from_secs(31)).await;
        assert_eq!(state(&s).await.0, "failed");
    }
    assert_eq!(lines().len(), 1, "{:#?}", lines());
    assert!(lines()[0].contains("certificate_unreadable: "), "and why: {:?}", lines());

    // It was tried in the meantime, so now it opens by itself.
    std::fs::remove_dir(identity(&s)).unwrap();
    later(Duration::from_secs(31)).await;
    let started = std::time::Instant::now();
    while state(&s).await.0 != "on" {
        assert!(started.elapsed() < LONG);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn an_address_that_is_not_here_yet_is_said_so() {
    let s = with_token().await;
    // For documentation only: no computer has it.
    let body = json!({ "enabled": true, "port": free_port().await, "bind_address": "192.0.2.1" });
    let (_, is) = plain(&s, Method::PUT, "/api/v2/tls", Some(body)).await;
    assert_eq!((&is["state"], &is["error"]), (&json!("failed"), &json!("address_not_here")));
}

#[tokio::test]
async fn it_listens_on_ipv6_too() {
    if TcpListener::bind("[::1]:0").await.is_err() {
        return eprintln!("no IPv6 here");
    }
    let s = with_token().await;
    let port = free_port().await;
    let body = json!({ "enabled": true, "port": port, "bind_address": "::1" });
    let (_, is) = plain(&s, Method::PUT, "/api/v2/tls", Some(body)).await;
    assert_eq!(is["state"], "on", "{is}");
    assert_eq!(ask(format!("[::1]:{port}").parse().unwrap(), "GET", "/api/assets", &[WITH_TOKEN], "").await.0, 200);
}

/// Every address, which only a test computer without anybody in front of it
/// tries: Windows would ask about the firewall.
#[tokio::test]
async fn everywhere_is_ipv4_and_ipv6() {
    if std::env::var_os("CI").is_none() {
        return eprintln!("only where CI is set");
    }
    let s = with_token().await;
    let port = free_port().await;
    let (_, is) = plain(&s, Method::PUT, "/api/v2/tls", Some(json!({ "enabled": true, "port": port }))).await;
    assert_eq!(is["state"], "on", "{is}");
    assert_eq!(ask(([127, 0, 0, 1], port).into(), "GET", "/api/assets", &[WITH_TOKEN], "").await.0, 200);
    if TcpListener::bind("[::1]:0").await.is_ok() {
        assert_eq!(ask(format!("[::1]:{port}").parse().unwrap(), "GET", "/api/assets", &[WITH_TOKEN], "").await.0, 200);
    }
    // Taken for one of the two is taken.
    let other = TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = other.local_addr().unwrap().port();
    let (_, is) = plain(&s, Method::PUT, "/api/v2/tls", Some(json!({ "port": port }))).await;
    assert_eq!(is["error"], "port_taken", "{is}");
}

#[tokio::test]
async fn closing_it_from_inside_asks_first_and_still_answers() {
    let s = with_token().await;
    let (at, _) = opened(&s).await;
    let off = json!({ "enabled": false });
    let (status, body) = ask(at, "PUT", "/api/v2/tls", &[WITH_TOKEN], &off.to_string()).await;
    assert_eq!((status, body), (409, json!({ "error": "confirm_needed", "lockout": ["tls"] })));
    let off = json!({ "enabled": false, "confirm_lockout": true });
    let (status, is) = ask(at, "PUT", "/api/v2/tls", &[WITH_TOKEN], &off.to_string()).await;
    assert_eq!((status, &is["state"]), (200, &json!("off")));
    assert!(TcpStream::connect(at).await.is_err(), "closed");
    assert_eq!(s.get("/api/health").await.status(), 200);
}

#[tokio::test]
async fn what_is_open_ends_when_the_port_moves() {
    let s = with_token().await;
    let (at, _) = opened(&s).await;
    let (mut events, _) = connect(at, None).await.unwrap();
    let head = format!("GET /api/v2/events HTTP/1.1\r\nHost: {at}\r\nX-Api-Token: {TOKEN}\r\n\r\n");
    events.write_all(head.as_bytes()).await.unwrap();
    let mut buf = [0; 4096];
    assert!(events.read(&mut buf).await.unwrap() > 0);
    let (idle, _) = connect(at, None).await.unwrap();

    let (to, _) = opened(&s).await;
    assert_ne!(at, to);
    assert!(TcpStream::connect(at).await.is_err());
    assert_eq!(ask(to, "GET", "/api/assets", &[WITH_TOKEN], "").await.0, 200);
    later(Duration::from_secs(11)).await;
    for mut open in [events, idle] {
        let end = async { while open.read(&mut buf).await.is_ok_and(|n| n > 0) {} };
        tokio::time::timeout(LONG, end).await.expect("it stays open");
    }
}

#[tokio::test]
async fn the_certificate_stays_the_same_until_somebody_asks_for_another() {
    let s = with_token().await;
    let (at, is) = opened(&s).await;
    let first = is["fingerprint"].clone();
    let again = tls_of(restarted(&s, free_port().await).await).await;
    assert_eq!((&again["state"], &again["fingerprint"]), (&json!("on"), &first), "after a restart");

    let (_open, _) = connect(at, None).await.unwrap();
    let path = "/api/v2/tls/new-certificate";
    let r = s.client().post(s.url(path)).header("X-Api-Token", TOKEN).send().await.unwrap();
    assert_eq!(r.status(), 428);
    let (status, is) = plain(&s, Method::POST, path, None).await;
    assert_eq!((status, &is["state"]), (200, &json!("on")), "{is}");
    assert_ne!(is["fingerprint"], first);
    let (_, seen) = connect(at, None).await.unwrap();
    assert_eq!(json!(seen), is["fingerprint"]);
}

#[tokio::test]
async fn a_certificate_that_is_gone_or_another_is_never_replaced_silently() {
    let s = with_token().await;
    let (_, is) = opened(&s).await;
    let file = identity(&s);
    let ours = std::fs::read(&file).unwrap();
    let other = {
        let t = with_token().await;
        opened(&t).await;
        std::fs::read(identity(&t)).unwrap()
    };
    let half = ours[..ours.len() / 2].to_vec();
    for (there, code) in [
        (None, "certificate_missing"),
        (Some(other), "certificate_changed"),
        (Some(b"nonsense".to_vec()), "certificate_unreadable"),
        (Some(half), "certificate_unreadable"),
    ] {
        match &there {
            Some(bytes) => std::fs::write(&file, bytes).unwrap(),
            None => std::fs::remove_file(&file).unwrap(),
        }
        let port = restarted(&s, free_port().await).await;
        let now = tls_of(port).await;
        assert_eq!((&now["state"], &now["error"]), (&json!("failed"), &json!(code)));
        assert_eq!(now["fingerprint"], is["fingerprint"], "what it should be");
        assert_eq!(std::fs::read(&file).ok(), there, "{code}: nothing was written");
    }
    let (status, now) = plain(&s, Method::POST, "/api/v2/tls/new-certificate", None).await;
    assert_eq!((status, &now["state"]), (200, &json!("on")), "the way out");
    assert_ne!(now["fingerprint"], is["fingerprint"]);
}

/// Somebody who can write into the data folder would have its private key.
#[tokio::test]
async fn a_certificate_that_the_service_did_not_make_is_not_taken() {
    let (theirs, fingerprint) = {
        let t = with_token().await;
        let (_, is) = opened(&t).await;
        (std::fs::read(identity(&t)).unwrap(), is["fingerprint"].as_str().unwrap().to_string())
    };
    let s = with_token().await;
    std::fs::create_dir_all(identity(&s).parent().unwrap()).unwrap();
    std::fs::write(identity(&s), &theirs).unwrap();
    let body = json!({ "enabled": true, "port": free_port().await, "bind_address": "127.0.0.1" });
    let (_, is) = plain(&s, Method::PUT, "/api/v2/tls", Some(body)).await;
    assert_eq!((&is["state"], &is["error"], &is["fingerprint"]), (&json!("failed"), &json!("certificate_changed"), &Value::Null));
    assert_eq!(std::fs::read(identity(&s)).unwrap(), theirs);

    // The service stopped while it made one: that one is its own.
    playout_transcode::db::meta_set(&s.pool, "tls_next_fingerprint", &fingerprint).await.unwrap();
    let is = tls_of(restarted(&s, free_port().await).await).await;
    assert_eq!((&is["state"], &is["fingerprint"]), (&json!("on"), &json!(fingerprint)));

    // A new one that cannot be written does not make an old one good.
    std::fs::write(identity(&s), one_of_another_service().await).unwrap();
    let blocked = s.root.join("data").join("tls").join("identity.tmp");
    std::fs::create_dir(&blocked).unwrap();
    assert_eq!(plain(&s, Method::POST, "/api/v2/tls/new-certificate", None).await.0, 500);
    assert_eq!(tls_of(restarted(&s, free_port().await).await).await["error"], "certificate_changed");
    std::fs::remove_dir(&blocked).unwrap();
    assert_eq!(plain(&s, Method::POST, "/api/v2/tls/new-certificate", None).await.0, 200);
}

async fn one_of_another_service() -> Vec<u8> {
    let t = with_token().await;
    opened(&t).await;
    std::fs::read(identity(&t)).unwrap()
}

#[tokio::test]
async fn who_does_not_finish_the_handshake_is_in_nobodys_way() {
    let s = with_token().await;
    let (at, _) = opened(&s).await;
    let mut silent = Vec::new();
    for _ in 0..8 {
        silent.push(TcpStream::connect(at).await.unwrap());
    }
    // A ninth at the same time from one address is not listened to.
    let started = std::time::Instant::now();
    while connect(at, None).await.is_ok() {
        assert!(started.elapsed() < LONG);
    }
    assert_eq!(s.get("/api/health").await.status(), 200, "the plain port does not notice");
    later(Duration::from_secs(11)).await;
    for mut one in silent {
        let end = tokio::time::timeout(LONG, one.read(&mut [0; 16])).await.expect("it stays open");
        assert!(matches!(end, Ok(0) | Err(_)));
    }
    assert_eq!(ask(at, "GET", "/api/assets", &[WITH_TOKEN], "").await.0, 200);
}

#[tokio::test]
async fn the_private_key_is_in_its_file_and_nowhere_else() {
    let s = with_token().await;
    let (_, is) = opened(&s).await;
    let pem = std::fs::read_to_string(identity(&s)).unwrap();
    let key = pem.split("-----BEGIN PRIVATE KEY-----").nth(1).expect("the key").lines().nth(1).unwrap().to_string();
    assert!(!is.to_string().contains(&key));
    let mut folders = vec![s.root.clone()];
    let mut found = Vec::new();
    while let Some(folder) = folders.pop() {
        for file in std::fs::read_dir(folder).unwrap().flatten() {
            if file.path().is_dir() {
                folders.push(file.path());
            } else if String::from_utf8_lossy(&std::fs::read(file.path()).unwrap_or_default()).contains(&key) {
                found.push(file.path());
            }
        }
    }
    assert_eq!(found, [identity(&s)]);
}
