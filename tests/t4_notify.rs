//! What the operator is told, and by whom. Every receiver here is a small
//! server of this file on 127.0.0.1, and every secret is kept in memory.

mod common;

use common::{deps_for, spawn_test_server, TestServer};
use playout_transcode::config::AppConfig;
use playout_transcode::db;
use playout_transcode::disk::Space;
use playout_transcode::jobs::{JobPhase, JobQueue, JobRecord};
use playout_transcode::notify::{Deps, SecretStore, StoreError, Times};
use playout_transcode::service_handle::ServiceHandle;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const PASSWORD: &str = "pa55-of-the-mail";
const SECRET: &str = "s3cret-of-the-hook";

/// Everything any test here logs, at every level.
fn log() -> &'static Arc<Mutex<Vec<u8>>> {
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl Write for Sink {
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

// ---------------------------------------------------------------------------
// The receivers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Mail {
    /// Takes everything, with a login or without.
    Takes,
    RefusesLogin,
    /// Not now, this many times.
    LoginLater(u64),
    /// Says it can do STARTTLS, and then talks nonsense.
    BadTls,
    /// Takes the connection and never says a word.
    Silent,
    /// Refuses the recipient this many times.
    Busy(u64),
    /// Works, and lets this command wait two seconds, a line at a time, so that
    /// no single answer is late. The greeting is `""`.
    Drips(&'static str),
}

/// A mail server without STARTTLS, unless it is a bad one.
struct Smtp {
    port: u16,
    /// Every line it was told, over all connections.
    lines: Arc<Mutex<Vec<String>>>,
    mails: Arc<Mutex<Vec<String>>>,
}

impl Smtp {
    fn new(how: Mail) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (lines, mails) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
        let (l, m, refused) = (lines.clone(), mails.clone(), Arc::new(AtomicU64::new(0)));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (l, m, refused) = (l.clone(), m.clone(), refused.clone());
                std::thread::spawn(move || {
                    let _ = Self::talk(stream, how, &l, &m, &refused);
                });
            }
        });
        Self { port, lines, mails }
    }

    fn talk(mut out: TcpStream, how: Mail, lines: &Mutex<Vec<String>>, mails: &Mutex<Vec<String>>, refused: &AtomicU64) -> std::io::Result<()> {
        let mut input = BufReader::new(out.try_clone()?);
        if how == Mail::Silent {
            lines.lock().unwrap().push("(connected)".into());
            while input.read(&mut [0; 512])? > 0 {}
            return Ok(());
        }
        let drip = |out: &mut TcpStream, at: &'static str, code: &str| -> std::io::Result<()> {
            for _ in 0..if how == Mail::Drips(at) { 10 } else { 0 } {
                out.write_all(format!("{code}-wait\r\n").as_bytes())?;
                std::thread::sleep(Duration::from_millis(200));
            }
            Ok(())
        };
        drip(&mut out, "", "220")?;
        out.write_all(b"220 test\r\n")?;
        loop {
            let mut line = Vec::new();
            if input.read_until(b'\n', &mut line)? == 0 {
                return Ok(());
            }
            let line = String::from_utf8_lossy(&line).trim_end().to_string();
            lines.lock().unwrap().push(line.clone());
            if line.starts_with("MAIL") {
                drip(&mut out, "MAIL", "250")?;
            }
            let answer: &[u8] = match line.split(' ').next().unwrap_or_default() {
                "EHLO" if how == Mail::BadTls => b"250-test\r\n250-STARTTLS\r\n250 AUTH PLAIN LOGIN\r\n",
                "EHLO" => b"250-test\r\n250 AUTH PLAIN LOGIN\r\n",
                "STARTTLS" => {
                    out.write_all(b"220 go\r\n")?;
                    let _ = input.read(&mut [0; 1024])?;
                    out.write_all(b"this is no TLS at all\r\n")?;
                    return Ok(());
                }
                "AUTH" if how == Mail::RefusesLogin => b"535 5.7.8 no, nikos@example.test\r\n",
                "AUTH" if matches!(how, Mail::LoginLater(n) if refused.fetch_add(1, Ordering::SeqCst) < n) => {
                    b"454 4.7.0 not now\r\n"
                }
                "AUTH" => b"235 ok\r\n",
                "RCPT" if matches!(how, Mail::Busy(n) if refused.fetch_add(1, Ordering::SeqCst) < n) => {
                    b"451 <nikos@example.test> come back later\r\n"
                }
                "DATA" => {
                    out.write_all(b"354 go on\r\n")?;
                    let mut mail = String::new();
                    while !mail.ends_with("\r\n.\r\n") {
                        if input.read_line(&mut mail)? == 0 {
                            return Ok(());
                        }
                    }
                    mails.lock().unwrap().push(mail);
                    b"250 taken\r\n"
                }
                "QUIT" => {
                    out.write_all(b"221 bye\r\n")?;
                    return Ok(());
                }
                _ => b"250 ok\r\n",
            };
            out.write_all(answer)?;
        }
    }

    fn count(&self) -> usize {
        self.mails.lock().unwrap().len()
    }

    fn was_told(&self, word: &str) -> usize {
        self.lines.lock().unwrap().iter().filter(|l| l.starts_with(word)).count()
    }
}

/// Answers every request with what `answer` gives, and nothing if that is empty.
struct Http {
    port: u16,
    got: Arc<Mutex<Vec<(String, String)>>>,
}

impl Http {
    fn new(answer: impl Fn(usize) -> String + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let got = Arc::new(Mutex::new(Vec::new()));
        let (g, answer) = (got.clone(), Arc::new(answer));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (g, answer) = (g.clone(), answer.clone());
                std::thread::spawn(move || {
                    let _ = Self::talk(stream, &g, &*answer);
                });
            }
        });
        Self { port, got }
    }

    fn ok() -> Self {
        Self::new(|_| "200 OK".into())
    }

    fn talk(mut out: TcpStream, got: &Mutex<Vec<(String, String)>>, answer: &dyn Fn(usize) -> String) -> std::io::Result<()> {
        let mut input = BufReader::new(out.try_clone()?);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            if input.read_line(&mut head)? == 0 {
                return Ok(());
            }
        }
        let length = head.to_lowercase().split("content-length: ").nth(1).and_then(|l| l.lines().next()?.parse().ok()).unwrap_or(0);
        let mut body = vec![0; length];
        input.read_exact(&mut body)?;
        let n = {
            let mut got = got.lock().unwrap();
            got.push((head, String::from_utf8(body).unwrap()));
            got.len()
        };
        match answer(n).as_str() {
            "" => drop(input.read(&mut [0])?),
            status => out.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes())?,
        }
        Ok(())
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/hook/of-the-station", self.port)
    }

    fn count(&self) -> usize {
        self.got.lock().unwrap().len()
    }
}

// ---------------------------------------------------------------------------
// The service
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Memory {
    kept: Mutex<HashMap<String, Vec<u8>>>,
    refuses: AtomicBool,
}

