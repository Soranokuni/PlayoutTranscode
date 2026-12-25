//! `GET /api/v2/jobs/{id}/film`, end to end. FFmpeg is a stand-in that counts
//! its runs, except in the two tests at the end.

mod common;

use common::{deps_for, spawn_test_server, spawn_test_server_with, TestServer, TestServerOptions};
use playout_transcode::air_guard::HostHint;
use playout_transcode::child;
use playout_transcode::config::{AppConfig, PerformanceProfile, Switch};
use playout_transcode::film::Order;
use playout_transcode::jobs::{JobPhase, JobRecord};
use playout_transcode::service_handle::stop_processing;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TOKEN: &str = "test-token-abcdefghijklmnopqrstuvwxyz0123456789";
const JPEG: &[u8] = b"\xff\xd8 ten pictures";
const LONG: Duration = Duration::from_secs(20);

async fn server(config: impl FnOnce(&mut AppConfig) + 'static) -> TestServer {
    spawn_test_server_with(TestServerOptions { config: Box::new(config), ..Default::default() }).await
}

/// A job as it is when its probe is done.
fn running(s: &TestServer, path: &str, duration_ms: i64) -> String {
    let id = waiting(s, path);
    s.jobs.transition(&id, JobPhase::Probing, None, |_| {}).unwrap();
    s.jobs.transition(&id, JobPhase::Planned, None, |j| j.duration_ms = duration_ms).unwrap();
    id
}

fn waiting(s: &TestServer, path: &str) -> String {
    let job = JobRecord::new(path, "ProfileA");
    let id = job.id.clone();
    s.jobs.push(job);
    id
}

fn route(id: &str) -> String {
    format!("/api/v2/jobs/{id}/film")
}

/// The stand-in: works until it is let go, or told to stop as FFmpeg would be.
#[derive(Clone, Default)]
struct Maker {
    runs: Arc<AtomicUsize>,
    stopped: Arc<AtomicUsize>,
    go: Arc<AtomicBool>,
    fails: Arc<AtomicBool>,
    orders: Arc<std::sync::Mutex<Vec<Order>>>,
}

