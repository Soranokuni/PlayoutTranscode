//! `PUT /api/config`: how config.toml is written, and the settings of the
//! server itself.

mod common;

use common::{deps_for, spawn_test_server, spawn_test_server_with, TestServer, TestServerOptions};
use playout_transcode::notify;
use playout_transcode::config::{gen_api_token, AppConfig};
use serde_json::{json, Value};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Everything any test here logs, at every level.
fn log() -> &'static Arc<Mutex<Vec<u8>>> {
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    static LOG: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOG.get_or_init(|| {
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = log.clone();
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || Sink(sink.clone()))
            .init();
        log
    })
}

/// A file as somebody keeps it by hand, saying what the harness has in memory.
fn hand_written(s: &TestServer) -> String {
    format!(
        "# Studio 2\r\ninitialized = true\r\nstation = 'KRITI'   # not ours\r\n\r\n\
         [profile_a]\r\ncrf = 0x16  # measured\r\nmaxrate = '20M'\r\nbufsize = \"30M\"\r\n\r\n\
         [paths]\r\nwatch_folder = '{}'\r\ntarget_folder = '{}'\r\n\r\n\
         [future.section]\r\nx = 1\r\n\r\n[encoding]\r\n  tune   =  'film' # why\r\n",
        s.watch_dir.display(),
        s.target_dir.display()
    )
}

async fn server_with_file() -> (TestServer, String) {
    let s = spawn_test_server().await;
    let text = hand_written(&s);
    std::fs::write(&s.config_path, &text).unwrap();
    (s, text)
}

async fn put(s: &TestServer, body: Value) -> (u16, Value) {
    let r = s.put_json_confirmed("/api/config", body).await;
    (r.status().as_u16(), r.json().await.unwrap())
}

fn read(s: &TestServer) -> String {
    std::fs::read_to_string(&s.config_path).unwrap()
}