impl SecretStore for Memory {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.kept.lock().unwrap().get(name).cloned())
    }
    fn write(&self, name: &str, value: &[u8]) -> Result<(), StoreError> {
        if self.refuses.load(Ordering::SeqCst) {
            return Err(StoreError);
        }
        self.kept.lock().unwrap().insert(name.into(), value.to_vec());
        Ok(())
    }
    fn delete(&self, name: &str) -> Result<(), StoreError> {
        self.kept.lock().unwrap().remove(name);
        Ok(())
    }
}

/// In place of the Windows Event Log, for all tests together.
static EVENT_LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn event_log(text: &str) {
    EVENT_LOG.lock().unwrap().push(text.to_string());
}

fn times() -> Times {
    let ms = Duration::from_millis;
    Times {
        together: ms(200),
        retries: [ms(100), ms(100)],
        look: ms(40),
        space: ms(40),
        away: ms(300),
        email: ms(500),
        webhook: ms(500),
        test: ms(0),
    }
}

/// For what does not test the limits: a slow computer is not a receiver that is away.
fn patient() -> Times {
    Times { email: Duration::from_secs(15), webhook: Duration::from_secs(10), ..times() }
}

struct Site {
    base: TestServer,
    url: String,
    jobs: JobQueue,
    handle: ServiceHandle,
    store: Arc<Memory>,
    client: reqwest::Client,
}

type Room = fn(&Path) -> (bool, Option<Space>);

fn room_unknown(_: &Path) -> (bool, Option<Space>) {
    (true, None)
}

async fn site() -> Site {
    site_with("").await
}

/// With this at the end of its `config.toml`.
async fn site_with(text: &str) -> Site {
    log();
    let base = spawn_test_server().await;
    let paths = format!(
        "initialized = true\n[paths]\nwatch_folder = '{}'\ntarget_folder = '{}'\n\n",
        base.watch_dir.display(),
        base.target_dir.display()
    );
    std::fs::write(&base.config_path, paths + text).unwrap();
    open(base, Arc::default(), times(), room_unknown).await
}

/// A start of the service over what is there.
async fn open(base: TestServer, store: Arc<Memory>, times: Times, room: Room) -> Site {
    let began = chrono::Utc::now().to_rfc3339();
    let mut deps = deps_for(&base, |_| {});
    *deps.config.lock() = AppConfig::load(base.config_path.to_str()).expect("the service starts").0;
    deps.service_handle = ServiceHandle::new();
    deps.jobs = JobQueue::new(tokio::sync::broadcast::channel(1024).0, Some(base.pool.clone()));
    deps.jobs.spawn_persister();
    deps.jobs.populate(db::load_durable_jobs_for_queue(&base.pool, 500).await.unwrap());
    let (jobs, handle) = (deps.jobs.clone(), deps.service_handle.clone());
    let notices = Deps {
        pool: base.pool.clone(),
        config: deps.config.clone(),
        jobs: jobs.clone(),
        handle: handle.clone(),
        secrets: store.clone(),
        event_log,
        room,
        times,
        began,
    };
    handle.notices.start(notices).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = deps.config.lock().server.api_token.clone();
    let app = playout_transcode::server::build_router(addr.port(), "127.0.0.1", deps);
    tokio::spawn(async move { axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await });
    let mut headers = reqwest::header::HeaderMap::new();
    if !token.is_empty() {
        headers.insert("X-Api-Token", token.parse().unwrap());
    }
    let client = reqwest::Client::builder().no_proxy().default_headers(headers).build().unwrap();
    Site { base, url: format!("http://{addr}"), jobs, handle, store, client }
}

impl Site {
    async fn stop(&self) {
        self.jobs.flush_persister().await;
        self.handle.notices.ends_as_asked().await;
        self.handle.notices.stop().await;
    }

    async fn restart(self) -> Site {
        self.stop().await;
        open(self.base, self.store, times(), room_unknown).await
    }

    async fn get(&self) -> Value {
        self.client.get(format!("{}/api/v2/notifications", self.url)).send().await.unwrap().json().await.unwrap()
    }

    async fn put(&self, body: Value) -> (u16, Value) {
        let request = self.client.put(format!("{}/api/v2/notifications", self.url)).header("X-Confirm-Destructive", "yes");
        let r = request.json(&body).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap())
    }

    async fn test(&self, channel: &str) -> (u16, Value) {
        let request = self.client.post(format!("{}/api/v2/notifications/test", self.url));
        let r = request.json(&json!({ "channel": channel })).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap())
    }

    async fn set(&self, body: Value) {
        let (status, body) = self.put(body).await;
        assert_eq!(status, 200, "{body}");
    }

    /// A file that arrived and cannot be read.
    fn fail(&self, name: &str) -> String {
        let job = JobRecord::new(&self.base.watch_dir.join(name).to_string_lossy(), "ProfileA");
        let id = job.id.clone();
        self.jobs.push(job);
        self.fail_again(&id);
        id
    }

    fn fail_again(&self, id: &str) {
        self.jobs.transition(id, JobPhase::Probing, None, |_| {}).unwrap();
        self.jobs
            .transition(id, JobPhase::Failed, Some("Failed".into()), |j| {
                j.error = Some("Probe: moov atom not found".into());
                j.error_category = Some("probe_failure".into());
            })
            .unwrap();
    }

    fn config_text(&self) -> String {
        std::fs::read_to_string(&self.base.config_path).unwrap()
    }
}

fn email(port: u16) -> Value {
    json!({ "enabled": true, "host": "127.0.0.1", "port": port, "security": "none", "user": "nikos",
            "from": "service@example.test", "to": ["nikos@example.test"], "password": PASSWORD })
}

fn webhook(http: &Http) -> Value {
    json!({ "enabled": true, "url": http.url(), "secret": SECRET })
}