impl Maker {
    fn on(s: &TestServer, time: Duration) -> Self {
        let maker = Self::default();
        let m = maker.clone();
        s.service_handle.films.make_with(time, move |order| {
            m.orders.lock().unwrap().push(order.clone());
            m.runs.fetch_add(1, Ordering::SeqCst);
            while !m.go.load(Ordering::SeqCst) {
                if child::interrupted() {
                    m.stopped.fetch_add(1, Ordering::SeqCst);
                    return Err("interrupted".into());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            if m.fails.load(Ordering::SeqCst) { Err("no media".into()) } else { Ok(JPEG.to_vec()) }
        });
        maker
    }

    /// One that is done at once.
    fn quick(s: &TestServer) -> Self {
        let maker = Self::on(s, LONG);
        maker.let_go();
        maker
    }

    fn let_go(&self) {
        self.go.store(true, Ordering::SeqCst);
    }

    fn runs(&self) -> usize {
        self.runs.load(Ordering::SeqCst)
    }

    fn stopped(&self) -> usize {
        self.stopped.load(Ordering::SeqCst)
    }
}

async fn until(what: &str, is: impl Fn() -> bool) {
    let started = Instant::now();
    while !is() {
        assert!(started.elapsed() < Duration::from_secs(10), "not in time: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn assert_none(r: reqwest::Response) {
    assert_eq!(r.status(), 404);
    assert_eq!(r.json::<serde_json::Value>().await.unwrap(), serde_json::json!({ "error": "no_film" }));
}

/// Asks in the background, as a page does while it goes on.
fn ask(s: &TestServer, id: &str) -> tokio::task::JoinHandle<reqwest::Response> {
    let request = s.client().get(s.url(&route(id)));
    tokio::spawn(async move { request.send().await.unwrap() })
}

fn hint(s: &TestServer, on_air: bool) {
    s.service_handle.air_guard.hint(HostHint { on_air, headroom: None }, true);
}

#[tokio::test]
async fn two_at_once_get_the_same_film_from_one_run() {
    let s = spawn_test_server().await;
    let maker = Maker::on(&s, LONG);
    let id = running(&s, "D:/w/a.mxf", 60_000);
    let (a, b) = (ask(&s, &id), ask(&s, &id));
    until("the run", || maker.runs() == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    maker.let_go();
    for r in [a.await.unwrap(), b.await.unwrap(), s.get(&route(&id)).await] {
        assert_eq!(r.status(), 200);
        let head = |name: &str| r.headers()[name].to_str().unwrap().to_string();
        assert_eq!(head("content-type"), "image/bmp");
        assert_eq!(head("cache-control"), "private, no-store");
        assert_eq!(head("x-content-type-options"), "nosniff");
        assert_eq!(&r.bytes().await.unwrap()[..], JPEG);
    }
    assert_eq!(maker.runs(), 1);
    // Another attempt has the same source.
    s.jobs.transition(&id, JobPhase::Encoding, None, |j| j.attempt = 2).unwrap();
    assert_eq!(s.get(&route(&id)).await.status(), 200);
    assert_eq!(maker.runs(), 1);
}

#[tokio::test]
async fn a_failure_is_remembered_for_the_attempt() {
    let s = spawn_test_server().await;
    let maker = Maker::quick(&s);
    maker.fails.store(true, Ordering::SeqCst);
    let id = running(&s, "D:/w/a.mxf", 60_000);
    for _ in 0..3 {
        assert_none(s.get(&route(&id)).await).await;
    }
    assert_eq!(maker.runs(), 1);
    maker.fails.store(false, Ordering::SeqCst);
    s.jobs.transition(&id, JobPhase::Encoding, None, |j| j.attempt = 2).unwrap();
    assert_eq!(s.get(&route(&id)).await.status(), 200);
    assert_eq!(maker.runs(), 2);
}

#[tokio::test]
async fn only_a_job_that_is_processed_has_one() {
    let s = spawn_test_server().await;
    let maker = Maker::quick(&s);
    let waits = waiting(&s, "D:/w/a.mxf");
    let failed = running(&s, "D:/w/b.mxf", 60_000);
    s.jobs.transition(&failed, JobPhase::Failed, None, |_| {}).unwrap();
    let cancelling = running(&s, "D:/w/c.mxf", 60_000);
    s.jobs.request_cancel(&cancelling).unwrap();
    let unknown = uuid::Uuid::new_v4().to_string();
    for id in [waits.as_str(), &failed, &cancelling, &unknown, "no-id", "..%2F..%2Fa"] {
        assert_none(s.get(&route(id)).await).await;
    }
    assert_eq!(maker.runs(), 0);
}

#[tokio::test]
async fn a_duration_that_is_not_known_yet_is_no_failure() {
    let s = spawn_test_server().await;
    let maker = Maker::quick(&s);
    let id = running(&s, "D:/w/a.mxf", 0);
    assert_none(s.get(&route(&id)).await).await;
    s.jobs.update(&id, |j| j.duration_ms = 1_999);
    assert_none(s.get(&route(&id)).await).await;
    assert_eq!(maker.runs(), 0);
    s.jobs.update(&id, |j| j.duration_ms = 2_000);
    assert_eq!(s.get(&route(&id)).await.status(), 200);
}

#[tokio::test]
async fn none_is_made_on_air_or_when_the_settings_say_so() {
    let s = spawn_test_server().await;
    let maker = Maker::quick(&s);
    let id = running(&s, "D:/w/a.mxf", 60_000);
    // On air in the last run of the service, and not heard since: still guarded.
    s.service_handle.air_guard.restore(r#"{"on_air":true,"headroom":"ok"}"#);
    assert_eq!(s.service_handle.air_guard.status()["heard"], false);
    assert_none(s.get(&route(&id)).await).await;
    hint(&s, true);
    assert_none(s.get(&route(&id)).await).await;
    assert_eq!(maker.runs(), 0);
    // It was not a try.
    hint(&s, false);
    assert_eq!(s.get(&route(&id)).await.status(), 200);

    let light = server(|c| c.performance.profile = PerformanceProfile::Light).await;
    let off = server(|c| c.performance.previews = Switch::Off).await;
    for s in [light, off] {
        let maker = Maker::quick(&s);
        let id = running(&s, "D:/w/a.mxf", 60_000);
        assert_none(s.get(&route(&id)).await).await;
        assert_eq!(maker.runs(), 0);
    }
}

#[tokio::test]
async fn going_on_air_stops_it_and_is_not_remembered() {
    let s = spawn_test_server().await;
    let maker = Maker::on(&s, LONG);
    let id = running(&s, "D:/w/a.mxf", 60_000);
    let asked = ask(&s, &id);
    until("the run", || maker.runs() == 1).await;
    hint(&s, true);
    until("the end of the run", || maker.stopped() == 1).await;
    assert_none(asked.await.unwrap()).await;
    hint(&s, false);
    maker.let_go();
    assert_eq!(s.get(&route(&id)).await.status(), 200);
    assert_eq!(maker.runs(), 2);
}

#[tokio::test]
async fn the_end_of_the_job_drops_the_film_and_stops_one_that_is_made() {
    let s = spawn_test_server().await;
    let films = &s.service_handle.films;
    let maker = Maker::quick(&s);
    let id = running(&s, "D:/w/a.mxf", 60_000);
    assert_eq!(s.get(&route(&id)).await.status(), 200);
    assert_eq!(films.held(), 1);
    s.jobs.transition(&id, JobPhase::Failed, None, |_| {}).unwrap();
    assert_none(s.get(&route(&id)).await).await;
    until("it is dropped", || films.held() == 0).await;

    // Retried by hand it is attempt 1 again, and another run.
    s.jobs.requeue_for_retry(&id, "Queued").unwrap();
    assert_none(s.get(&route(&id)).await).await;
    maker.go.store(false, Ordering::SeqCst);
    s.jobs.transition(&id, JobPhase::Probing, None, |_| {}).unwrap();
    let asked = ask(&s, &id);
    until("the second run", || maker.runs() == 2).await;
    s.jobs.request_cancel(&id).unwrap();
    assert_none(asked.await.unwrap()).await;
    assert_eq!((maker.stopped(), films.held()), (1, 0));

    // The end of the ingest, before the job hears of it. The service ends so too.
    let id = running(&s, "D:/w/b.mxf", 60_000);
    let asked = ask(&s, &id);
    until("the third run", || maker.runs() == 3).await;
    stop_processing(&s.service_handle);
    assert_none(asked.await.unwrap()).await;
    assert_eq!((maker.stopped(), films.held()), (2, 0));
}

#[tokio::test]
async fn one_that_takes_too_long_is_stopped_and_not_tried_again() {
    let s = spawn_test_server().await;
    let maker = Maker::on(&s, Duration::from_millis(400));
    let id = running(&s, "D:/w/a.mxf", 60_000);
    let started = Instant::now();
    assert_none(s.get(&route(&id)).await).await;
    assert!(started.elapsed() >= Duration::from_millis(400));
    assert_eq!(maker.stopped(), 1);
    maker.let_go();
    assert_none(s.get(&route(&id)).await).await;
    assert_eq!(maker.runs(), 1);
}

/// As with a child on a share that hangs, which cannot be killed.
#[tokio::test]
async fn one_that_hangs_holds_up_no_request_and_lets_no_other_begin() {
    let s = spawn_test_server().await;
    let (runs, go) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
    let (r, g) = (runs.clone(), go.clone());
    s.service_handle.films.make_with(Duration::from_millis(1500), move |_| {
        r.fetch_add(1, Ordering::SeqCst);
        while !g.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(JPEG.to_vec())
    });
    let (a, b) = (running(&s, "D:/w/a.mxf", 60_000), running(&s, "D:/w/b.mxf", 60_000));
    let started = Instant::now();
    assert_none(s.get(&route(&a)).await).await;
    assert_none(s.get(&route(&b)).await).await;
    assert!(started.elapsed() < Duration::from_secs(12), "{:?}", started.elapsed());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    go.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_none(s.get(&route(&a)).await).await;
    assert_eq!(s.get(&route(&b)).await.status(), 200, "it never had its try");
}

#[tokio::test]
async fn a_film_waits_for_the_one_before_it() {
    let s = spawn_test_server().await;
    let maker = Maker::on(&s, LONG);
    let (a, b) = (running(&s, "D:/w/a.mxf", 60_000), running(&s, "D:/w/b.mxf", 60_000));
    let first = ask(&s, &a);
    until("the first", || maker.runs() == 1).await;
    let second = ask(&s, &b);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(maker.runs(), 1);
    maker.let_go();
    assert_eq!(first.await.unwrap().status(), 200);
    assert_eq!(second.await.unwrap().status(), 200);
    assert_eq!(maker.runs(), 2);
}

#[tokio::test]
async fn a_caller_that_leaves_neither_stops_nor_repeats_it() {
    let s = spawn_test_server().await;
    let maker = Maker::on(&s, LONG);
    let id = running(&s, "D:/w/a.mxf", 60_000);
    let left = s.client().get(s.url(&route(&id))).timeout(Duration::from_millis(300)).send().await;
    assert!(left.is_err());
    until("the run", || maker.runs() == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(maker.stopped(), 0);
    maker.let_go();
    assert_eq!(s.get(&route(&id)).await.status(), 200);
    assert_eq!(maker.runs(), 1);
}

#[tokio::test]
async fn the_token_goes_in_the_header_and_the_file_comes_from_the_job() {
    let s = server(|c| c.server.api_token = TOKEN.into()).await;
    let maker = Maker::quick(&s);
    let id = running(&s, "D:/w/a.mxf", 60_000);
    let path = route(&id);
    assert_eq!(s.get(&path).await.status(), 401);
    assert_eq!(s.get(&format!("{path}?token={TOKEN}")).await.status(), 401);
    assert_eq!(maker.runs(), 0);
    let with_path = s.url(&format!("{path}?path=C:/secret.mxf&input_path=C:/secret.mxf"));
    let r = s.client().get(with_path).header("X-Api-Token", TOKEN).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let orders = maker.orders.lock().unwrap();
    assert_eq!((orders[0].source.as_str(), orders[0].duration_ms), ("D:/w/a.mxf", 60_000));
}

// ---------------------------------------------------------- the real FFmpeg

fn ffmpeg() -> PathBuf {
    let bin = PathBuf::from(std::env::var_os("PLAYOUT_TEST_FFMPEG").expect("the folder of FFmpeg"));
    bin.join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX))
}

fn run(args: &[&str]) -> Vec<u8> {
    let out = Command::new(ffmpeg()).args(["-v", "error", "-y"]).args(args).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

/// The answer of a server that knows the real FFmpeg.
async fn film_of(s: &TestServer, file: &Path, duration_ms: i64) -> (u16, Vec<u8>) {
    use tower::ServiceExt;
    let mut deps = deps_for(s, |_| {});
    deps.toolchain_status.ffmpeg_path = Some(ffmpeg().to_string_lossy().into_owned());
    let router = playout_transcode::server::build_router(s.port, "127.0.0.1", deps);
    let id = running(s, &file.to_string_lossy(), duration_ms);
    let request = axum::http::Request::builder()
        .uri(route(&id))
        .header("host", format!("127.0.0.1:{}", s.port))
        .body(axum::body::Body::empty())
        .unwrap();
    let started = Instant::now();
    let r = router.oneshot(request).await.unwrap();
    let status = r.status().as_u16();
    let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap().to_vec();
    println!("{}: {status}, {} bytes, {:?}", file.display(), body.len(), started.elapsed());
    (status, body)
}

/// Where the picture is within the first tile, black bars left out.
fn shown(s: &TestServer, film: &[u8]) -> (usize, usize) {
    let file = s.root.join("film.bmp");
    std::fs::write(&file, film).unwrap();
    let gray = run(&["-i", &file.to_string_lossy(), "-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"]);
    assert_eq!(gray.len(), 1600 * 90);
    let bright = |x: usize, y: usize| gray[y * 1600 + x] > 60;
    let width = (0..160).filter(|x| (0..90).filter(|y| bright(*x, *y)).count() > 20).count();
    let height = (0..90).filter(|y| (0..160).filter(|x| bright(*x, *y)).count() > 20).count();
    (width, height)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs FFmpeg: set PLAYOUT_TEST_FFMPEG to its folder and pass --include-ignored"]
async fn a_source_of_any_shape_keeps_its_proportions() {
    let s = spawn_test_server().await;
    let file = |name: &str| s.root.join(name).to_string_lossy().into_owned();
    let gray = |size: &str| format!("color=c=gray:s={size}:r=25:d=8");
    let interlaced = ["-c:v", "mpeg2video", "-flags", "+ildct+ilme", "-b:v", "8M"];
    let make = |name: &str, size: &str, filter: &str, codec: &[&str]| {
        let (source, out) = (gray(size), file(name));
        let mut args = vec!["-f", "lavfi", "-i", &source, "-vf", filter];
        args.extend(codec);
        args.push(&out);
        run(&args);
        PathBuf::from(out)
    };
    let h264 = ["-c:v", "libx264", "-preset", "ultrafast"];
    let phone = make("land.mp4", "1280x720", "format=yuv420p", &h264);
    run(&["-display_rotation", "90", "-i", &phone.to_string_lossy(), "-c", "copy", &file("phone.mp4")]);
    let near = |a: usize, b: usize| a.abs_diff(b) <= 4;
    for (path, width, height) in [
        (make("hd.mxf", "1920x1080", "setfield=tff,format=yuv422p", &interlaced), 160, 90),
        (make("sd43.mxf", "720x576", "setsar=16/15,setfield=tff,format=yuv420p", &interlaced), 120, 90),
        (make("sd169.mxf", "720x576", "setsar=64/45,setfield=tff,format=yuv420p", &interlaced), 160, 90),
        (make("portrait.mp4", "1080x1920", "format=yuv420p", &h264), 50, 90),
        (PathBuf::from(file("phone.mp4")), 50, 90),
        // No index.
        (make("noindex.ts", "1280x720", "format=yuv420p", &interlaced[..2]), 160, 90),
    ] {
        let (status, film) = film_of(&s, &path, 8_000).await;
        assert_eq!(status, 200, "{}", path.display());
        let (w, h) = shown(&s, &film);
        assert!(near(w, width) && near(h, height), "{}: {w}x{h}", path.display());
    }
    // Not a whole film: none.
    std::fs::write(file("bad.mxf"), b"no media").unwrap();
    assert_eq!(film_of(&s, Path::new(&file("bad.mxf")), 8_000).await.0, 404);
    let data = s.root.join("data").join("previews");
    assert!(!data.exists(), "it writes no file");
}

/// Each tile is from its own tenth of the file. The file of
/// PLAYOUT_TEST_FILM_SOURCE, if set, is only timed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs FFmpeg: set PLAYOUT_TEST_FFMPEG to its folder and pass --include-ignored"]
async fn the_tiles_go_from_the_beginning_to_the_end() {
    let s = spawn_test_server().await;
    let clip = s.root.join("fade.mxf");
    run(&[
        "-f", "lavfi", "-i", "color=c=white:s=640x360:r=25:d=20", "-vf", "fade=t=in:d=20,format=yuv420p",
        "-c:v", "mpeg2video", "-g", "5", "-b:v", "4M", &clip.to_string_lossy(),
    ]);
    let (status, film) = film_of(&s, &clip, 20_000).await;
    assert_eq!(status, 200);
    let file = s.root.join("film.bmp");
    std::fs::write(&file, film).unwrap();
    let gray = run(&["-i", &file.to_string_lossy(), "-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"]);
    let tiles: Vec<i32> = (0..10).map(|i| gray[45 * 1600 + i * 160 + 80] as i32).collect();
    println!("{tiles:?}");
    for (i, v) in tiles.iter().enumerate() {
        let expected = (2 * i as i32 + 1) * 255 / 20;
        assert!((v - expected).abs() <= 12, "{tiles:?}");
    }
    if let Some(source) = std::env::var_os("PLAYOUT_TEST_FILM_SOURCE") {
        assert_eq!(film_of(&s, Path::new(&source), 600_000).await.0, 200);
    }
}
