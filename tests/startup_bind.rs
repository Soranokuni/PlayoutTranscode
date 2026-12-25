//! What the running process promises about its API (T1, F-02): it refuses to
//! open it to the network without a token, never logs the token, and keeps a
//! record of every change.
//!
//! `validate()` always said this was refused, and so did the README, but only
//! the ingest loop asked it: the listener came up on `0.0.0.0` with every route
//! open. These tests run the real binary, because the promise is about what the
//! process does and not about what one function returns.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "test-token-abcdefghijklmnopqrstuvwxyz0123456789";

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pt-startup-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("temp dir");
    d
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("free port")
        .port()
}

/// A config that is complete apart from the setup wizard, so nothing ingests.
fn write_config(dir: &Path, port: u16, bind: &str, token: &str) -> PathBuf {
    let slashes = |p: PathBuf| p.to_string_lossy().replace('\\', "/");
    std::fs::create_dir_all(dir.join("watch")).expect("watch dir");
    let path = dir.join("station.toml");
    std::fs::write(
        &path,
        format!(
            "initialized = false\n\n[server]\nweb_port = {port}\nbind_address = \"{bind}\"\n\
             api_token = \"{token}\"\n\n[paths]\nwatch_folder = \"{}\"\ntarget_folder = \"{}\"\n",
            slashes(dir.join("watch")),
            slashes(dir.join("target")),
        ),
    )
    .expect("write config");
    path
}

fn service(dir: &Path, config: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_PlayoutTranscode"));
    c.arg("--data-dir")
        .arg(dir.join("data"))
        .arg("run")
        .arg("--config")
        .arg(config)
        .env_remove("RUST_LOG")
        .stdout(Stdio::null());
    c
}

/// Everything the service wrote to its rotated log files.
fn log_text(dir: &Path) -> String {
    let mut out = String::new();
    if let Ok(entries) = std::fs::read_dir(dir.join("data").join("logs")) {
        for e in entries.flatten() {
            out.push_str(&std::fs::read_to_string(e.path()).unwrap_or_default());
        }
    }
    out
}