async fn until(what: &str, is: impl Fn() -> bool) {
    let start = Instant::now();
    while !is() {
        assert!(start.elapsed() < Duration::from_secs(10), "waited too long for: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Longer than anything that is still under way needs.
async fn a_while() {
    tokio::time::sleep(Duration::from_millis(900)).await;
}

async fn until_last(s: &Site, channel: &str) -> Value {
    for _ in 0..500 {
        let body = s.get().await;
        if let Some(one) = body["last"].as_array().unwrap().iter().find(|l| l["channel"] == channel) {
            return one.clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("nothing about {channel}");
}

// ---------------------------------------------------------------------------
// What is told
// ---------------------------------------------------------------------------

#[tokio::test]
async fn all_is_off_at_the_start() {
    let s = site().await;
    let body = s.get().await;
    assert_eq!(
        body,
        json!({
            "events": { "job_failed": true, "low_space": true, "stopped": true, "job_done": false },
            "low_space_gb": 500, "language": "el", "event_log": false,
            "email": { "enabled": false, "host": "", "port": 587, "security": "starttls", "user": "", "from": "", "to": [], "password_set": false },
            "webhook": { "enabled": false, "host": null, "url_set": false, "secret_set": false },
            "last": [],
        })
    );
    s.fail("off.mov");
    a_while().await;
    let sent: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notice_messages").fetch_one(&*s.base.pool).await.unwrap();
    assert_eq!(sent, 0);
    assert!(!EVENT_LOG.lock().unwrap().iter().any(|t| t.contains("off.mov")));
}

#[tokio::test]
async fn one_failed_file_is_told_once_to_everybody_and_not_again_after_a_restart() {
    let (smtp, http) = (Smtp::new(Mail::Takes), Http::ok());
    let s = site().await;
    s.fail("before.mov");
    a_while().await;
    s.set(json!({ "email": email(smtp.port), "webhook": webhook(&http), "event_log": true })).await;
    s.fail("κακό.mov");
    until("both", || smtp.count() == 1 && http.count() == 1).await;
    assert!(smtp.was_told("EHLO [127.0.0.1]") == 1 && smtp.was_told("AUTH") == 1);
    let mail = smtp.mails.lock().unwrap()[0].clone();
    assert!(mail.contains("Subject: ") && mail.contains("To: nikos@example.test") && mail.contains("@example.test>"), "{mail}");

    let (head, body) = http.got.lock().unwrap()[0].clone();
    assert!(head.starts_with("POST /hook/of-the-station "), "{head}");
    assert!(head.contains(&format!("Bearer {SECRET}")), "{head}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["kind"], "job_failed");
    assert_eq!(body["title"], "Απέτυχε ένα αρχείο");
    assert_eq!(body["message"], "κακό.mov: Το αρχείο δεν ανοίγει");
    assert_eq!(body["items"], json!([{ "name": "κακό.mov", "reason": "Το αρχείο δεν ανοίγει" }]));
    assert!(body["at"].is_string() && body.as_object().unwrap().len() == 5, "{body}");
    let ours = |t: &&String| t.contains("κακό.mov");
    assert_eq!(EVENT_LOG.lock().unwrap().iter().filter(ours).count(), 1);
    until_last(&s, "email").await;
    until_last(&s, "webhook").await;

    let s = s.restart().await;
    a_while().await;
    assert_eq!((smtp.count(), http.count()), (1, 1));
    // The same job once more, by hand, is another failure.
    let id = s.jobs.failed().iter().find(|j| j.input_path.ends_with("κακό.mov")).unwrap().id.clone();
    s.jobs.requeue_for_retry(&id, "Queued").unwrap();
    s.fail_again(&id);
    until("the second", || smtp.count() == 2 && http.count() == 2).await;
}

#[tokio::test]
async fn what_a_person_did_and_what_was_done_already_is_not_told() {
    let http = Http::ok();
    let s = site().await;
    s.set(json!({ "webhook": webhook(&http) })).await;
    let new = |name: &str| {
        let job = JobRecord::new(&s.base.watch_dir.join(name).to_string_lossy(), "ProfileA");
        s.jobs.push(job.clone());
        job.id
    };
    s.jobs.request_cancel(&new("cancelled.mov")).unwrap();
    let running = new("running.mov");
    s.jobs.transition(&running, JobPhase::Probing, None, |_| {}).unwrap();
    s.jobs.request_cancel(&running).unwrap();
    s.jobs.transition(&running, JobPhase::Failed, None, |_| {}).unwrap();
    s.jobs.transition(&new("twice.mov"), JobPhase::Skipped, None, |_| {}).unwrap();
    // `job_done` is off, and is never for a channel.
    s.jobs.tell_published(&new("done.mov"), None);
    a_while().await;
    assert_eq!(http.count(), 0);
    // Published, but the check did not pass.
    s.jobs.tell_published(&new("faulty.mov"), Some("closed_gop_violation"));
    until("the faulty one", || http.count() == 1).await;
    assert!(http.got.lock().unwrap()[0].1.contains("Δεν κόβεται με ακρίβεια καρέ"));
}

#[tokio::test]
async fn many_failures_together_are_one_message() {
    // No time at all is a registry that takes longer to write one down than the
    // collecting lasts: what already waits goes along all the same.
    for together in [times().together, Duration::ZERO] {
        let (smtp, http) = (Smtp::new(Mail::Takes), Http::ok());
        let first = site().await;
        first.stop().await;
        let s = open(first.base, first.store, Times { together, ..patient() }, room_unknown).await;
        s.set(json!({ "language": "en", "email": email(smtp.port), "webhook": webhook(&http) })).await;
        for i in 0..5 {
            s.fail(&format!("clip{i}.mov"));
        }
        until("both", || smtp.count() >= 1 && http.count() >= 1).await;
        a_while().await;
        assert_eq!((smtp.count(), http.count()), (1, 1), "{together:?}");
        let body: Value = serde_json::from_str(&http.got.lock().unwrap()[0].1).unwrap();
        assert_eq!((body["title"].as_str(), body["items"].as_array().unwrap().len()), (Some("5 files failed"), 5));
        assert!(smtp.mails.lock().unwrap()[0].contains("Subject: PlayoutTranscode: 5 files failed\r\n"));
    }
}

#[tokio::test]
async fn a_message_that_waits_at_the_stop_is_sent_once_after_the_start() {
    let (smtp, http) = (Smtp::new(Mail::Takes), Http::ok());
    let s = site().await;
    s.set(json!({ "email": email(smtp.port), "webhook": webhook(&http) })).await;
    // Still being collected.
    s.fail("collected.mov");
    let s = s.restart().await;
    until("both", || smtp.count() == 1 && http.count() == 1).await;
    s.stop().await;

    // Already written, and waiting for its second try.
    let away = Http::new(|n| if n == 1 { "503 Not now".into() } else { "200 OK".into() });
    let slow = Times { retries: [Duration::from_secs(60); 2], ..times() };
    let s = open(s.base, s.store, slow, room_unknown).await;
    s.set(json!({ "email": { "enabled": false }, "webhook": webhook(&away) })).await;
    s.fail("waiting.mov");
    until("the first try", || away.count() == 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(s.get().await["last"].as_array().unwrap().len(), 2, "those of before");
    let s = s.restart().await;
    until("the second try", || away.count() == 2).await;
    let s = s.restart().await;
    a_while().await;
    assert_eq!((smtp.count(), http.count(), away.count()), (1, 1, 2));
    assert_eq!(until_last(&s, "webhook").await["ok"], true);
}

#[tokio::test]
async fn a_receiver_that_never_answers_holds_up_nobody() {
    let (smtp, http) = (Smtp::new(Mail::Silent), Http::new(|_| String::new()));
    let long = Times { email: Duration::from_secs(15), webhook: Duration::from_secs(10), together: Duration::from_millis(50), ..times() };
    let first = site().await;
    first.stop().await;
    let s = open(first.base, first.store, long, room_unknown).await;
    s.set(json!({ "email": email(smtp.port), "webhook": webhook(&http) })).await;
    s.fail("first.mov");
    until("both hang", || smtp.was_told("(connected)") == 1 && http.count() == 1).await;
    // Before the job queue has 500 of its own to write: on a slow disk another
    // write can wait for those longer than SQLite does.
    let start = Instant::now();
    db::meta_set(&s.base.pool, "of_this_test", "x").await.unwrap();
    let writing = start.elapsed();

    // Far more than the queue holds, all at once.
    let start = Instant::now();
    for i in 0..500 {
        s.fail(&format!("more{i}.mov"));
    }
    let failing = start.elapsed();
    // The job queue has 500 of its own to write.
    s.jobs.flush_persister().await;
    let start = Instant::now();
    s.stop().await;
    let stopping = start.elapsed();
    println!("500 failures {failing:?}, one write {writing:?}, stop {stopping:?}");
    assert!(failing < Duration::from_secs(2), "{failing:?}");
    assert!(writing < Duration::from_secs(2), "{writing:?}");
    // 3.5 s when all of it is late. All three are far from the 15 s and 10 s of
    // the receivers, also on a computer that is busy.
    assert!(stopping < Duration::from_secs(4), "{stopping:?}");
    let text = String::from_utf8_lossy(&log().lock().unwrap()).into_owned();
    assert!(text.contains("Too much to tell at once"));
}

#[tokio::test]
async fn a_try_that_failed_is_made_again_and_the_other_channel_does_not_wait() {
    let (smtp, http) = (Smtp::new(Mail::Busy(2)), Http::new(|_| "500 No".into()));
    let s = site().await;
    s.set(json!({ "email": email(smtp.port), "webhook": webhook(&http) })).await;
    s.fail("a.mov");
    until("the third try", || smtp.count() == 1 && http.count() == 3).await;
    let last = until_last(&s, "webhook").await;
    assert_eq!((&last["ok"], &last["error"]), (&json!(false), &json!("rejected")));
    assert_eq!(until_last(&s, "email").await["ok"], true);
    a_while().await;
    assert_eq!((smtp.count(), http.count()), (1, 3), "it gave up");
}

#[tokio::test]
async fn a_refused_login_is_not_tried_again() {
    let smtp = Smtp::new(Mail::RefusesLogin);
    let s = site().await;
    s.set(json!({ "email": email(smtp.port) })).await;
    s.fail("a.mov");
    let last = until_last(&s, "email").await;
    assert_eq!((&last["ok"], &last["error"]), (&json!(false), &json!("login")));
    a_while().await;
    assert_eq!((smtp.was_told("AUTH"), smtp.was_told("MAIL")), (1, 0));
    assert_eq!(s.test("email").await, (200, json!({ "ok": false, "error": "login", "status": 535 })));
}

#[tokio::test]
async fn a_login_that_is_refused_for_now_is_tried_again() {
    let smtp = Smtp::new(Mail::LoginLater(1));
    let s = site().await;
    s.set(json!({ "email": email(smtp.port) })).await;
    s.fail("a.mov");
    until("the mail", || smtp.count() == 1).await;
    assert_eq!(until_last(&s, "email").await["ok"], true);
    let smtp = Smtp::new(Mail::LoginLater(1));
    s.set(json!({ "email": email(smtp.port) })).await;
    assert_eq!(s.test("email").await, (200, json!({ "ok": false, "error": "rejected", "status": 454 })));
}

#[tokio::test]
async fn without_a_secure_connection_no_password_leaves() {
    for how in [Mail::Takes, Mail::BadTls] {
        let smtp = Smtp::new(how);
        let s = site().await;
        let mut to = email(smtp.port);
        to["security"] = json!("starttls");
        s.set(json!({ "email": to })).await;
        assert_eq!(s.test("email").await, (200, json!({ "ok": false, "error": "tls" })));
        to["security"] = json!("tls");
        s.set(json!({ "email": to })).await;
        let (_, body) = s.test("email").await;
        assert!(matches!(body["error"].as_str(), Some("tls" | "timeout")), "{body}");
        assert_eq!((smtp.was_told("AUTH"), smtp.was_told("MAIL"), smtp.count()), (0, 0, 0));
    }
}

/// The limit of lettre begins after the handshake, so this one held the channel
/// and every later test message until a restart.
#[tokio::test]
async fn a_server_that_is_silent_in_the_handshake_does_not_keep_the_channel() {
    let (silent, good) = (Smtp::new(Mail::Silent), Smtp::new(Mail::Takes));
    let s = site().await;
    let mut to = email(silent.port);
    to["security"] = json!("tls");
    s.set(json!({ "email": to })).await;
    for _ in 0..2 {
        assert_eq!(s.test("email").await, (200, json!({ "ok": false, "error": "timeout" })));
    }
    s.fail("silent.mov");
    until("it was given up", || silent.was_told("(connected)") >= 5).await;
    s.set(json!({ "email": email(good.port) })).await;
    s.fail("good.mov");
    until("the next one", || good.count() == 1).await;
}

/// Each answer is in time, and all of them together are not. What was given up
/// is tried again, so it may not go as well; what the server has goes once.
#[tokio::test]
async fn a_slow_server_gets_a_message_once_or_not_at_all() {
    let s = site().await;
    for (at, sent) in [("", 0), ("MAIL", 1)] {
        let smtp = Smtp::new(Mail::Drips(at));
        s.set(json!({ "email": email(smtp.port) })).await;
        let expected = if sent == 1 { json!({ "ok": true }) } else { json!({ "ok": false, "error": "timeout" }) };
        assert_eq!(s.test("email").await, (200, expected), "{at:?}");
        // It is through with the drops, and the thread of the message too.
        until("it said hello", || smtp.was_told("EHLO") == 1).await;
        a_while().await;
        assert_eq!((smtp.was_told("MAIL"), smtp.count()), (sent, sent), "{at:?}");
    }
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let other = Http::ok();
    let to = other.url();
    let http = Http::new(move |_| format!("307 Temporary Redirect\r\nLocation: {to}"));
    let s = site().await;
    s.set(json!({ "webhook": webhook(&http) })).await;
    assert_eq!(s.test("webhook").await, (200, json!({ "ok": false, "error": "rejected", "status": 307 })));
    assert_eq!((http.count(), other.count()), (1, 0));
}

#[tokio::test]
async fn a_name_with_line_breaks_adds_no_header() {
    let (smtp, http) = (Smtp::new(Mail::Takes), Http::ok());
    let s = site().await;
    s.set(json!({ "email": email(smtp.port), "webhook": webhook(&http) })).await;
    let job = JobRecord::new("/in/x\r\nBcc: other@example.test\r\n\r\n.\r\n\"a\".mov", "ProfileA");
    let id = job.id.clone();
    s.jobs.push(job);
    s.fail_again(&id);
    until("both", || smtp.count() == 1 && http.count() == 1).await;
    let mail = smtp.mails.lock().unwrap()[0].clone();
    assert!(!mail.lines().any(|l| l.to_lowercase().starts_with("bcc")), "{mail}");
    assert_eq!(smtp.was_told("RCPT"), 1);
    let body: Value = serde_json::from_str(&http.got.lock().unwrap()[0].1).unwrap();
    let name = body["items"][0]["name"].as_str().unwrap();
    assert!(name.contains("Bcc: other@example.test") && !name.chars().any(char::is_control), "{name:?}");
}

#[tokio::test]
async fn low_space_is_told_once_until_there_is_clearly_more() {
    static FREE_GB: AtomicU64 = AtomicU64::new(600);
    static LOOKS: AtomicU64 = AtomicU64::new(0);
    fn room(_: &Path) -> (bool, Option<Space>) {
        LOOKS.fetch_add(1, Ordering::SeqCst);
        let free_bytes = FREE_GB.load(Ordering::SeqCst) * 1_000_000_000;
        (true, Some(Space { free_bytes, total_bytes: 4_000_000_000_000 }))
    }
    let http = Http::ok();
    let first = site().await;
    first.set(json!({ "webhook": webhook(&http) })).await;
    first.stop().await;
    let s = open(first.base, first.store, patient(), room).await;
    let goes = |gb: u64, want: usize| {
        let http = &http;
        async move {
            FREE_GB.store(gb, Ordering::SeqCst);
            // One may have begun before this. A look begins only when what the last one
            // found is on its way and written down.
            let looks = LOOKS.load(Ordering::SeqCst);
            until("three looks", || LOOKS.load(Ordering::SeqCst) >= looks + 3).await;
            until("what is told", || http.count() >= want).await;
            assert_eq!(http.count(), want, "at {gb} GB");
        }
    };
    goes(600, 0).await;
    goes(480, 1).await;
    goes(520, 1).await;
    goes(470, 1).await;
    s.stop().await;
    let _s = open(s.base, s.store, patient(), room).await;
    goes(470, 1).await;
    goes(560, 1).await;
    goes(499, 2).await;
    // They are told in the order they were found, so nothing else is under way.
    let told: Vec<String> = sqlx::query_scalar("SELECT reason FROM notices ORDER BY at").fetch_all(&*_s.base.pool).await.unwrap();
    assert_eq!(told, ["low_space:480:500", "low_space:499:500"]);
    // One that is turned on later has not heard of it.
    let smtp = Smtp::new(Mail::Takes);
    _s.set(json!({ "email": email(smtp.port) })).await;
    until("the mail", || smtp.count() == 1).await;
    // To the other one too, and written down: a stop before that means that it is sent again.
    goes(499, 3).await;
    while sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM notice_messages WHERE state = 'waiting'").fetch_one(&*_s.base.pool).await.unwrap() > 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let _s = {
        _s.stop().await;
        open(_s.base, _s.store, patient(), room).await
    };
    goes(499, 3).await;
    a_while().await;
    assert_eq!((smtp.count(), http.count()), (1, 3), "not again after a restart");
    let body: Value = serde_json::from_str(&http.got.lock().unwrap()[0].1).unwrap();
    assert_eq!(body["kind"], "low_space");
    assert_eq!(body["message"], "Μένουν 480 GB στον δίσκο του φακέλου προγράμματος. Το όριο είναι 500 GB.");
}

#[tokio::test]
async fn a_folder_that_stays_away_is_told_once_without_its_path() {
    static THERE: AtomicBool = AtomicBool::new(true);
    fn room(_: &Path) -> (bool, Option<Space>) {
        (THERE.load(Ordering::SeqCst), None)
    }
    let http = Http::ok();
    let first = site().await;
    first.set(json!({ "webhook": webhook(&http) })).await;
    first.stop().await;
    let s = open(first.base, first.store, times(), room).await;
    THERE.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(150)).await;
    THERE.store(true, Ordering::SeqCst);
    a_while().await;
    assert_eq!(http.count(), 0, "it was away for a moment");
    THERE.store(false, Ordering::SeqCst);
    until("the folder", || http.count() == 1).await;
    a_while().await;
    assert_eq!(http.count(), 1);
    let body = http.got.lock().unwrap()[0].1.clone();
    assert!(body.contains("\"kind\":\"stopped\"") && body.contains("Δεν απαντά ένας φάκελος"), "{body}");
    assert!(!body.contains("target") && !body.contains(&*s.base.root.file_name().unwrap().to_string_lossy()), "{body}");
}

#[tokio::test]
async fn a_run_nobody_ended_is_told_at_the_next_start_and_a_stop_is_not() {
    let http = Http::ok();
    let s = site().await;
    s.set(json!({ "webhook": webhook(&http) })).await;
    let s = s.restart().await;
    playout_transcode::service_handle::stop_processing(&s.handle);
    a_while().await;
    assert_eq!(http.count(), 0, "asked for, all of it");
    // As after a power cut: nobody recorded an end.
    s.handle.notices.stop().await;
    let s = open(s.base, s.store, times(), room_unknown).await;
    until("the message", || http.count() == 1).await;
    let _s = s.restart().await;
    a_while().await;
    assert_eq!(http.count(), 1);
    assert!(http.got.lock().unwrap()[0].1.contains("Η υπηρεσία είχε κλείσει απότομα"));
}

#[tokio::test]
async fn a_service_that_keeps_falling_down_tells_it_and_once() {
    let http = Http::ok();
    let mut s = site().await;
    s.set(json!({ "webhook": webhook(&http) })).await;
    // Each run is shorter than the time in which messages are collected.
    let short = Times { together: Duration::from_millis(1500), ..times() };
    for _ in 0..8 {
        s.handle.notices.stop().await;
        s = open(s.base, s.store, short.clone(), room_unknown).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    assert_eq!(http.count(), 1);
    assert_eq!(http.got.lock().unwrap()[0].1.matches("απότομα").count(), 1);
}

#[tokio::test]
async fn an_end_that_the_registry_could_not_take_at_once_holds_up_nothing_and_is_written_later() {
    let http = Http::ok();
    let s = site().await;
    s.set(json!({ "webhook": webhook(&http) })).await;
    let mut other = s.base.pool.acquire().await.unwrap();
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *other).await.unwrap();
    let start = Instant::now();
    s.handle.notices.ends_as_asked().await;
    assert!(start.elapsed() < Duration::from_millis(1500), "{:?}", start.elapsed());
    sqlx::query("COMMIT").execute(&mut *other).await.unwrap();
    drop(other);
    s.handle.notices.stop().await;
    let _s = open(s.base, s.store, times(), room_unknown).await;
    a_while().await;
    assert_eq!(http.count(), 0);
}

// ---------------------------------------------------------------------------
// The settings and the secrets
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_secrets_are_nowhere() {
    let (smtp, http) = (Smtp::new(Mail::Takes), Http::ok());
    let s = site().await;
    let mut answers = Vec::new();
    let (status, body) = s.put(json!({ "email": email(smtp.port), "webhook": webhook(&http) })).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["email"]["password_set"], true);
    assert_eq!(body["webhook"], json!({ "enabled": true, "host": "127.0.0.1", "url_set": true, "secret_set": true }));
    answers.push(body);
    answers.push(s.get().await);
    answers.push(s.test("email").await.1);
    answers.push(s.test("webhook").await.1);
    assert_eq!((&answers[2], &answers[3]), (&json!({ "ok": true }), &json!({ "ok": true })));
    // Refusals do not quote what was sent.
    answers.push(s.put(json!({ "email": { "password": [PASSWORD] }, "webhook": { "url": format!("ftp://{SECRET}") } })).await.1);
    s.fail("a.mov");
    until("both", || smtp.count() == 2 && http.count() == 2).await;
    s.set(json!({ "webhook": { "enabled": false, "url": "" } })).await;
    s.stop().await;

    let mut places = vec![("config.toml", s.config_text().into_bytes())];
    places.push(("answers", serde_json::to_vec(&answers).unwrap()));
    places.push(("log and audit", log().lock().unwrap().clone()));
    for entry in std::fs::read_dir(s.base.root.join("data")).unwrap().flatten().filter(|e| e.path().is_file()) {
        places.push(("registry", std::fs::read(entry.path()).unwrap()));
    }
    assert!(places.len() >= 4);
    for (place, bytes) in &places {
        let text = String::from_utf8_lossy(bytes);
        for secret in [PASSWORD, SECRET, "of-the-station"] {
            assert!(!text.contains(secret), "{secret} is in {place}");
        }
    }
    let log = String::from_utf8_lossy(&places[2].1).into_owned();
    let audit = |what: &str| log.lines().any(|l| l.contains("/api/v2/notifications") && l.contains(what));
    assert!(audit("email.host") && audit("email.password webhook.url webhook.secret"), "the names are there");
    assert!(!log.lines().any(|l| l.contains("/api/v2/notifications") && l.contains("nikos")));
}

#[tokio::test]
async fn another_server_never_gets_the_old_password() {
    let (old, new) = (Smtp::new(Mail::Takes), Smtp::new(Mail::Takes));
    let s = site().await;
    s.set(json!({ "email": email(old.port) })).await;
    // Something else changes: it stays.
    s.set(json!({ "email": { "to": ["a@example.test", "b@example.test"] } })).await;
    assert_eq!(s.get().await["email"]["password_set"], true);

    for change in [json!({ "port": new.port }), json!({ "host": "localhost" }), json!({ "user": "maria" })] {
        s.set(json!({ "email": email(old.port) })).await;
        let (status, body) = s.put(json!({ "email": change })).await;
        assert_eq!((status, &body["email"]["password_set"]), (200, &json!(false)));
        assert!(s.store.kept.lock().unwrap().is_empty());
        assert_eq!(s.test("email").await.1, json!({ "ok": false, "error": "not_set_up" }));
        // Not even when the old address comes back.
        let (_, body) = s.put(json!({ "email": { "host": "127.0.0.1", "port": old.port, "user": "nikos" } })).await;
        assert_eq!(body["email"]["password_set"], false);
    }

    // Edited by hand, while the service was off.
    s.set(json!({ "email": email(old.port) })).await;
    s.stop().await;
    let text = s.config_text();
    let edited = text.replace(&format!("port = {}", old.port), &format!("port = {}", new.port));
    assert_ne!(text, edited);
    std::fs::write(&s.base.config_path, edited).unwrap();
    let s = open(s.base, s.store, times(), room_unknown).await;
    assert_eq!(s.get().await["email"]["password_set"], false);
    s.fail("a.mov");
    assert_eq!(until_last(&s, "email").await["error"], "not_set_up");
    assert!(new.lines.lock().unwrap().is_empty() && old.lines.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_secret_of_the_webhook_goes_with_its_address() {
    let (old, new) = (Http::ok(), Http::ok());
    let s = site().await;
    s.set(json!({ "webhook": webhook(&old) })).await;
    let (_, body) = s.put(json!({ "webhook": { "url": new.url() } })).await;
    assert_eq!(body["webhook"], json!({ "enabled": true, "host": "127.0.0.1", "url_set": true, "secret_set": false }));
    assert_eq!(s.test("webhook").await.1, json!({ "ok": true }));
    assert!(!new.got.lock().unwrap()[0].0.to_lowercase().contains("authorization"));

    let required = json!({ "error": "invalid", "errors": [{ "key": "webhook.url", "code": "required" }] });
    assert_eq!(s.put(json!({ "webhook": { "url": "" } })).await, (422, required));
    assert_eq!(s.get().await["webhook"]["url_set"], true);
    let (_, body) = s.put(json!({ "webhook": { "enabled": false, "url": "" } })).await;
    assert_eq!(body["webhook"], json!({ "enabled": false, "host": null, "url_set": false, "secret_set": false }));
    assert_eq!(s.test("webhook").await.1, json!({ "ok": false, "error": "not_set_up" }));
}

#[tokio::test]
async fn all_that_is_wrong_is_listed_and_nothing_is_changed() {
    let s = site().await;
    let text = s.config_text();
    let codes = |body: &Value| -> Vec<String> {
        let one = |e: &Value| format!("{} {}", e["key"].as_str().unwrap(), e["code"].as_str().unwrap());
        body["errors"].as_array().unwrap().iter().map(one).collect()
    };
    let (status, body) = s.put(json!({ "email": { "enabled": true }, "webhook": { "enabled": true } })).await;
    assert_eq!((status, &body["error"]), (422, &json!("invalid")));
    assert_eq!(codes(&body), ["email.host required", "email.from required", "email.to required", "webhook.url required"]);

    let many: Vec<String> = (0..21).map(|i| format!("a{i}@example.test")).collect();
    let cases = [
        (json!({ "email": { "from": "nobody", "host": "a b", "to": ["a@example.test", "b"] } }), "email.host bad_address,email.from bad_address,email.to bad_address"),
        (json!({ "email": { "to": many } }), "email.to bad_value"),
        (json!({ "email": { "port": 0, "security": "ssl" }, "language": "de", "low_space_gb": -1 }), "low_space_gb bad_value,language bad_value,email.port bad_value,email.security bad_value"),
        (json!({ "events": 5, "event_log": "yes" }), "event_log bad_value,events bad_value"),
        (json!({ "email": { "host": "mail.example.test", "user": "n", "password": "p", "security": "none" } }), "email.security needs_security"),
        (json!({ "email": { "host": "mail.example.test", "password": "p" } }), "email.user required"),
        (json!({ "webhook": { "url": "http://hooks.example.test/x", "secret": "s" } }), "webhook.url needs_security"),
        (json!({ "webhook": { "url": "https://a:b@hooks.example.test/x" } }), "webhook.url bad_address"),
        (json!({ "webhook": { "url": "file:///c:/x" } }), "webhook.url bad_address"),
        (json!({ "webhook": { "secret": "s" } }), "webhook.url required"),
        (json!({ "webhook": { "url": "https://hooks.example.test/x", "secret": "a\r\nb" } }), "webhook.secret bad_value"),
        (json!({ "webhook": { "url": format!("https://hooks.example.test/{}", "x".repeat(2600)) } }), "webhook.url bad_value"),
    ];
    for (sent, want) in cases {
        let (status, body) = s.put(sent.clone()).await;
        let (mut got, mut want): (Vec<_>, Vec<_>) = (codes(&body), want.split(',').collect());
        got.sort();
        want.sort();
        assert_eq!((status, got), (422, want.into_iter().map(String::from).collect()), "{sent}");
    }
    assert_eq!(s.config_text(), text);
    assert!(s.store.kept.lock().unwrap().is_empty());

    // Without the confirmation, and to a channel that is none.
    let bare = s.client.put(format!("{}/api/v2/notifications", s.url)).json(&json!({})).send().await.unwrap();
    assert_eq!(bare.status(), 428);
    assert_eq!(s.test("pigeon").await.0, 422);
}

#[tokio::test]
async fn a_store_that_refuses_changes_nothing() {
    let (smtp, http) = (Smtp::new(Mail::Takes), Http::ok());
    let s = site().await;
    s.set(json!({ "webhook": webhook(&http) })).await;
    let (text, before) = (s.config_text(), s.get().await);
    s.store.refuses.store(true, Ordering::SeqCst);
    assert_eq!(s.put(json!({ "low_space_gb": 9, "email": email(smtp.port) })).await, (500, json!({ "error": "credential_store" })));
    assert_eq!((s.config_text(), s.get().await), (text, before));
    // Without a new secret nothing has to be kept.
    s.set(json!({ "low_space_gb": 9 })).await;
}

#[tokio::test]
async fn the_rest_of_the_file_stays_as_it_was() {
    let texts = [
        "",
        "# mine\r\n[notifications]\r\nlow_space_gb = 300 # GB\r\nmine = 'x'\r\n\r\n[notifications.email]\r\nport = 25 # old\r\n\r\n[future]\r\nx = 1\r\n",
        "[notifications]\nemail.port = 25 # dotted\n",
        "[notifications]\nemail = { port = 25 } # inline\n",
        "[notifications.events]\njob_done = true\n\n# about the next\n[logging]\nlevel = 'warn'\n",
    ];
    for text in texts {
        let s = site_with(text).await;
        let head = s.config_text().replace(text, "");
        s.set(json!({ "low_space_gb": 77, "email": { "port": 2525, "to": ["a@example.test"] } })).await;
        let new = s.config_text();
        assert!(new.starts_with(&head), "{new}");
        for comment in text.lines().filter_map(|l| Some(&l[l.find('#')?..])) {
            assert!(new.contains(comment), "{comment} in {new}");
        }
        let (old, mut now): (toml::Table, toml::Table) = (toml::from_str(&(head + text)).unwrap(), toml::from_str(&new).unwrap());
        let section = now.remove("notifications").unwrap();
        assert_eq!(section["low_space_gb"].as_integer(), Some(77));
        assert_eq!(section["email"]["port"].as_integer(), Some(2525));
        assert_eq!(section.get("mine"), old.get("notifications").and_then(|n| n.get("mine")));
        let mut old = old;
        old.remove("notifications");
        assert_eq!(now, old);
        let read = AppConfig::load(s.base.config_path.to_str()).unwrap().0.notifications;
        assert!(!read.broken && read.settings.email.port == 2525);
    }
}

#[tokio::test]
async fn a_broken_section_switches_only_itself_off() {
    let http = Http::ok();
    let texts = [
        "[notifications]\nlow_space_gb = 'much'\n",
        "[notifications]\nlanguage = \n",
        "[notifications.email]\nenabled = true\n",
        "[notifications.email]\nto = [\"a@example.test\",\n",
        "[notifications.webhook\nenabled = true\n",
        "[notifications]\nevent_log = true\n[notifications]\nevent_log = true\n",
    ];
    for text in texts {
        // A webhook that would work, if it were read.
        let text = format!("{text}\n# about the log\n[logging]\nlevel = 'warn' # mine\n");
        let s = site_with(&text).await;
        s.store.write("webhook", json!({ "url": http.url(), "secret": "" }).to_string().as_bytes()).unwrap();
        let body = s.get().await;
        assert_eq!(body["broken"], true, "{text}");
        s.fail("a.mov");
        a_while().await;
        assert_eq!(http.count(), 0, "{text}");

        // The other settings can be saved, and leave it alone.
        let r = s.client.put(format!("{}/api/config", s.url)).header("X-Confirm-Destructive", "yes");
        let r = r.json(&json!({ "encoding": { "preset": "slow" }, "logging": { "retain_days": 3 } })).send().await.unwrap();
        assert_eq!(r.status(), 200, "{text}");
        let now = s.config_text();
        assert!(now.contains(text.split("\n\n").next().unwrap()), "{now}");
        assert!(now.contains("retain_days = 3") && now.contains("level = 'warn' # mine"), "{now}");
        assert_eq!(s.get().await["broken"], true);

        // And saving these puts it right.
        s.set(json!({ "low_space_gb": 77, "email": { "enabled": false } })).await;
        let (config, _) = AppConfig::load(s.base.config_path.to_str()).unwrap();
        assert!(!config.notifications.broken && config.notifications.settings.low_space_gb == 77);
        assert_eq!((config.encoding.preset.as_str(), config.logging.retain_days, config.logging.level.as_str()), ("slow", 3, "warn"));
        assert!(s.config_text().contains("# about the log\n[logging]"));
        assert!(s.get().await.get("broken").is_none());
    }
}

#[tokio::test]
async fn what_was_edited_by_hand_meanwhile_stays() {
    let smtp = Smtp::new(Mail::Takes);
    let s = site_with("[notifications]\nlow_space_gb = 300\n").await;
    s.set(json!({ "email": email(smtp.port) })).await;
    let edited = s.config_text().replace("low_space_gb = 300", "low_space_gb = 200").replace(&format!("port = {}", smtp.port), "port = 1");
    std::fs::write(&s.base.config_path, edited).unwrap();
    // `PUT /api/config` has nothing to do with it.
    let r = s.client.put(format!("{}/api/config", s.url)).header("X-Confirm-Destructive", "yes");
    assert_eq!(r.json(&json!({ "encoding": { "preset": "slow" } })).send().await.unwrap().status(), 200);
    assert!(s.config_text().contains("port = 1\n") && s.config_text().contains("low_space_gb = 200"));

    let (status, body) = s.put(json!({ "event_log": true })).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!((&body["low_space_gb"], &body["event_log"]), (&json!(200), &json!(true)));
    assert_eq!((&body["email"]["port"], &body["email"]["password_set"]), (&json!(1), &json!(false)), "it was for the other one");
    assert!(s.store.kept.lock().unwrap().is_empty());
}

#[tokio::test]
async fn two_changes_at_once_both_survive() {
    let s = site().await;
    let config = s.client.put(format!("{}/api/config", s.url)).header("X-Confirm-Destructive", "yes");
    let config = config.json(&json!({ "encoding": { "preset": "slow" } })).send();
    let (a, b, c) = tokio::join!(s.put(json!({ "low_space_gb": 5 })), s.put(json!({ "language": "en" })), config);
    assert_eq!((a.0, b.0, c.unwrap().status().as_u16()), (200, 200, 200));
    let body = s.get().await;
    assert_eq!((&body["low_space_gb"], &body["language"]), (&json!(5), &json!("en")));
    let (file, _) = AppConfig::load(s.base.config_path.to_str()).unwrap();
    assert_eq!((file.notifications.settings.low_space_gb, file.encoding.preset.as_str()), (5, "slow"));
}

#[tokio::test]
async fn one_test_message_at_a_time() {
    let http = Http::new(|_| String::new());
    let first = site().await;
    first.stop().await;
    let s = open(first.base, first.store, Times { test: Duration::from_secs(5), ..times() }, room_unknown).await;
    let mut hook = webhook(&http);
    hook["enabled"] = json!(false);
    s.set(json!({ "webhook": hook })).await;
    let busy = json!({ "ok": false, "error": "busy" });
    let (first, second) = tokio::join!(s.test("webhook"), async {
        until("the first one", || http.count() == 1).await;
        s.test("webhook").await
    });
    assert_eq!(first, (200, json!({ "ok": false, "error": "timeout" })));
    assert_eq!(second, (429, busy.clone()));
    assert_eq!(s.test("webhook").await, (429, busy), "too soon");
    assert_eq!(until_last(&s, "webhook").await["error"], "timeout");
}

// ---------------------------------------------------------------------------
// The page
// ---------------------------------------------------------------------------

/// What comes on the stream within `limit`.
async fn events(s: &Site, query: &str, limit: Duration, then: impl FnOnce()) -> Vec<(String, String)> {
    let mut r = s.client.get(format!("{}/api/events{query}", s.url)).send().await.unwrap();
    assert_eq!(r.status(), 200);
    then();
    let (mut text, until) = (String::new(), tokio::time::Instant::now() + limit);
    while let Ok(Ok(Some(chunk))) = tokio::time::timeout_at(until, r.chunk()).await {
        text.push_str(&String::from_utf8_lossy(&chunk));
    }
    let field = |frame: &str, name: &str| frame.lines().find_map(|l| Some(l.strip_prefix(name)?.trim().to_string()));
    text.split("\n\n").filter_map(|f| Some((field(f, "event:")?, field(f, "data:").unwrap_or_default()))).collect()
}

#[tokio::test]
async fn a_page_nobody_looks_at_gets_the_notices_alone() {
    let s = site().await;
    let second = Duration::from_secs(1);
    let got = events(&s, "?only=notice", second, || drop(s.fail("a.mov"))).await;
    assert_eq!(got.len(), 1, "{got:?}");
    let notice: Value = serde_json::from_str(&got[0].1).unwrap();
    assert_eq!((got[0].0.as_str(), notice["kind"].as_str()), ("notice", Some("job_failed")));
    assert_eq!((&notice["title"], &notice["message"]), (&json!("Απέτυχε ένα αρχείο"), &json!("a.mov: Το αρχείο δεν ανοίγει")));
    assert!(notice["id"].is_i64());

    let all = events(&s, "?only=other", second, || drop(s.fail("b.mov"))).await;
    assert_eq!(all[0].0, "connected");
    assert!(all.iter().any(|e| e.0 == "job_update") && all.iter().any(|e| e.0 == "notice"));

    s.set(json!({ "events": { "job_failed": false, "job_done": true } })).await;
    s.fail("c.mov");
    let job = JobRecord::new("/in/d.mov", "ProfileA");
    s.jobs.push(job.clone());
    let done = events(&s, "?only=notice", second, || s.jobs.tell_published(&job.id, None)).await;
    assert_eq!(done.len(), 1, "{done:?}");
    assert!(done[0].1.contains("job_done") && done[0].1.contains("d.mov"), "{done:?}");
}

#[tokio::test]
async fn nothing_without_the_token() {
    let token = "test-token-abcdefghijklmnopqrstuvwxyz0123456789";
    let s = site_with(&format!("[server]\napi_token = '{token}'\n")).await;
    assert_eq!(s.get().await["low_space_gb"], 500);
    let bare = reqwest::Client::builder().no_proxy().build().unwrap();
    let at = |path: &str| format!("{}{path}", s.url);
    let confirmed = |r: reqwest::RequestBuilder| r.header("X-Confirm-Destructive", "yes").json(&json!({}));
    for r in [
        bare.get(at("/api/v2/notifications")),
        confirmed(bare.put(at("/api/v2/notifications"))),
        confirmed(bare.post(at("/api/v2/notifications/test"))),
        bare.get(at("/api/events?only=notice")),
    ] {
        assert_eq!(r.send().await.unwrap().status(), 401);
    }
    // And no other page can do it.
    let foreign = confirmed(s.client.put(at("/api/v2/notifications"))).header("Origin", "http://elsewhere.example.test");
    assert_eq!(foreign.send().await.unwrap().status(), 403);
}

/// The real program: it starts with a file that is no TOML in this section, and
/// knows at the next start that nobody ended it.
#[test]
fn the_service_starts_with_a_broken_section_and_knows_that_it_was_killed() {
    let dir = std::env::temp_dir().join(format!("pt-notify-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("watch")).unwrap();
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let file = dir.join("station.toml");
    let run = |notifications: &str| {
        let text = format!(
            "initialized = false\n[server]\nweb_port = {port}\n[paths]\nwatch_folder = '{0}/watch'\ntarget_folder = '{0}/target'\n{notifications}",
            dir.display()
        );
        std::fs::write(&file, text).unwrap();
        let mut service = std::process::Command::new(env!("CARGO_BIN_EXE_PlayoutTranscode"));
        service.arg("--data-dir").arg(dir.join("data")).arg("run").arg("--config").arg(&file).env_remove("RUST_LOG");
        let mut service = service.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
        let client = reqwest::blocking::Client::builder().no_proxy().build().unwrap();
        let start = Instant::now();
        let body: Value = loop {
            let answer = client.get(format!("http://127.0.0.1:{port}/api/v2/notifications")).send();
            if let Ok(r) = answer {
                break serde_json::from_str(&r.text().unwrap()).unwrap();
            }
            assert!(start.elapsed() < Duration::from_secs(30), "it does not start");
            std::thread::sleep(Duration::from_millis(100));
        };
        // Time for the row about the last run.
        std::thread::sleep(Duration::from_millis(1500));
        service.kill().unwrap();
        service.wait().unwrap();
        body
    };
    assert_eq!(run("[notifications]\nlanguage = \n")["broken"], true);
    assert!(run("").get("broken").is_none());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let told: Vec<(String, String)> = runtime.block_on(async {
        let pool = db::init_pool(&dir.join("data").join("media_assets.db")).await.unwrap();
        let rows = sqlx::query_as("SELECT kind, reason FROM notices").fetch_all(&pool).await.unwrap();
        pool.close().await;
        rows
    });
    assert_eq!(told, [("stopped".to_string(), "unclean".to_string())]);
    let _ = std::fs::remove_dir_all(&dir);
}
