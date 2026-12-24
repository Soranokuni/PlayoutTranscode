//! What the API token promises about the running process (T1, F-02): the service
//! refuses to open the API to the network without one, and never logs it.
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