/// Wait for the process to exit by itself; kill it and return `None` if it is
/// still running, which is what a service that did start looks like.
fn exit_within(child: &mut std::process::Child, limit: Duration) -> Option<i32> {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return Some(status.code().unwrap_or(-1));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

fn refused(tag: &str, bind: &str, token: &str) -> (String, String, bool) {
    let dir = temp_dir(tag);
    let config = write_config(&dir, free_port(), bind, token);
    let err_path = dir.join("stderr.txt");
    let mut child = service(&dir, &config)
        .stderr(std::fs::File::create(&err_path).expect("stderr file"))
        .spawn()
        .expect("spawn service");
    let code = exit_within(&mut child, Duration::from_secs(20));
    let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
    let log = log_text(&dir);
    let has_db = dir.join("data").join("media_assets.db").exists();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(code, Some(1), "{bind} must be refused; stderr: {stderr}");
    (stderr, log, has_db)
}

#[test]
fn an_open_bind_without_a_token_is_refused_before_the_database_opens() {
    let (stderr, log, has_db) = refused("no-token", "0.0.0.0", "");

    // An installation that already runs this way meets the message on its first
    // start after the upgrade, so it has to carry the whole fix.
    // The log is JSON, with its backslashes and quotes escaped.
    let log = log.replace("\\\\", "\\");
    for text in [&stderr, &log] {
        for needle in [
            "Refusing to start",
            "0.0.0.0",
            "gen-token",
            // Not on PATH, so the command has to be the whole one.
            env!("CARGO_BIN_EXE_PlayoutTranscode"),
            "station.toml",
            "127.0.0.1",
        ] {
            assert!(text.contains(needle), "missing {needle:?} in: {text}");
        }
    }
    assert!(!has_db, "the registry must not be touched by a refused start");
}

/// It passed the checks as loopback, and then ended with a bind error that did
/// not name the brackets.
#[test]
fn an_address_nothing_can_listen_on_is_refused_with_what_to_write() {
    for (tag, bind, token) in [("brackets", "[127.0.0.1]", ""), ("empty", " ", TOKEN)] {
        let (stderr, log, has_db) = refused(tag, bind, token);
        for text in [&stderr, &log] {
            for needle in ["Refusing to start", &format!("'{bind}'"), "is not an address", "station.toml"] {
                assert!(text.contains(needle), "missing {needle:?} in: {text}");
            }
            assert!(!text.contains("gen-token") && !text.contains(TOKEN), "{text}");
        }
        assert!(!has_db, "the registry must not be touched by a refused start");
    }
}

#[test]
fn an_open_bind_with_an_unusable_token_is_refused_without_printing_it() {
    let (stderr, log, _) = refused("weak-token", "0.0.0.0", "hunter2-weak");
    assert!(stderr.contains("at least 32 characters"), "{stderr}");
    assert!(!stderr.contains("hunter2"), "{stderr}");
    assert!(!log.contains("hunter2"), "{log}");
}

/// A parse error quotes the line it is about, and a refused service start goes
/// to the Windows Event Log, which every local user can read.
#[test]
fn a_mistyped_token_line_does_not_print_the_token() {
    for line in [
        format!("api_token = {TOKEN}"),
        format!("api_token = \"{TOKEN}"),
        format!("api_token = '{TOKEN}\""),
        format!("api_token = [\"{TOKEN}\"]"),
        "api_token = 123456789".to_string(),
    ] {
        let dir = temp_dir("typo");
        let config = dir.join("station.toml");
        std::fs::write(&config, format!("[server]\nweb_port = 1\n{line}\n")).expect("config");
        let out = service(&dir, &config).output().expect("run service");
        let _ = std::fs::remove_dir_all(&dir);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert!(!stderr.contains("test-token") && !stderr.contains("123456789"), "{stderr}");
        for needle in ["station.toml", "line 3", "api_token"] {
            assert!(stderr.contains(needle), "missing {needle:?}: {stderr}");
        }
    }
}

#[tokio::test]
async fn an_open_bind_with_a_token_starts_and_serves() {
    let dir = temp_dir("with-token");
    let port = free_port();
    let config = write_config(&dir, port, "0.0.0.0", TOKEN);
    let mut child = service(&dir, &config)
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn service");

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let mut healthy = false;
    for _ in 0..200 {
        if let Ok(r) = client.get(format!("{base}/api/health")).send().await {
            healthy = r.status() == 200;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut statuses = Vec::new();
    if healthy {
        for token in ["", TOKEN] {
            let r = client
                .get(format!("{base}/api/v2/assets"))
                .header("X-Api-Token", token)
                .send()
                .await
                .expect("GET assets");
            statuses.push(r.status().as_u16());
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);

    assert!(healthy, "the service must start when a token is set");
    assert_eq!(statuses, [401, 200]);
}

/// `RUST_LOG=debug` is what a support session sets, and the request span used to
/// carry the whole URI, token included, into files that get sent around.
#[tokio::test]
async fn a_token_in_the_url_never_reaches_the_log() {
    let dir = temp_dir("token-log");
    let port = free_port();
    let config = write_config(&dir, port, "127.0.0.1", TOKEN);
    let stdout_path = dir.join("stdout.txt");
    let mut child = service(&dir, &config)
        .env("RUST_LOG", "trace")
        .stdout(std::fs::File::create(&stdout_path).expect("stdout file"))
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn service");

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let mut statuses = Vec::new();
    for _ in 0..200 {
        if client.get(format!("{base}/api/health")).send().await.is_ok() {
            for path in ["/api/events", "/api/v2/events", "/api/jobs", "/nowhere"] {
                let r = client
                    .get(format!("{base}{path}?token={TOKEN}"))
                    .send()
                    .await
                    .expect("GET");
                statuses.push(r.status().as_u16());
            }
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // The file writer runs on its own thread; the last request being there means
    // the ones before it are too.
    let mut log = String::new();
    for _ in 0..50 {
        log = log_text(&dir);
        if log.contains("/nowhere") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = child.kill();
    let _ = child.wait();
    let console = std::fs::read_to_string(&stdout_path).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);

    // The last one depends on whether a web UI build is present.
    assert_eq!(statuses[..3], [200, 200, 401], "the requests must have run");
    for (name, text) in [("log files", &log), ("console", &console)] {
        assert!(text.contains("/api/v2/events"), "{name}: requests are still traced");
        assert!(!text.contains(TOKEN), "{name}: the token was logged");
        // With the "?": mio traces its own "token=Token(1)" on Linux.
        assert!(!text.contains("?token="), "{name}: a query string was logged");
    }
}

#[tokio::test]
async fn every_change_is_in_the_audit_log_and_nothing_secret_is() {
    let dir = temp_dir("audit");
    let port = free_port();
    let config = write_config(&dir, port, "127.0.0.1", TOKEN);
    // Even a quiet log level keeps the record.
    let quiet = std::fs::read_to_string(&config).unwrap() + "\n[logging]\nlevel = \"error\"\n";
    std::fs::write(&config, quiet).unwrap();
    let mut child = service(&dir, &config)
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn service");

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{port}");
    for _ in 0..200 {
        if client.get(format!("{base}/api/health")).send().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let id = "3f2504e0-4f89-41d3-9a0c-0305e82c3301";
    use serde_json::json;
    let calls = [
        // Reads, whatever their method, and changes that were refused.
        ("GET", "/api/assets".to_string(), json!(null), false),
        ("POST", "/api/assets/batch".into(), json!([id]), false),
        ("POST", "/api/folders/trash".into(), json!({"folder_path": "/Refused"}), false),
        // Changes.
        ("PUT", "/api/folders/colors".into(), json!({"virtual_folder": "/Shows", "color": "red"}), false),
        ("PUT", format!("/api/assets/{id}/trim"), json!({"trim_in_ms": 40, "trim_out_ms": 80, "password": "s3cret"}), false),
        ("POST", "/api/folders/trash".into(), json!({"folder_path": "/Old\nshows"}), true),
        ("POST", "/api/v2/folders/trash".into(), json!({"folder_path": "/Old"}), true),
        ("DELETE", format!("/api/assets/{id}/purge?delete_file=false&token=s3cret"), json!(null), true),
        ("PUT", "/api/config".into(), json!({"server": {"api_token": "s3cret"}}), true),
        ("PUT", "/api/config".into(), json!({"ingestion": {"max_concurrency": 1}, "server": {"password": "s3cret"}}), true),
    ];
    let mut statuses = Vec::new();
    for (method, path, body, confirm) in calls {
        let mut req = client
            .request(method.parse().unwrap(), format!("{base}{path}"))
            .header("X-Api-Token", TOKEN)
            .header("X-Aether-Client", "web-ui")
            .json(&body);
        if confirm {
            req = req.header("X-Confirm-Destructive", "yes");
        }
        statuses.push(req.send().await.expect("send").status().as_u16());
    }
    let audit = || {
        std::fs::read_dir(dir.join("data").join("logs"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("audit.log"))
            .map(|e| std::fs::read_to_string(e.path()).unwrap_or_default())
            .collect::<String>()
    };
    for _ in 0..50 {
        if audit().contains("ingestion.max_concurrency") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let text = audit();
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(statuses, [200, 200, 428, 200, 404, 422, 200, 404, 422, 200], "{text}");
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .map(|l: serde_json::Value| l["fields"].clone())
        .collect();
    let seen: Vec<(&str, u64)> = lines
        .iter()
        .map(|f| (f["path"].as_str().unwrap(), f["status"].as_u64().unwrap()))
        .collect();
    let trim = format!("/api/assets/{id}/trim");
    let purge = format!("/api/assets/{id}/purge");
    assert_eq!(
        seen,
        [
            ("/api/folders/colors", 200),
            (trim.as_str(), 404),
            ("/api/folders/trash", 422),
            ("/api/v2/folders/trash", 200),
            (purge.as_str(), 404),
            ("/api/config", 422),
            ("/api/config", 200),
        ]
    );
    assert!(!text.contains("s3cret") && !text.contains(TOKEN), "{text}");
    for f in &lines {
        assert_eq!(f["client"], "web-ui");
        assert!(f["remote_addr"].as_str().unwrap().starts_with("127.0.0.1:"));
    }
    let detail = |i: usize| lines[i]["detail"].as_str().unwrap();
    assert_eq!(detail(0), r#"virtual_folder="/Shows" color="red""#);
    assert_eq!(detail(1), "trim_in_ms=40 trim_out_ms=80");
    assert_eq!(detail(4), "delete_file=false");
    assert_eq!(detail(5), "");
    assert!(detail(6).contains("ingestion.max_concurrency=1"), "{}", detail(6));
    // Destructive ones keep the message the README documents.
    assert_eq!(lines[0]["message"], "change");
    assert_eq!(lines[3]["message"], "destructive operation");
}

/// A folder the service refuses used to stop the ingest without a word: health
/// was green, the web UI said "stopped", and the log had nothing.
#[tokio::test]
async fn a_folder_that_stops_the_ingest_is_named_in_the_log_and_the_api() {
    // The rule compares spellings, and the service has the long one of its data
    // folder. The temp folder of a CI runner is a short one (`RUNNER~1`).
    let dir = temp_dir("refused-folder").canonicalize().unwrap();
    let dir = PathBuf::from(dir.to_string_lossy().trim_start_matches(r"\\?\"));
    let port = free_port();
    let config = write_config(&dir, port, "127.0.0.1", TOKEN);
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        text.replace("initialized = false", "initialized = true")
            .replace("/target\"", "/data/out\""),
    )
    .unwrap();
    let mut child = service(&dir, &config)
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn service");

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let get = |path: &'static str| {
        let request = client
            .get(format!("{base}{path}"))
            .header("X-Api-Token", TOKEN);
        async move {
            match request.send().await {
                Ok(r) => r.json::<serde_json::Value>().await.unwrap_or_default(),
                Err(_) => serde_json::Value::Null,
            }
        }
    };
    let mut status = serde_json::Value::Null;
    for _ in 0..200 {
        status = get("/api/service/status").await;
        if status["start_error"].is_string() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let health = get("/api/health").await;
    let health_v2 = get("/api/v2/health").await;
    let logs = get("/api/logs").await.to_string();

    // Saving settings that are accepted takes the message away.
    let saved = client
        .put(format!("{base}/api/config"))
        .header("X-Api-Token", TOKEN)
        .header("X-Aether-Client", "web-ui")
        .header("X-Confirm-Destructive", "yes")
        .json(&serde_json::json!({"paths": {"target_folder": dir.join("target")}}))
        .send()
        .await
        .map(|r| r.status().as_u16());
    let after = get("/api/service/status").await;
    let log = log_text(&dir).replace("\\\\", "\\");
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);

    let reason = status["start_error"].as_str().expect("a reason");
    for text in [reason, &log, &logs] {
        for needle in ["target_folder", "/data/out", "outside", "Configuration", "station.toml"] {
            assert!(text.contains(needle), "missing {needle:?} in: {text}");
        }
    }
    assert!(log.contains("\"level\":\"ERROR\""), "{log}");
    for h in [&health, &health_v2] {
        assert_eq!(h["status"], "ok", "the light in Aether means reachable");
        assert_eq!(h["service_running"], false);
        // Health answers without a token, so it must not carry a path.
        let short = h["ingest_error"].as_str().expect("health says so too");
        assert!(!short.contains("/data/out"), "{short}");
    }
    assert_eq!(saved.unwrap(), 200);
    assert!(after["start_error"].is_null(), "{after}");
}

/// After a power cut the PC is up before the NAS. The service has to come up
/// anyway, say what it is waiting for, and carry on by itself.
#[tokio::test]
async fn an_ingest_whose_folders_come_late_starts_by_itself() {
    let dir = temp_dir("late-folders");
    let port = free_port();
    let config = write_config(&dir, port, "127.0.0.1", TOKEN);
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text.replace("initialized = false", "initialized = true")).unwrap();
    std::fs::remove_dir(dir.join("watch")).unwrap();
    // A file in its place: the target folder can be neither made nor read.
    std::fs::write(dir.join("target"), b"").unwrap();
    let mut child = service(&dir, &config)
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn service");

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let status = || async {
        let r = client
            .get(format!("http://127.0.0.1:{port}/api/service/status"))
            .header("X-Api-Token", TOKEN)
            .send()
            .await;
        match r {
            Ok(r) => r.json::<serde_json::Value>().await.unwrap_or_default(),
            Err(_) => serde_json::Value::Null,
        }
    };
    let mut seen = Vec::new();
    let mut last = serde_json::Value::Null;
    for (folder, make) in [("watch", 0), ("target", 1), ("", 2)] {
        for _ in 0..400 {
            last = status().await;
            let error = last["start_error"].as_str().unwrap_or_default();
            let there = match make {
                0 => error.contains("Watch folder"),
                1 => error.contains("Target folder"),
                // Without FFmpeg on this machine that is the next thing it
                // names, and by then it is past the folders.
                _ => last["running"] == true || error.contains("FFmpeg"),
            };
            if there {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        seen.push(last.clone());
        match make {
            0 => std::fs::create_dir_all(dir.join(folder)).unwrap(),
            1 => std::fs::remove_file(dir.join(folder)).unwrap(),
            _ => {}
        }
    }
    let claimed = dir.join("target").join(".playouttranscode-registry.json").exists();
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);

    for (s, name) in seen.iter().zip(["Watch folder", "Target folder"]) {
        assert_eq!(s["waiting_for_folder"], true, "{s}");
        let error = s["start_error"].as_str().unwrap();
        for needle in [name, "by itself", "station.toml"] {
            assert!(error.contains(needle), "missing {needle:?} in {error}");
        }
    }
    assert_eq!(last["waiting_for_folder"], false, "{last}");
    assert!(claimed, "the folder is claimed before anything is published into it");
}

/// The on-air limit and the pause of the queue in a service that was restarted
/// with them on, and what the hints leave in the audit log.
#[tokio::test]
async fn the_on_air_limit_and_the_pause_survive_a_restart_of_the_service() {
    use serde_json::json;
    let dir = temp_dir("on-air");
    let port = free_port();
    let config = write_config(&dir, port, "127.0.0.1", TOKEN);
    let start = || {
        service(&dir, &config)
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn service")
    };
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let call = |method: &'static str, path: &'static str, body: serde_json::Value| {
        let request = client
            .request(method.parse().unwrap(), format!("{base}{path}"))
            .header("X-Api-Token", TOKEN)
            .json(&body);
        async move {
            // The service may still be starting.
            for _ in 0..200 {
                if let Ok(r) = request.try_clone().unwrap().send().await {
                    let status = r.status().as_u16();
                    return (status, r.json::<serde_json::Value>().await.unwrap_or_default());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("the service did not answer");
        }
    };

    let mut child = start();
    let before = call("GET", "/api/health", json!(null)).await.1["air_guard"].clone();
    let mut answers = Vec::new();
    for _ in 0..3 {
        answers.push(call("PUT", "/api/v2/host-hint", json!({"on_air": true, "headroom": "tight"})).await);
    }
    let anonymous = {
        let send = |method: reqwest::Method, path: &str| {
            client
                .request(method, format!("{base}{path}"))
                .json(&json!({"on_air": false}))
                .send()
        };
        [
            send(reqwest::Method::PUT, "/api/v2/host-hint").await.unwrap().status().as_u16(),
            send(reqwest::Method::POST, "/api/v2/host-hint/release").await.unwrap().status().as_u16(),
        ]
    };
    let live = call("POST", "/api/v2/host-hint/release", json!({})).await;
    let paused = call("POST", "/api/v2/queue/pause", json!({})).await;
    // The save goes on behind the answer.
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Killed, as in a crash or a power cut: nothing is saved on the way out.
    let _ = child.kill();
    let _ = child.wait();

    let mut child = start();
    let after = call("GET", "/api/health", json!(null)).await.1["air_guard"].clone();
    let still_paused = call("GET", "/api/v2/queue", json!(null)).await.1;
    let too_soon = call("POST", "/api/v2/host-hint/release", json!({})).await;
    let off = call("PUT", "/api/v2/host-hint", json!({"on_air": false})).await;
    let end = call("GET", "/api/v2/host-hint", json!(null)).await.1;
    let bad = call("PUT", "/api/v2/host-hint", json!({"headroom": "ok"})).await.0;
    // The audit log is written behind the answer too.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = child.kill();
    let _ = child.wait();
    let audit: String = std::fs::read_dir(dir.join("data").join("logs"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("audit.log"))
        .map(|e| std::fs::read_to_string(e.path()).unwrap())
        .collect();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!((&before["mode"], &before["on_air"]), (&json!("normal"), &json!(null)));
    for a in answers {
        assert_eq!(a, (200, json!({"applied": true, "mode": "guarded", "reason": null})));
    }
    assert_eq!((live.0, &live.1["error"]), (409, &json!("aether_is_on_air")));
    assert_eq!(after["mode"], "guarded", "{after}");
    assert_eq!(after["cpu_percent"], 20);
    assert_eq!((paused.0, &still_paused["paused"]), (200, &json!(true)));
    assert_eq!(still_paused["paused_since"], paused.1["queue"]["paused_since"]);
    assert_eq!(after["contact_lost"], false, "Aether has 15 s to be heard again");
    assert_eq!(after["cpu_limit"], if cfg!(windows) { "applied" } else { "refused" });
    assert_eq!(anonymous, [401, 401]);
    assert_eq!((too_soon.0, &too_soon.1["error"]), (409, &json!("aether_is_on_air")));
    assert_eq!((off.0, &off.1["mode"]), (200, &json!("normal")));
    assert_eq!(end["on_air"], false);
    assert_eq!([&before["heard"], &after["heard"], &end["heard"]], [&json!(false), &json!(false), &json!(true)]);
    assert_eq!(bad, 422);
    // Three hints, one change, one line.
    assert_eq!(audit.matches("on_air=true").count(), 1, "{audit}");
    assert_eq!(audit.matches("/host-hint/release").count(), 2, "{audit}");
}

/// The second door: anything that starts the listener without `run_service`.
#[tokio::test]
async fn the_server_itself_refuses_an_open_bind_without_a_token() {
    let s = common::spawn_test_server().await;
    let deps = common::deps_for(&s, |_| {});
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        playout_transcode::server::run_server_with_shutdown(
            free_port(),
            "0.0.0.0",
            deps,
            std::future::pending(),
        ),
    )
    .await
    .expect("must return at once instead of listening");
    let err = result.expect_err("0.0.0.0 without a token must not listen");
    assert!(err.contains("api_token"), "{err}");
}