fn backups(s: &TestServer) -> Vec<PathBuf> {
    let mut all: Vec<_> = std::fs::read_dir(&s.root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with(".bak.toml"))
        .collect();
    all.sort();
    all
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// The next start of the service: the same registry, the settings of the file.
async fn restart(s: &TestServer) -> String {
    let deps = deps_for(s, |_| {});
    *deps.config.lock() = AppConfig::load(s.config_path.to_str()).unwrap().0;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = playout_transcode::server::build_router(addr.port(), "127.0.0.1", deps);
    tokio::spawn(async move { axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await });
    format!("http://{addr}")
}

async fn status_with_token(s: &TestServer, base: &str, token: &str) -> u16 {
    let r = s.client().get(format!("{base}/api/config")).header("X-Api-Token", token).send().await.unwrap();
    r.status().as_u16()
}

#[tokio::test]
async fn a_change_leaves_the_rest_of_the_file_as_it_was() {
    let (s, text) = server_with_file().await;
    let (status, body) = put(&s, json!({ "encoding": { "tune": "grain" }, "profile_a": { "crf": 20 } })).await;
    assert_eq!((status, body), (200, json!({ "success": true })));
    assert_eq!(read(&s), text.replace("'film'", "\"grain\"").replace("0x16", "20"));

    let all = backups(&s);
    assert_eq!(all.len(), 1);
    assert_eq!(std::fs::read_to_string(&all[0]).unwrap(), text, "the file as it was");
    let name = all[0].file_name().unwrap().to_str().unwrap();
    let time = name.strip_prefix("config.").and_then(|n| n.strip_suffix(".bak.toml")).unwrap();
    assert!(chrono::NaiveDateTime::parse_from_str(time, "%Y%m%d-%H%M%S").is_ok(), "{name}");
    assert!(!s.root.join("station.toml.tmp").exists());
}

#[tokio::test]
async fn nothing_changed_writes_nothing() {
    let (s, text) = server_with_file().await;
    let sent = s.get_json("/api/config").await;
    // The whole answer back, as a script may do.
    for body in [json!({}), json!({ "encoding": { "tune": "film" } }), sent.clone()] {
        assert_eq!(put(&s, body).await.0, 200);
    }
    assert_eq!(read(&s), text);
    assert!(backups(&s).is_empty());
    assert_eq!(s.get_json("/api/config").await, sent);
}

#[tokio::test]
async fn a_missing_file_is_written_whole() {
    let s = spawn_test_server().await;
    assert_eq!(put(&s, json!({ "profile_a": { "crf": 20 } })).await.0, 200);
    let saved: AppConfig = toml::from_str(&read(&s)).unwrap();
    assert_eq!((saved.profile_a.crf, saved.server.web_port), (20, 4353));
    assert!(backups(&s).is_empty());
}

#[tokio::test]
async fn an_edit_by_hand_stays_and_is_in_force_afterwards() {
    let (s, text) = server_with_file().await;
    let by_hand = text.replace("maxrate = '20M'", "maxrate = '18M' # Nikos").replace("KRITI", "984");
    std::fs::write(&s.config_path, &by_hand).unwrap();
    assert_eq!(put(&s, json!({ "encoding": { "tune": "grain" } })).await.0, 200);
    assert_eq!(read(&s), by_hand.replace("'film'", "\"grain\""));
    let now = s.get_json("/api/config").await;
    assert_eq!(now["profiles"]["a"]["maxrate"], "18M");
    assert_eq!(now["encoding"]["tune"], "grain");
}

/// The page always sends the policies as it has read them, also those that were
/// not in the file.
#[tokio::test]
async fn a_policy_added_by_hand_stays_when_the_page_sends_the_old_one() {
    let (s, text) = server_with_file().await;
    let page = s.get_json("/api/config").await;
    let sha = "ab".repeat(32);
    let by_hand = format!(
        "{text}\r\n[audio_policy]\r\ntarget_lufs = -16.0 # by hand\r\n\r\n\
         [toolchain_policy]\r\ndownload_sha256 = '{sha}' # by hand\r\n"
    );
    std::fs::write(&s.config_path, &by_hand).unwrap();
    let mut body = json!({
        "encoding": { "tune": "grain" },
        "audio_policy": page["audio_policy"], "toolchain_policy": page["toolchain_policy"],
    });
    assert_eq!(put(&s, body.clone()).await, (200, json!({ "success": true })));
    let saved = by_hand.replace("'film'", "\"grain\"");
    assert_eq!(read(&s), saved);
    let now = s.get_json("/api/config").await;
    assert_eq!(now["audio_policy"]["target_lufs"], -16.0);
    assert_eq!(now["toolchain_policy"]["download_sha256"], json!(sha));

    // One key of it is changed, and the digest was changed by hand once more.
    let again = saved.replace(&sha, &"cd".repeat(32));
    std::fs::write(&s.config_path, &again).unwrap();
    body["audio_policy"] = now["audio_policy"].clone();
    body["audio_policy"]["dual_mono"] = json!(true);
    body["toolchain_policy"] = now["toolchain_policy"].clone();
    assert_eq!(put(&s, body).await.0, 200);
    let want = again
        .replace("# by hand\r\n\r\n", "# by hand\r\ndual_mono = true\r\n\r\n")
        .replace("# not ours\r\n", "# not ours\r\nversion = 2\r\n");
    assert_eq!(read(&s), want);
}

#[tokio::test]
async fn a_file_that_does_not_stand_is_left_alone() {
    let (s, text) = server_with_file().await;
    let secret = gen_api_token();
    for (bad, told) in [
        (format!("{text}[server]\r\napi_token = {secret}\r\n"), "line"),
        (format!("{text}[server]\r\napi_token = \"{secret}\r\n"), "line"),
        (format!("{text}[server]\r\nweb_port = \"{secret}\"\r\n"), "line"),
        // It can be read, and the result would not be accepted.
        (format!("{text}[server]\r\nallowed_hosts = [\"http://{secret}\"]\r\n"), "server.allowed_hosts"),
        (format!("{text}[server]\r\nbind_address = \"0.0.0.0\"\r\n"), "server.bind_address"),
        (text.replace("0x16", "99"), "CRF"),
    ] {
        std::fs::write(&s.config_path, &bad).unwrap();
        let (status, body) = put(&s, json!({ "encoding": { "tune": "grain" } })).await;
        assert_eq!((status, &body["error"]), (409, &json!("config_file_changed")), "{body}");
        let detail = body["detail"].as_str().unwrap();
        assert!(detail.contains(told) && !detail.contains(&secret) && !detail.contains("0.0.0.0"), "{detail}");
        assert_eq!(read(&s), bad);
    }
    assert!(backups(&s).is_empty());
    assert_eq!(s.get_json("/api/config").await["encoding"]["tune"], "film");
}

#[tokio::test]
async fn five_backups_are_kept_and_no_other_file_is_touched() {
    let (s, _) = server_with_file().await;
    let others = ["config.toml", "config.old.bak.toml", "config.20200101-000000.bak.toml.txt", "my.20200101-000000.bak.toml"];
    for name in others {
        std::fs::write(s.root.join(name), "mine").unwrap();
    }
    std::fs::write(s.root.join("config.20200101-000000.bak.toml"), "the oldest").unwrap();
    // Faster than the seconds in the names.
    let mut before = Vec::new();
    for crf in 10..18 {
        before.push(read(&s));
        assert_eq!(put(&s, json!({ "profile_a": { "crf": crf } })).await.0, 200);
    }
    let kept: Vec<String> = backups(&s)
        .iter()
        .map(|p| std::fs::read_to_string(p).unwrap())
        .filter(|t| t != "mine")
        .collect();
    assert_eq!(kept, before[3..], "the last five, in their order");
    for name in others {
        assert_eq!(std::fs::read_to_string(s.root.join(name)).unwrap(), "mine", "{name}");
    }
}

#[cfg(windows)]
fn icacls(path: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("icacls").arg(path).args(args).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    // The lines are indented by the length of the name.
    let said = String::from_utf8_lossy(&out.stdout).replace(&*path.to_string_lossy(), "");
    said.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn allow_new_files(folder: &Path, allow: bool) {
    #[cfg(windows)]
    icacls(folder, if allow { &["/remove:d", "*S-1-1-0"] } else { &["/deny", "*S-1-1-0:(WD)"] });
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if allow { 0o755 } else { 0o555 };
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}

#[tokio::test]
async fn without_a_backup_nothing_is_saved() {
    let (s, text) = server_with_file().await;
    allow_new_files(&s.root, false);
    let answer = put(&s, json!({ "encoding": { "tune": "grain" } })).await;
    allow_new_files(&s.root, true);
    assert_eq!(answer, (500, json!({ "error": "config_backup_failed" })));
    assert_eq!(read(&s), text);
    assert!(backups(&s).is_empty());
    assert_eq!(s.get_json("/api/config").await["encoding"]["tune"], "film");
}

/// The backup and the new file hold the token as the old one does.
#[tokio::test]
async fn the_access_rights_of_the_file_are_kept() {
    let (s, _) = server_with_file().await;
    #[cfg(windows)]
    let rights = |p: &Path| icacls(p, &[]);
    #[cfg(unix)]
    let rights = |p: &Path| std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(p).unwrap().permissions());

    let inherited = rights(&s.config_path);
    assert_eq!(put(&s, json!({ "profile_a": { "crf": 10 } })).await.0, 200);
    assert_eq!(rights(&s.config_path), inherited);
    assert_eq!(rights(&backups(&s)[0]), inherited);

    #[cfg(windows)]
    {
        let me = format!("{}\\{}:F", std::env::var("USERDOMAIN").unwrap(), std::env::var("USERNAME").unwrap());
        icacls(&s.config_path, &["/inheritance:r", "/grant:r", &me]);
        // The administrators, where they were not inherited.
        icacls(&s.config_path, &["/remove", "*S-1-5-32-544"]);
    }
    #[cfg(unix)]
    std::fs::set_permissions(&s.config_path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let own = rights(&s.config_path);
    assert_ne!(own, inherited);
    assert_eq!(put(&s, json!({ "profile_a": { "crf": 11 } })).await.0, 200);
    assert_eq!(rights(&s.config_path), own);
    assert_eq!(rights(&backups(&s)[1]), own);
}

#[tokio::test]
async fn every_refusal_has_its_code() {
    let (s, text) = server_with_file().await;
    let long = "x".repeat(40);
    for (section, key, value, code) in [
        ("server", "web_port", json!(0), "bad_port"),
        ("server", "web_port", json!(70000), "bad_port"),
        ("server", "web_port", json!("80"), "bad_port"),
        ("server", "bind_address", json!("192.0.2.1"), "address_not_here"),
        ("server", "bind_address", json!("media-pc"), "address_not_here"),
        ("server", "bind_address", json!("[127.0.0.1]"), "address_not_here"),
        ("server", "bind_address", json!("[::1"), "address_not_here"),
        ("server", "bind_address", json!("::1]"), "address_not_here"),
        ("server", "bind_address", json!("[[::1]]"), "address_not_here"),
        ("server", "bind_address", json!("[ ::1 ]"), "address_not_here"),
        ("server", "bind_address", json!("::1%1"), "address_not_here"),
        ("server", "bind_address", json!("[::1%1]"), "address_not_here"),
        ("server", "bind_address", json!(""), "address_not_here"),
        ("server", "api_token", json!("short"), "token_too_short"),
        ("server", "api_token", json!(format!("{long} {long}")), "token_bad_characters"),
        ("server", "api_token", json!(format!("{long}ώ")), "token_bad_characters"),
        ("server", "api_token", json!(12345), "token_bad_characters"),
        ("server", "allowed_hosts", json!(["ok", "http://x"]), "bad_host"),
        ("server", "allowed_origins", json!(["http://x/y"]), "bad_origin"),
        ("server", "allowed_origins", json!("http://x"), "bad_origin"),
        ("logging", "level", json!("verbose"), "bad_level"),
        ("logging", "retain_days", json!(-1), "bad_size"),
        ("ingestion", "include_extensions", json!(["mxf", "m/v"]), "bad_extension"),
        ("ingestion", "exclude_extensions", json!([""]), "bad_extension"),
        ("ingestion", "upload_max_gb", json!(0), "bad_size"),
        ("ingestion", "upload_max_gb", json!(u64::MAX), "bad_size"),
    ] {
        let (status, body) = put(&s, json!({ section: { key: value.clone() }, "confirm_lockout": true })).await;
        assert_eq!(status, 422, "{key} {value}: {body}");
        assert!(body["error"].as_str().unwrap().starts_with("Config validation: "), "{body}");
        let has = body["errors"].as_array().unwrap().iter().any(|e| *e == json!({ "key": format!("{section}.{key}"), "code": code }));
        assert!(has, "{key} {value}: {body}");
    }
    // Without a token it is refused, and its own port is not tried.
    let (status, body) = put(&s, json!({ "server": { "bind_address": "0.0.0.0", "web_port": s.port } })).await;
    assert_eq!((status, &body["errors"]), (422, &json!([{ "key": "server.api_token", "code": "token_needed" }])));

    // As before for the others.
    let (status, body) = put(&s, json!({ "encoding": { "tune": "bogus" } })).await;
    assert!(status == 422 && body.get("errors").is_none(), "{body}");
    assert_eq!(read(&s), text);
    assert!(backups(&s).is_empty());
}

/// There would be no page to repair it with. Every value goes the way of the
/// start: the file is loaded, the logging set up and the listener opened.
#[tokio::test]
async fn the_service_starts_with_whatever_was_accepted() {
    use std::net::ToSocketAddrs;
    log();
    let (s, text) = server_with_file().await;
    let v6 = TcpListener::bind("[::1]:0").is_ok();
    let token = gen_api_token();
    for (address, saved) in [
        ("127.0.0.1", "127.0.0.1"),
        (" 127.0.0.1\t", "127.0.0.1"),
        ("127.0.0.2", "127.0.0.2"),
        ("::1", "::1"),
        ("[::1]", "::1"),
        (" [::1] ", "::1"),
        ("0:0:0:0:0:0:0:1", "::1"),
        ("0.0.0.0", "0.0.0.0"),
        ("::", "::"),
        ("[::]", "::"),
    ] {
        if saved.contains(':') && !v6 {
            continue;
        }
        std::fs::write(&s.config_path, &text).unwrap();
        // What is in force is what the file says.
        assert_eq!(put(&s, json!({ "server": { "bind_address": "127.0.0.3" }, "confirm_lockout": true })).await.0, 200);
        let port = free_port();
        let body = json!({
            "server": {
                "bind_address": address, "web_port": port, "api_token": token,
                "allowed_origins": ["http://:", "http://*", " https://a b ", "http://ώ:x", "http://a\u{7f}\nb"],
                "allowed_hosts": ["...", " - ", "_"],
            },
            "logging": { "level": " TRACE ", "retain_days": 65535 },
            "confirm_lockout": true,
        });
        let (status, answer) = put(&s, body).await;
        assert_eq!(status, 200, "{address:?}: {answer}");

        let (config, _) = AppConfig::load(s.config_path.to_str()).unwrap();
        config.validate().unwrap();
        assert_eq!(config.server.bind_address, saved, "{address:?}");
        assert_eq!(config.logging.level, "trace");
        playout_transcode::logging::init_logging(&config.logging.level);
        let (bind, port) = (config.server.bind_address.clone(), config.server.web_port);
        // As the listener looks it up. The ones for all addresses are not
        // opened: Windows would ask about its firewall.
        let to: Vec<SocketAddr> = format!("{bind}:{port}").to_socket_addrs().unwrap().collect();
        assert_eq!(to, [SocketAddr::new(saved.parse().unwrap(), port)]);
        if !to[0].ip().is_loopback() {
            continue;
        }
        let deps = deps_for(&s, |_| {});
        *deps.config.lock() = config;
        let server = tokio::spawn(async move { playout_transcode::server::run_server(port, &bind, deps).await });
        let mut answer = None;
        for _ in 0..100 {
            assert!(!server.is_finished(), "{address:?}: {:?}", server.await);
            if let Ok(r) = s.client().get(format!("http://{}/api/health", to[0])).send().await {
                answer = Some(r.status().as_u16());
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(answer, Some(200), "{address:?}");
        server.abort();
    }
}

/// `[::1]` in the file and `::1` from the page are one address.
#[tokio::test]
async fn another_way_to_write_the_address_is_no_change() {
    let s = spawn_test_server_with(TestServerOptions {
        config: Box::new(|c| c.server.bind_address = "[::1]".into()),
        ..Default::default()
    })
    .await;
    let text = format!("{}\r\n[server]\r\nbind_address = '[::1]'\r\n", hand_written(&s));
    std::fs::write(&s.config_path, &text).unwrap();
    for same in ["[::1]", "::1", " ::1 "] {
        assert_eq!(put(&s, json!({ "server": { "bind_address": same } })).await.0, 200, "{same:?}");
    }
    assert_eq!(read(&s), text);
}

#[tokio::test]
async fn a_port_that_is_taken_is_refused_and_the_own_one_is_not() {
    let (s, _) = server_with_file().await;
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = other.local_addr().unwrap().port();
    let (status, body) = put(&s, json!({ "server": { "web_port": port }, "confirm_lockout": true })).await;
    assert_eq!((status, &body["errors"]), (422, &json!([{ "key": "server.web_port", "code": "port_taken" }])));
    drop(other);
    for port in [port, s.port] {
        let (status, body) = put(&s, json!({ "server": { "web_port": port }, "confirm_lockout": true })).await;
        assert_eq!(status, 200, "{body}");
    }
}

#[tokio::test]
async fn all_that_is_wrong_is_listed() {
    let s = spawn_test_server().await;
    let body = json!({
        "server": { "web_port": 0, "bind_address": "192.0.2.1", "api_token": "a b", "allowed_hosts": ["a/b"] },
        "logging": { "level": "loud" },
        "ingestion": { "upload_max_gb": 0 },
    });
    let (status, body) = put(&s, body).await;
    assert_eq!(status, 422);
    let codes: Vec<&str> = body["errors"].as_array().unwrap().iter().map(|e| e["code"].as_str().unwrap()).collect();
    assert_eq!(
        codes,
        ["bad_port", "address_not_here", "token_too_short", "token_bad_characters", "bad_host", "bad_level", "bad_size"]
    );
}

#[tokio::test]
async fn a_change_that_can_lock_the_operator_out_is_asked_first() {
    let (s, text) = server_with_file().await;
    let mut body = json!({ "server": {
        "web_port": s.port, "bind_address": "0.0.0.0", "allowed_hosts": ["media-pc.lan"], "api_token": gen_api_token(),
    } });
    let (status, answer) = put(&s, body.clone()).await;
    let lockout = json!(["web_port", "bind_address", "allowed_hosts", "api_token"]);
    assert_eq!((status, answer), (409, json!({ "error": "confirm_needed", "lockout": lockout })));
    assert_eq!(read(&s), text);

    // What is wrong comes first.
    let mut wrong = body.clone();
    wrong["logging"] = json!({ "level": "loud" });
    assert_eq!(put(&s, wrong).await.0, 422);

    body["confirm_lockout"] = json!(true);
    assert_eq!(put(&s, body.clone()).await.0, 200);
    let now = s.get_json("/api/config").await["server"].clone();
    assert_eq!((&now["bind_address"], &now["api_token_set"]), (&json!("0.0.0.0"), &json!(true)));
    assert_eq!(now["running"], json!({ "web_port": s.port, "bind_address": "127.0.0.1" }));
    // The same again changes nothing, so there is nothing to ask.
    body.as_object_mut().unwrap().remove("confirm_lockout");
    assert_eq!(put(&s, body).await.0, 200);
    assert_eq!(put(&s, json!({ "server": { "allowed_origins": ["http://localhost:5173"] } })).await.0, 200);
    // The token cannot go while other computers can reach the service.
    let (_, body) = put(&s, json!({ "server": { "api_token": "" }, "confirm_lockout": true })).await;
    assert_eq!(body["errors"], json!([{ "key": "server.api_token", "code": "token_needed" }]));
}

#[tokio::test]
async fn restart_needed_until_it_is_set_back() {
    let (s, _) = server_with_file().await;
    let needed = || async { s.get_json("/api/config").await["server"]["restart_needed"].clone() };
    assert_eq!(needed().await, false);
    for (change, back) in [
        (json!({ "server": { "allowed_hosts": ["pc"] } }), json!({ "server": { "allowed_hosts": [] } })),
        (json!({ "server": { "web_port": free_port() } }), json!({ "server": { "web_port": s.port } })),
        (json!({ "logging": { "level": " DEBUG " } }), json!({ "logging": { "level": "info" } })),
        (json!({ "logging": { "retain_days": 3 } }), json!({ "logging": { "retain_days": 14 } })),
    ] {
        for (mut body, want) in [(change, true), (back, false)] {
            // The harness listens on another port than its settings say, and 4353 is not to be tried.
            if !want && body["server"].get("web_port").is_some() {
                let text = read(&s);
                let line = text.lines().find(|l| l.starts_with("web_port")).unwrap();
                std::fs::write(&s.config_path, text.replace(line, "web_port = 4353")).unwrap();
                body = json!({ "profile_a": { "crf": 12 } });
            }
            body["confirm_lockout"] = json!(true);
            let (status, answer) = put(&s, body.clone()).await;
            assert_eq!(status, 200, "{body} {answer}");
            assert_eq!(needed().await, want, "{body}");
        }
    }
    assert_eq!(put(&s, json!({ "ingestion": { "settle_secs": 7 } })).await.0, 200);
    assert_eq!(needed().await, false);
}

#[tokio::test]
async fn lists_and_sizes_are_cleaned_and_read_back() {
    let (s, _) = server_with_file().await;
    let body = json!({
        "ingestion": { "include_extensions": [".MXF", "*.mov", " mp4 ", "mov"], "exclude_extensions": ["avi"], "upload_max_gb": 50 },
        "logging": { "level": "Warn", "retain_days": 30 },
    });
    assert_eq!(put(&s, body).await.0, 200);
    let now = s.get_json("/api/config").await;
    assert_eq!(now["ingestion"]["include_extensions"], json!(["mxf", "mov", "mp4"]));
    assert_eq!(now["ingestion"]["exclude_extensions"], json!(["avi"]));
    assert_eq!(now["ingestion"]["upload_max_gb"], 50);
    assert_eq!(now["logging"], json!({ "level": "warn", "retain_days": 30 }));
}

#[tokio::test]
async fn a_new_token_holds_from_the_next_start_and_is_never_shown() {
    let log = log();
    let (old, new) = (gen_api_token(), gen_api_token());
    let started_with = old.clone();
    let s = spawn_test_server_with(TestServerOptions {
        config: Box::new(move |c| c.server.api_token = started_with),
        ..Default::default()
    })
    .await;
    let text = format!("{}\r\n[server]\r\napi_token = '{old}'\r\n", hand_written(&s));
    std::fs::write(&s.config_path, &text).unwrap();

    let send = |body: Value| {
        let request = s
            .client()
            .put(s.url("/api/config"))
            .header("X-Api-Token", &old)
            .header("X-Confirm-Destructive", "yes")
            .json(&body);
        async move {
            let r = request.send().await.unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        }
    };
    let mut answers = Vec::new();
    for (body, want) in [
        (json!({ "server": { "api_token": new } }), 409),
        (json!({ "server": { "api_token": format!("{new} ώ") } }), 422),
        (json!({ "server": { "api_token": [new] } }), 422),
        (json!({ "server": { "api_token": &new[..20] } }), 422),
        (json!({ "server": new }), 200),
        (json!({ "server": { "api_token": new }, "encoding": { "tune": "bogus" } }), 422),
        (json!({ "server": { "api_token": new }, "confirm_lockout": true }), 200),
        // Again, now that it is the saved one.
        (json!({ "server": { "api_token": "short" }, "confirm_lockout": true }), 422),
    ] {
        let (status, answer) = send(body).await;
        assert_eq!(status, want, "{answer}");
        answers.push(answer);
    }
    assert_eq!(read(&s), text.replace(&format!("'{old}'"), &format!("\"{new}\"")));

    assert_eq!(status_with_token(&s, &s.base_url, &old).await, 200);
    assert_eq!(status_with_token(&s, &s.base_url, &new).await, 401);
    let next = restart(&s).await;
    assert_eq!(status_with_token(&s, &next, &new).await, 200);
    assert_eq!(status_with_token(&s, &next, &old).await, 401);

    let r = s.client().get(s.url("/api/config")).header("X-Api-Token", &old).send().await.unwrap();
    answers.push(r.text().await.unwrap());
    let logged = String::from_utf8_lossy(&log.lock().unwrap()).into_owned();
    assert!(logged.contains("server.api_token") && logged.contains("destructive operation"), "the audit names it");
    answers.push(logged);
    for said in answers {
        assert!(!said.contains(&new[..20]) && !said.contains(&old), "{said}");
    }
}

#[tokio::test]
async fn only_the_address_changes_on_the_own_port() {
    let (s, _) = server_with_file().await;
    assert_eq!(put(&s, json!({ "server": { "web_port": s.port }, "confirm_lockout": true })).await.0, 200);
    let body = json!({ "server": { "bind_address": "0.0.0.0", "api_token": gen_api_token() } });
    let (status, answer) = put(&s, body).await;
    assert_eq!((status, &answer["lockout"]), (409, &json!(["bind_address", "api_token"])), "{answer}");
}

/// The save goes on without the client, and the audit log says what it was.
#[tokio::test]
async fn a_change_is_recorded_once_also_when_the_client_leaves() {
    let log = log();
    let audit = |needle: &str| {
        let text = String::from_utf8_lossy(&log.lock().unwrap()).into_owned();
        text.lines().filter(|l| l.contains(" audit: ") && l.contains(needle)).map(str::to_string).collect::<Vec<_>>()
    };
    let s = spawn_test_server().await;
    std::fs::write(&s.config_path, hand_written(&s)).unwrap();
    let deps = deps_for(&s, |_| {});
    let config = deps.config.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = playout_transcode::server::build_router(addr.port(), "127.0.0.1", deps);
    tokio::spawn(async move { axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await });
    let token = gen_api_token();
    let send = |crf: u8| {
        s.client()
            .put(format!("http://{addr}/api/config"))
            .header("X-Confirm-Destructive", "yes")
            .header("X-Aether-Client", format!("leaves-{crf}"))
            .json(&json!({ "profile_c": { "crf": crf }, "server": { "api_token": token }, "confirm_lockout": true }))
    };

    // The change waits here, and the client does not.
    let (locked, is_locked) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _held = config.lock();
        locked.send(()).unwrap();
        let _ = released.recv();
    });
    is_locked.recv().unwrap();
    let gone = send(47).timeout(std::time::Duration::from_millis(500)).send().await;
    assert!(gone.unwrap_err().is_timeout());
    for _ in 0..100 {
        if !audit("leaves-47").is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(audit("leaves-47")[0].contains("client_left_before_the_answer"));
    drop(release);
    holder.join().unwrap();
    for _ in 0..100 {
        if !audit("profile_c.crf=47").is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let lines = audit("profile_c.crf=47");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("server.api_token") && !lines[0].contains(&token), "{lines:?}");
    assert!(read(&s).contains("crf = 47"));

    assert_eq!(send(46).send().await.unwrap().status(), 200);
    let lines = audit("profile_c.crf=46");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("leaves-46"), "{lines:?}");
    assert_eq!(audit("saved_after_the_client_left").len(), 1);
}

/// They hold the token.
#[tokio::test]
async fn no_route_shows_a_backup() {
    let s = spawn_test_server().await;
    let secret = gen_api_token();
    // In memory there is none, so that every route answers without it.
    let text = format!("{}\r\n[server]\r\napi_token = '{secret}'\r\n", hand_written(&s));
    std::fs::write(&s.config_path, text).unwrap();
    assert_eq!(put(&s, json!({ "profile_a": { "crf": 10 } })).await.0, 200);
    let backup = backups(&s).remove(0);
    assert!(std::fs::read_to_string(&backup).unwrap().contains(&secret));
    let name = backup.file_name().unwrap().to_str().unwrap();

    // The route of the notifications answers only once they are started.
    struct NoSecrets;
    impl notify::SecretStore for NoSecrets {
        fn read(&self, _: &str) -> Result<Option<Vec<u8>>, notify::StoreError> {
            Ok(None)
        }
        fn write(&self, _: &str, _: &[u8]) -> Result<(), notify::StoreError> {
            Err(notify::StoreError)
        }
        fn delete(&self, _: &str) -> Result<(), notify::StoreError> {
            Ok(())
        }
    }
    let deps = notify::Deps {
        pool: s.pool.clone(),
        config: Default::default(),
        jobs: s.jobs.clone(),
        handle: s.service_handle.clone(),
        secrets: std::sync::Arc::new(NoSecrets),
        event_log: |_| {},
        room: notify::real_room,
        times: notify::Times::default(),
        began: String::new(),
    };
    s.service_handle.notices.start(deps).await;

    let mut said = Vec::new();
    // It lies two folders above the page.
    for path in [
        format!("/{name}"),
        format!("/../../{name}"),
        format!("/assets/../../../{name}"),
        format!("/%2e%2e/%2e%2e/{name}"),
        format!("/..%2f..%2f{name}"),
        format!("/..%5c..%5c{name}"),
        format!("/..\\..\\{name}"),
        format!("/{}", backup.display()),
        format!("/api/v2/play/{name}"),
        format!("/api/config/{name}"),
    ] {
        said.push(s.raw_request(&format!("GET {path} HTTP/1.1"), &format!("127.0.0.1:{}", s.port)).await);
    }
    // Every route of the server that reads and needs no id.
    let source = include_str!("../src/server.rs");
    let router = &source[source.find("let api = Router::new()").unwrap()..source.find("let events = Router::new()").unwrap()];
    let (v1, v2) = router.split_once("let api_v2 = Router::new()").unwrap();
    let mut asked = 0;
    for (prefix, routes) in [("/api", v1), ("/api/v2", v2)] {
        for route in routes.split(".route(").skip(1) {
            let path = route.split('"').nth(1).unwrap();
            if route.contains("get(") && !path.contains('{') {
                let r = s.get(&format!("{prefix}{path}")).await;
                assert!(r.status().is_success(), "{prefix}{path} {}", r.status());
                said.push(r.text().await.unwrap());
                asked += 1;
            }
        }
    }
    assert!(asked > 30, "{asked}");
    for answer in said {
        assert!(!answer.contains(&secret) && !answer.contains(".bak.toml"), "{answer}");
    }
}

/// Without a token a web page of somebody else must not be able to set one.
#[tokio::test]
async fn another_page_cannot_change_the_server() {
    let (s, text) = server_with_file().await;
    let body = json!({ "server": { "api_token": gen_api_token() }, "confirm_lockout": true });
    let own = format!("127.0.0.1:{}", s.port);
    for (host, origin, client, want) in [
        (own.as_str(), "http://evil.example", None, 403),
        ("evil.example", "http://evil.example", Some("web-ui"), 421),
        ("evil.example", "http://evil.example", None, 421),
    ] {
        let mut r = s
            .client()
            .put(s.url("/api/config"))
            .header("Host", host)
            .header("Origin", origin)
            .header("X-Confirm-Destructive", "yes")
            .json(&body);
        if let Some(c) = client {
            r = r.header("X-Aether-Client", c);
        }
        assert_eq!(r.send().await.unwrap().status(), want, "{host} {client:?}");
    }
    // To send the header a page has to ask first, and gets no permission.
    let r = s
        .client()
        .request(reqwest::Method::OPTIONS, s.url("/api/config"))
        .header("Origin", "http://evil.example")
        .header("Access-Control-Request-Method", "PUT")
        .header("Access-Control-Request-Headers", "x-aether-client,x-confirm-destructive,content-type")
        .send()
        .await
        .unwrap();
    assert!(r.headers().get("access-control-allow-origin").is_none());
    assert_eq!(read(&s), text);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_changes_at_once_both_survive() {
    let (s, _) = server_with_file().await;
    for round in 0..10u64 {
        let (a, b) = tokio::join!(
            put(&s, json!({ "profile_a": { "crf": 10 + round } })),
            put(&s, json!({ "ingestion": { "upload_max_gb": 10 + round } })),
        );
        assert_eq!((a.0, b.0), (200, 200), "{a:?} {b:?}");
        let saved: AppConfig = toml::from_str(&read(&s)).unwrap();
        assert_eq!((saved.profile_a.crf as u64, saved.ingestion.upload_max_gb), (10 + round, 10 + round));
        let now = s.get_json("/api/config").await;
        assert_eq!((&now["profiles"]["a"]["crf"], &now["ingestion"]["upload_max_gb"]), (&json!(10 + round), &json!(10 + round)));
    }
}
