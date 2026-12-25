//! What the new web UI asks for, end to end: the overview, the previews of one
//! file, the player, the place in the queue, what the rundowns use, the end of
//! the wait for a folder, and the headers of the page itself.

mod common;

use common::{deps_for, insert_ready_asset, spawn_test_server, spawn_test_server_with, status_line, TestServer, TestServerOptions};
use playout_transcode::air_guard::{HostHint, Priority};
use playout_transcode::config::{AppConfig, Switch};
use playout_transcode::db;
use playout_transcode::jobs::{JobPhase, JobRecord};
use reqwest::{Method, Response};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const TOKEN: &str = "test-token-abcdefghijklmnopqrstuvwxyz0123456789";

fn id() -> String {
    uuid::Uuid::new_v4().to_string()
}

async fn server(config: impl FnOnce(&mut AppConfig) + 'static) -> TestServer {
    spawn_test_server_with(TestServerOptions { config: Box::new(config), ..Default::default() }).await
}

async fn call(s: &TestServer, method: Method, path: &str, headers: &[(&str, &str)], body: Option<Value>) -> Response {
    let mut req = s.client().request(method, s.url(path));
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    if let Some(b) = body {
        req = req.json(&b);
    }
    req.send().await.expect("send")
}

async fn json_of(r: Response) -> Value {
    r.json().await.expect("json")
}

async fn publish(s: &TestServer, uuid: &str, file: &Path) {
    insert_ready_asset(&s.pool, uuid, 1, file, "A").await;
    let path = file.to_string_lossy();
    db::mark_ready(&s.pool, uuid, &path, 10_000, true, 25.0, 25, 1, 250, 50, 0, &[], "[0]", None).await.unwrap();
}

/// A published asset with these bytes in the media folder.
async fn media(s: &TestServer, name: &str, bytes: &[u8]) -> (String, PathBuf) {
    let file = s.target_dir.join("videos").join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, bytes).unwrap();
    let uuid = id();
    publish(s, &uuid, &file).await;
    (uuid, file)
}

/// More than any buffer between the disk and a client that does not read.
async fn film(s: &TestServer, name: &str) -> (String, PathBuf) {
    let (uuid, file) = media(s, name, b"").await;
    std::fs::File::options().write(true).open(&file).unwrap().set_len(512 * 1024 * 1024).unwrap();
    (uuid, file)
}

// ------------------------------------------------------------------- all

#[tokio::test]
async fn every_new_write_needs_the_token_and_from_a_browser_the_client_header() {
    let s = server(|c| c.server.api_token = TOKEN.into()).await;
    let any = id();
    for (method, path) in [
        (Method::PUT, format!("/api/jobs/{any}/place")),
        (Method::PUT, format!("/api/v2/jobs/{any}/place")),
        (Method::POST, format!("/api/v2/assets/{any}/previews")),
        (Method::POST, format!("/api/v2/assets/{any}/play")),
        (Method::PUT, "/api/v2/in-use".into()),
        (Method::POST, "/api/v2/in-use/check".into()),
    ] {
        let send = |headers: &'static [(&str, &str)]| call(&s, method.clone(), &path, headers, Some(json!({})));
        assert_eq!(send(&[]).await.status(), 401, "{method} {path}");
        let r = send(&[("X-Api-Token", TOKEN), ("Origin", "https://evil.example")]).await;
        assert_eq!(r.status(), 403, "{method} {path}");
        assert_eq!(json_of(r).await["error"], "client_header_required");
        let r = send(&[("X-Api-Token", TOKEN), ("Origin", "http://localhost"), ("X-Aether-Client", "web-ui")]).await;
        assert!(![401, 403].contains(&r.status().as_u16()), "{method} {path}: {}", r.status());
    }
    for path in ["/api/v2/overview", "/api/v2/in-use"] {
        assert_eq!(s.get(path).await.status(), 401, "{path}");
    }
}

// ----------------------------------------------------------------- queue

/// Jobs that wait, as the processing loop leaves them.
fn waiting(s: &TestServer, n: usize) -> (Vec<String>, Vec<tokio::task::JoinHandle<()>>) {
    (0..n)
        .map(|i| {
            let job = JobRecord::new(&format!("D:/w/{i}.mxf"), "ProfileA");
            let id = job.id.clone();
            s.jobs.push(job);
            let turn = s.service_handle.slots.acquire(&id, Priority::Normal);
            let jobs = s.jobs.clone();
            let started = id.clone();
            let task = tokio::spawn(async move {
                let Some(_slot) = turn.await else { return };
                jobs.stops_waiting(&started);
                let _ = jobs.transition(&started, JobPhase::Probing, None, |_| {});
                std::future::pending::<()>().await;
            });
            (id, task)
        })
        .unzip()
}

#[tokio::test]
async fn a_job_is_dragged_next_to_another() {
    let s = spawn_test_server().await;
    let (ids, _tasks) = waiting(&s, 4);
    let [a, b, c, d] = [0, 1, 2, 3].map(|i| ids[i].clone());
    let place = |job: &str, body: Value| {
        let path = format!("/api/v2/jobs/{job}/place");
        let s = &s;
        async move {
            let r = call(s, Method::PUT, &path, &[], Some(body)).await;
            (r.status().as_u16(), json_of(r).await)
        }
    };
    let mut events = s.jobs.event_sender().subscribe();
    let (status, body) = place(&d, json!({ "before": b })).await;
    assert_eq!((status, &body), (200, &json!({ "success": true, "order": [a, d, b, c] })));
    let mut told = false;
    while let Ok(e) = events.try_recv() {
        told |= e.event == "queue";
    }
    assert!(told, "the other tabs read the order again");

    // It takes the priority of the neighbour, and shows it.
    let r = s.put_json(&format!("/api/jobs/{c}/priority"), json!({ "priority": "high" })).await;
    assert_eq!(r.status(), 200);
    assert_eq!(place(&b, json!({ "after": c })).await.1["order"], json!([c, b, a, d]));
    assert_eq!(s.jobs.get(&b).unwrap().priority, Priority::High);
    let r = s.put_json(&format!("/api/jobs/{b}/place"), json!({ "after": d })).await;
    assert_eq!(json_of(r).await["order"], json!([c, a, d, b]), "v1 has it too");
    assert_eq!(s.jobs.get(&b).unwrap().priority, Priority::Normal);

    for body in [json!({}), json!({ "before": a, "after": c })] {
        let (status, answer) = place(&d, body).await;
        assert_eq!((status, &answer["error"]), (422, &json!("one_of_before_or_after")));
    }
    assert_eq!(place(&d, json!({ "after": d })).await.0, 422);
    assert_eq!(place(&d, json!({ "after": "x" })).await.0, 422);
    assert_eq!(place(&d, json!({ "after": id() })).await.0, 404);
    assert_eq!(place(&id(), json!({ "after": d })).await.0, 404);
    assert_eq!(s.get_json("/api/v2/queue").await["order"], json!([c, a, d, b]));
}

#[tokio::test]
async fn a_job_that_started_or_is_parked_has_no_place() {
    let s = spawn_test_server().await;
    let (ids, _tasks) = waiting(&s, 3);
    let [a, b, c] = [0, 1, 2].map(|i| ids[i].clone());
    let parked = JobRecord::new("D:/w/twin.mxf", "ProfileA");
    let twin = parked.id.clone();
    s.jobs.push(parked);
    let _parked = s.jobs.park(&twin, Priority::Normal);
    // The first one starts while the operator still sees it waiting.
    s.service_handle.slots.set_max(1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while s.jobs.get(&a).unwrap().phase == JobPhase::Queued {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for (job, neighbour) in [(&c, &a), (&a, &c), (&c, &twin), (&twin, &c)] {
        let r = s.put_json(&format!("/api/v2/jobs/{job}/place"), json!({ "before": neighbour })).await;
        assert_eq!(r.status(), 409);
        assert_eq!(json_of(r).await, json!({ "success": false, "error": "not_waiting", "order": [b, c] }));
    }
    assert!(s.jobs.get(&c).unwrap().priority.is_normal());
}

/// Every job is moved while slots come free. Whatever comes of it, each runs
/// once, and none that runs shows a priority.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn placing_races_with_jobs_that_start() {
    let s = spawn_test_server().await;
    let (ids, _tasks) = waiting(&s, 40);
    for id in ids.iter().step_by(3) {
        s.service_handle.slots.set_priority(id, Priority::High);
        s.jobs.set_priority(id, Priority::High);
    }
    let slots = s.service_handle.slots.clone();
    let starts = tokio::spawn(async move {
        for n in 1..=40 {
            slots.set_max(n);
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    });
    for i in 0..ids.len() {
        let neighbour = &ids[(i * 7 + 3) % ids.len()];
        if neighbour == &ids[i] {
            continue;
        }
        let r = s.put_json(&format!("/api/v2/jobs/{}/place", ids[i]), json!({ "after": neighbour })).await;
        assert!([200, 409].contains(&r.status().as_u16()), "{}", r.status());
    }
    starts.await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while s.jobs.active().len() < ids.len() {
        assert!(Instant::now() < deadline, "{} of them run", s.jobs.active().len());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(s.jobs.all().iter().all(|j| j.priority.is_normal()));
}

#[tokio::test]
async fn placing_starts_nothing_during_a_pause() {
    let s = spawn_test_server().await;
    assert_eq!(s.post_json("/api/v2/queue/pause", json!({})).await.status(), 200);
    let (ids, _tasks) = waiting(&s, 3);
    s.service_handle.slots.set_max(3);
    let r = s.put_json(&format!("/api/v2/jobs/{}/place", ids[2]), json!({ "before": ids[0] })).await;
    assert_eq!(json_of(r).await["order"], json!([ids[2], ids[0], ids[1]]));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(s.jobs.active().is_empty());
}

// -------------------------------------------------------------- overview

#[tokio::test]
async fn the_overview_counts_what_is_there() {
    let s = spawn_test_server().await;
    let now = chrono::Utc::now();
    let ago = |hours: i64| (now - chrono::TimeDelta::hours(hours)).to_rfc3339();
    let job = |file: &Path, phase: JobPhase, from: i64, to: i64| {
        let mut j = JobRecord::new("D:/w/x.mxf", "ProfileA");
        j.output_path = Some(file.to_string_lossy().into_owned());
        (j.phase, j.state) = (phase, phase.as_v1_state());
        (j.started_at, j.finished_at) = (Some(ago(from)), Some(ago(to)));
        j.duration_ms = 7_200_000;
        j
    };
    let (_, kept) = media(&s, "kept.mp4", &[1; 1_000]).await;
    let (binned, in_bin) = media(&s, "bin.mp4", &[1; 300]).await;
    let (parent, shared) = media(&s, "shared.mp4", &[1; 50]).await;
    // A sub-clip in the bin frees nothing while its parent lives.
    let clip = id();
    publish(&s, &clip, &shared).await;
    // One that was never published has the source as its path.
    let source = s.watch_dir.join("source.mxf");
    std::fs::write(&source, [1; 9_999]).unwrap();
    let failed = id();
    insert_ready_asset(&s.pool, &failed, 1, &source, "F").await;
    for uuid in [&binned, &clip, &failed] {
        assert!(db::trash_asset(&s.pool, uuid).await.unwrap());
    }
    assert!(db::find_by_uuid(&s.pool, &parent).await.unwrap().is_some());
    for j in [
        job(&kept, JobPhase::Completed, 5, 3),
        // The same file again, and one that is gone.
        job(&kept, JobPhase::Completed, 48, 47),
        job(&s.target_dir.join("videos").join("gone.mp4"), JobPhase::Completed, 30, 29),
        job(&in_bin, JobPhase::Skipped, 4, 3),
        job(&in_bin, JobPhase::Failed, 72, 48),
    ] {
        db::insert_durable_job(&s.pool, &j).await.unwrap();
    }

    let v = s.get_json("/api/v2/overview").await;
    assert_eq!(v["fill"]["bytes"], 1_000, "{v}");
    assert_eq!((&v["fill"]["days"], &v["fill"]["per_day"]), (&json!(2), &json!(500)));
    assert_eq!(v["bin"], json!({ "assets": 3, "bytes": 300 }));
    let hours = v["hours"].as_array().unwrap();
    assert_eq!(hours.len(), 24);
    let sum = |key: &str| hours.iter().map(|h| h[key].as_i64().unwrap()).sum::<i64>();
    assert!((sum("work_ms") - 7_200_000).abs() < 10 && (sum("media_ms") - 7_200_000).abs() < 10, "{v}");
    assert!(hours[0]["speed"].is_null() && hours.iter().any(|h| h["speed"] == 1.0), "{v}");
    #[cfg(windows)]
    {
        assert!(v["target"]["total_bytes"].as_u64().unwrap() > v["target"]["free_bytes"].as_u64().unwrap());
        assert_eq!(v["watch"]["same_volume"], true);
        assert!(v["fill"]["days_left"].is_u64());
    }
}

#[tokio::test]
async fn the_overview_is_worked_out_once_for_everybody() {
    let s = spawn_test_server().await;
    let (a, b) = tokio::join!(s.get_json("/api/v2/overview"), s.get_json("/api/v2/overview"));
    assert_eq!(a["at"], b["at"]);
    let (uuid, _) = media(&s, "a.mp4", b"x").await;
    db::trash_asset(&s.pool, &uuid).await.unwrap();
    assert_eq!(s.get_json("/api/v2/overview").await, a, "kept for a minute");
}

#[tokio::test]
async fn the_overview_follows_a_change_of_the_folders_at_once() {
    use tower::ServiceExt;
    let s = spawn_test_server().await;
    let (uuid, _) = media(&s, "a.mp4", b"abc").await;
    db::trash_asset(&s.pool, &uuid).await.unwrap();
    let deps = deps_for(&s, |_| {});
    let config = deps.config.clone();
    let router = playout_transcode::server::build_router(s.port, "127.0.0.1", deps);
    let bytes = || {
        let request = axum::http::Request::builder()
            .uri("/api/v2/overview")
            .header("host", format!("127.0.0.1:{}", s.port))
            .body(axum::body::Body::empty())
            .unwrap();
        let router = router.clone();
        async move {
            let r = router.oneshot(request).await.unwrap();
            let body = axum::body::to_bytes(r.into_body(), 100_000).await.unwrap();
            serde_json::from_slice::<Value>(&body).unwrap()["bin"]["bytes"].clone()
        }
    };
    assert_eq!(bytes().await, 3);
    let other = s.root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    config.lock().paths.target_folder = other.to_string_lossy().into_owned();
    assert_eq!(bytes().await, 0, "nothing of it is in the new folder");
}

#[tokio::test]
async fn a_folder_that_is_away_is_null_and_not_zero() {
    let s = server(|c| {
        // TEST-NET-1: nobody answers there.
        c.paths.target_folder = if cfg!(windows) { r"\\192.0.2.7\media" } else { "/not/there" }.into();
    })
    .await;
    let started = Instant::now();
    let v = s.get_json("/api/v2/overview").await;
    assert!(started.elapsed() < Duration::from_secs(6), "{:?}", started.elapsed());
    assert_eq!(v["target"], Value::Null);
    assert_eq!((&v["fill"]["bytes"], &v["fill"]["days_left"]), (&Value::Null, &Value::Null));
    assert_eq!(v["bin"], json!({ "assets": 0, "bytes": null }));
}

// ---------------------------------------------------------------- in use

#[tokio::test]
async fn a_file_is_in_use_when_any_of_its_assets_is_in_a_rundown() {
    let s = spawn_test_server().await;
    let (parent, file) = media(&s, "a.mp4", b"x").await;
    let (other, _) = media(&s, "b.mp4", b"x").await;
    let clip = id();
    publish(&s, &clip, &file).await;
    let check = |uuids: Value| {
        let s = &s;
        async move { json_of(s.post_json("/api/v2/in-use/check", json!({ "uuids": uuids })).await).await }
    };
    assert_eq!(check(json!([parent])).await, json!({ "known": false, "truncated": false, "used": [] }));
    let empty = json!({ "clients": [], "uuids": [], "truncated": false });
    assert_eq!(s.get_json("/api/v2/in-use").await, empty);

    let put = |body: Value| s.put_json("/api/v2/in-use", body);
    let r = put(json!({ "client": "aether-1", "uuids": [clip, id()], "truncated": true })).await;
    assert_eq!((r.status().as_u16(), json_of(r).await), (200, json!({ "success": true })));
    // In the bin or not, it plays the file.
    db::trash_asset(&s.pool, &clip).await.unwrap();
    let v = check(json!([parent, other])).await;
    assert_eq!((&v["known"], &v["truncated"]), (&json!(true), &json!(true)));
    let used = v["used"].as_array().unwrap();
    assert_eq!(used.len(), 1, "{v}");
    assert!(chrono::DateTime::parse_from_rfc3339(used[0]["at"].as_str().unwrap()).is_ok());
    let mut one = used[0].clone();
    one.as_object_mut().unwrap().remove("at");
    let expected = json!({ "uuid": parent, "by_uuid": clip, "display_name": "A", "client": "aether-1", "fresh": true });
    assert_eq!(one, expected);

    // A new list takes the place of the old one of that client only.
    put(json!({ "client": "aether-2", "uuids": [parent, clip] })).await;
    put(json!({ "client": "aether-1", "uuids": [] })).await;
    let v = check(json!([parent])).await;
    assert_eq!(v["used"].as_array().unwrap().len(), 1);
    assert_eq!((&v["used"][0]["by_uuid"], &v["used"][0]["client"]), (&json!(parent), &json!("aether-2")));
    let v = s.get_json("/api/v2/in-use").await;
    assert_eq!((v["clients"].as_array().unwrap().len(), v["uuids"].as_array().unwrap().len()), (2, 2));
    assert_eq!((&v["clients"][0]["client"], &v["clients"][0]["fresh"], &v["truncated"]), (&json!("aether-1"), &json!(true), &json!(false)));

    for (body, code) in [
        (json!({ "client": "a b", "uuids": [] }), "bad_client"),
        (json!({ "client": "a", "uuids": ["x"] }), "bad_uuid"),
        (json!({ "client": "a", "uuids": vec![id(); 5_001] }), "too_many_uuids"),
    ] {
        let r = put(body).await;
        assert_eq!((r.status().as_u16(), &json_of(r).await["error"]), (422, &json!(code)));
    }
    let r = s.post_json("/api/v2/in-use/check", json!({ "uuids": ["x"] })).await;
    assert_eq!(r.status(), 422);
}

// -------------------------------------------------------------- previews

#[tokio::test]
async fn the_previews_of_one_asset_can_be_asked_for() {
    let s = spawn_test_server().await;
    let (uuid, file) = media(&s, "a.mp4", b"x").await;
    let ask = |uuid: &str| {
        let path = format!("/api/v2/assets/{uuid}/previews");
        let s = &s;
        async move {
            let r = call(s, Method::POST, &path, &[], None).await;
            (r.status().as_u16(), json_of(r).await["error"].clone())
        }
    };
    let mut events = s.jobs.event_sender().subscribe();
    assert_eq!(ask(&id()).await.0, 404);
    assert_eq!(ask(&uuid).await, (409, json!("not_running")), "no ingest runs here");
    let unpublished = id();
    insert_ready_asset(&s.pool, &unpublished, 1, &file, "B").await;
    assert_eq!(ask(&unpublished).await, (409, json!("not_ready")));
    db::save_thumb(&s.pool, &uuid, 500).await.unwrap();
    let path = file.to_string_lossy();
    for all in [r#"{"filmstrip":true,"waveform":true}"#, r#"{"filmstrip":true,"waveform":false,"silent":true}"#] {
        db::save_shared_previews(&s.pool, &path, all).await.unwrap();
        for _ in 0..2 {
            assert_eq!(ask(&uuid).await, (202, Value::Null), "there already, or there is no sound");
        }
        assert!(db::preview_candidates(&s.pool).await.unwrap().is_empty());
    }
    // What failed is wanted again: here nobody can make it, and that is said.
    for failed in ["{}", r#"{"filmstrip":true,"waveform":false}"#, r#"{"filmstrip":false,"waveform":true}"#] {
        db::save_shared_previews(&s.pool, &path, failed).await.unwrap();
        assert!(db::preview_candidates(&s.pool).await.unwrap().is_empty(), "not by itself");
        assert_eq!(ask(&uuid).await, (409, json!("not_running")), "{failed}");
        assert_eq!(db::preview_candidates(&s.pool).await.unwrap().len(), 1, "{failed}");
    }
    assert!(events.try_recv().is_err(), "nothing changed yet, so no page reads its list again");

    let s = server(|c| c.performance.previews = Switch::Off).await;
    let (uuid, _) = media(&s, "a.mp4", b"x").await;
    let r = call(&s, Method::POST, &format!("/api/v2/assets/{uuid}/previews"), &[], None).await;
    assert_eq!((r.status().as_u16(), &json_of(r).await["error"]), (409, &json!("previews_off")));
}

// --------------------------------------------------- waiting for a folder

#[tokio::test]
async fn a_stop_ends_the_wait_for_a_folder_for_good() {
    let s = spawn_test_server().await;
    std::fs::remove_dir_all(&s.watch_dir).unwrap();
    assert_eq!(s.post_json("/api/service/start", json!({})).await.status(), 409);
    assert_eq!(s.get_json("/api/service/status").await["waiting_for_folder"], true);

    assert_eq!(s.post_json_confirmed("/api/service/stop", json!({})).await.status(), 200);
    assert_eq!(s.get_json("/api/service/status").await["waiting_for_folder"], false);
    std::fs::create_dir_all(&s.watch_dir).unwrap();
    // It would have looked again after 5 s.
    tokio::time::sleep(Duration::from_secs(7)).await;
    let status = s.get_json("/api/service/status").await;
    assert_eq!((&status["state"], &status["waiting_for_folder"], &status["generation"]), (&json!("stopped"), &json!(false), &json!(0)));
    assert_eq!(status["start_error"], Value::Null, "nobody tried");
}

// -------------------------------------------------------------- the page

#[tokio::test]
async fn the_page_says_what_it_may_load() {
    let s = spawn_test_server().await;
    for path in ["/", "/index.html", "/library/some/route"] {
        let r = s.get(path).await;
        let h = |name: &str| r.headers().get(name).map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
        let csp = h("content-security-policy");
        assert!(csp.starts_with("default-src 'self'; img-src 'self' blob: data:; media-src"), "{path}: {csp}");
        assert!(csp.ends_with("frame-ancestors 'none'") && !csp.contains("  "), "{path}: {csp}");
        assert_eq!((h("x-content-type-options"), h("referrer-policy")), ("nosniff".into(), "no-referrer".into()));
    }
    for path in ["/assets/app.js", "/api/health"] {
        assert!(s.get(path).await.headers().get("content-security-policy").is_none(), "{path}");
    }
}

// ---------------------------------------------------------------- player

async fn ticket(s: &TestServer, uuid: &str) -> String {
    let r = call(s, Method::POST, &format!("/api/v2/assets/{uuid}/play"), &[("X-Api-Token", TOKEN)], None).await;
    assert_eq!(r.status(), 201);
    let v = json_of(r).await;
    assert!(chrono::DateTime::parse_from_rfc3339(v["expires_at"].as_str().unwrap()).is_ok());
    v["url"].as_str().unwrap().to_string()
}

fn head(r: &Response, name: &str) -> String {
    r.headers().get(name).map(|v| v.to_str().unwrap().to_string()).unwrap_or_default()
}

#[tokio::test]
async fn a_ticket_plays_one_asset_without_the_token() {
    let s = server(|c| c.server.api_token = TOKEN.into()).await;
    let bytes: Vec<u8> = (0..700_000u32).map(|n| (n % 251) as u8).collect();
    let (uuid, _) = media(&s, "a.mp4", &bytes).await;
    let url = ticket(&s, &uuid).await;
    assert!(url.starts_with("/api/v2/play/") && !url.contains(TOKEN) && !url.contains(&uuid), "{url}");

    let r = s.get(&url).await;
    assert_eq!(r.status(), 200);
    for (name, value) in [
        ("content-type", "video/mp4"),
        ("content-length", "700000"),
        ("accept-ranges", "bytes"),
        ("cross-origin-resource-policy", "same-origin"),
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
    ] {
        assert_eq!(head(&r, name), value, "{name}");
    }
    assert!(r.bytes().await.unwrap() == bytes, "every piece in its place");

    for (range, first, last) in [
        ("bytes=0-99", 0, 99),
        ("bytes=262100-524400", 262_100, 524_400),
        ("bytes=-100", 699_900, 699_999),
        ("bytes=699999-", 699_999, 699_999),
    ] {
        let r = call(&s, Method::GET, &url, &[("Range", range)], None).await;
        assert_eq!(r.status(), 206, "{range}");
        assert_eq!(head(&r, "content-range"), format!("bytes {first}-{last}/700000"));
        assert!(r.bytes().await.unwrap() == bytes[first..=last], "{range}");
    }
    let r = call(&s, Method::GET, &url, &[("Range", "bytes=700000-")], None).await;
    assert_eq!((r.status().as_u16(), head(&r, "content-range")), (416, "bytes */700000".into()));
    assert_eq!(head(&r, "cache-control"), "no-store");
    let r = call(&s, Method::GET, &url, &[("Range", "bytes=0-1,5-6")], None).await;
    assert_eq!((r.status().as_u16(), head(&r, "content-length")), (200, "700000".into()));
    let r = call(&s, Method::HEAD, &url, &[], None).await;
    assert_eq!((r.status().as_u16(), head(&r, "content-length")), (200, "700000".into()));

    // The other routes, and other methods on this one, are as closed as before.
    assert_eq!(s.get("/api/v2/assets").await.status(), 401);
    assert_eq!(s.delete_json(&url, json!({})).await.status(), 401);
    let raw = s.raw_request(&format!("GET {url} HTTP/1.1"), "evil.example").await;
    assert!(status_line(&raw).contains("421"), "{raw}");

    let (empty, _) = media(&s, "empty.mp4", b"").await;
    let url = ticket(&s, &empty).await;
    let r = s.get(&url).await;
    assert_eq!((r.status().as_u16(), head(&r, "content-length")), (200, "0".into()));
    assert_eq!(call(&s, Method::GET, &url, &[("Range", "bytes=0-")], None).await.status(), 416);
}

#[tokio::test]
async fn nothing_outside_the_media_folder_can_be_played() {
    let s = server(|c| c.server.api_token = TOKEN.into()).await;
    let play = |uuid: String| {
        let s = &s;
        async move {
            let path = format!("/api/v2/assets/{uuid}/play");
            let r = call(s, Method::POST, &path, &[("X-Api-Token", TOKEN)], None).await;
            (r.status().as_u16(), json_of(r).await["error"].clone())
        }
    };
    assert_eq!(play(id()).await.0, 404);
    let outside = s.root.join("secret.toml");
    let mut paths = vec![outside.clone(), s.target_dir.join("videos").join("..").join("..").join("secret.toml"), s.target_dir.clone(), s.target_dir.join("gone.mp4")];
    std::fs::create_dir_all(s.target_dir.join("videos")).unwrap();
    let link = s.target_dir.join("link");
    #[cfg(windows)]
    {
        // A junction needs no rights, unlike a symbolic link.
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&s.root).output().unwrap();
        assert!(made.status.success(), "{made:?}");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&s.root, &link).unwrap();
    paths.push(link.join("secret.toml"));
    for path in &paths {
        let uuid = id();
        publish(&s, &uuid, path).await;
        assert_eq!(play(uuid).await, (409, json!("file_missing")), "{}", path.display());
    }
    #[cfg(windows)]
    std::fs::remove_dir(s.target_dir.join("link")).unwrap();

    // A ticket that was good is asked again at every request.
    let (uuid, _) = media(&s, "a.mp4", b"abc").await;
    let url = ticket(&s, &uuid).await;
    assert_eq!(s.get(&url).await.status(), 200);
    sqlx::query("UPDATE media_assets SET current_path = ?1 WHERE uuid = ?2")
        .bind(outside.to_string_lossy().into_owned())
        .bind(&uuid)
        .execute(&*s.pool)
        .await
        .unwrap();
    let r = s.get(&url).await;
    assert_eq!(r.status(), 404);
    assert!(!r.text().await.unwrap().contains("do-not-serve"));
}

#[tokio::test]
async fn another_token_ends_every_ticket_at_the_next_start() {
    use tower::ServiceExt;
    let s = spawn_test_server().await;
    let (uuid, _) = media(&s, "a.mp4", b"abc").await;
    let deps = deps_for(&s, |c| c.server.api_token = TOKEN.into());
    let config = deps.config.clone();
    let router = playout_transcode::server::build_router(s.port, "127.0.0.1", deps);
    let send = |router: &axum::Router, token: &str, method: &str, path: String| {
        let request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("host", format!("127.0.0.1:{}", s.port))
            .header("x-api-token", token)
            .body(axum::body::Body::empty())
            .unwrap();
        let router = router.clone();
        async move {
            let r = router.oneshot(request).await.unwrap();
            let status = r.status().as_u16();
            let body = axum::body::to_bytes(r.into_body(), 10_000).await.unwrap();
            (status, serde_json::from_slice::<Value>(&body).unwrap_or_default())
        }
    };
    let play = format!("/api/v2/assets/{uuid}/play");
    let (status, v) = send(&router, TOKEN, "POST", play.clone()).await;
    assert_eq!(status, 201);
    let url = v["url"].as_str().unwrap().to_string();
    assert_eq!(send(&router, TOKEN, "GET", url.clone()).await.0, 200);
    // Saved only: until the restart the old token is the one that holds, for the
    // tickets as for everything else.
    let another = "another-token-abcdefghijklmnopqrstuvwxyz01";
    config.lock().server.api_token = another.into();
    assert_eq!(send(&router, TOKEN, "GET", url.clone()).await.0, 200);
    assert_eq!(send(&router, another, "POST", play.clone()).await.0, 401);

    let deps = deps_for(&s, |c| c.server.api_token = another.into());
    let router = playout_transcode::server::build_router(s.port, "127.0.0.1", deps);
    assert_eq!(send(&router, another, "GET", url).await.0, 404);
    assert_eq!(send(&router, another, "POST", play).await.0, 201);
}

#[tokio::test]
async fn wrong_tickets_and_wrong_tokens_are_counted_apart() {
    let s = server(|c| c.server.api_token = TOKEN.into()).await;
    let (uuid, _) = media(&s, "a.mp4", b"abc").await;
    let url = ticket(&s, &uuid).await;

    let mut answers = Vec::new();
    for _ in 0..40 {
        answers.push(s.get("/api/v2/play/old-ticket").await);
    }
    assert_eq!((answers[0].status().as_u16(), answers[29].status().as_u16()), (404, 404));
    let last = answers.pop().unwrap();
    assert_eq!(last.status(), 429);
    assert!((1..=60).contains(&head(&last, "retry-after").parse::<u64>().unwrap()));
    assert_eq!(call(&s, Method::GET, "/api/jobs", &[("X-Api-Token", "wrong")], None).await.status(), 401, "an old tab does not lock the login");
    assert_eq!(s.get(&url).await.status(), 200, "the right one always passes");

    let s = server(|c| c.server.api_token = TOKEN.into()).await;
    for _ in 0..40 {
        call(&s, Method::GET, "/api/jobs", &[("X-Api-Token", "wrong")], None).await;
    }
    let r = call(&s, Method::GET, "/api/jobs", &[("X-Api-Token", "wrong")], None).await;
    assert_eq!(r.status(), 429);
    assert_eq!(s.get("/api/v2/play/old-ticket").await.status(), 404, "nor the other way round");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn four_play_and_a_fourth_response_ends_the_first() {
    let s = server(|c| c.server.api_token = TOKEN.into()).await;
    let mut urls = Vec::new();
    for n in 0..5 {
        let (uuid, _) = film(&s, &format!("{n}.mp4")).await;
        urls.push(ticket(&s, &uuid).await);
    }
    let mut playing = Vec::new();
    for url in &urls[..4] {
        let r = s.get(url).await;
        assert_eq!(r.status(), 200);
        playing.push(r);
    }
    let r = s.get(&urls[4]).await;
    assert_eq!((r.status().as_u16(), head(&r, "retry-after").is_empty()), (503, false));
    assert_eq!(json_of(r).await["error"], "too_many_players");

    // The others go on, and one of them may seek as often as it likes.
    let mut seeks = Vec::new();
    for first in 1..=3 {
        let r = call(&s, Method::GET, &urls[0], &[("Range", &format!("bytes={first}000000-"))], None).await;
        assert_eq!(r.status(), 206);
        seeks.push(r);
    }
    assert!(ends_early(playing.remove(0)).await, "the oldest was left stalled");
    assert!(seeks[0].chunk().await.unwrap().is_some());

    // Who leaves makes room.
    drop(playing.remove(0));
    let deadline = Instant::now() + Duration::from_secs(10);
    while s.get(&urls[4]).await.status() != 200 {
        assert!(Instant::now() < deadline, "its place stays taken");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Whether a response breaks off instead of coming to its end.
async fn ends_early(mut r: Response) -> bool {
    loop {
        match tokio::time::timeout(Duration::from_secs(20), r.chunk()).await.expect("it neither goes on nor ends") {
            Ok(Some(_)) => {}
            Ok(None) => return false,
            Err(_) => return true,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_air_two_go_on_at_a_limited_rate_also_when_they_play_already() {
    let s = server(|c| c.server.api_token = TOKEN.into()).await;
    let mut playing = Vec::new();
    for n in 0..3 {
        let (uuid, _) = film(&s, &format!("{n}.mp4")).await;
        let url = ticket(&s, &uuid).await;
        playing.push(s.get(&url).await);
    }
    s.service_handle.air_guard.hint(HostHint { on_air: true, headroom: None }, true);
    let mut last = playing.pop().unwrap();
    // What is in the buffers came before.
    let mut read = 0;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(3) {
        if let Ok(chunk) = tokio::time::timeout(Duration::from_millis(500), last.chunk()).await {
            read += chunk.expect("the one asked for last goes on").expect("not at its end").len();
        }
    }
    let rate = playout_transcode::play::ON_AIR_BYTES_PER_SEC as usize;
    assert!(read > rate, "{read}");
    assert!(read < 3 * rate + 16_000_000, "{read}");
    assert!(ends_early(playing.remove(0)).await, "the one asked for first");
    assert!(playing[0].chunk().await.unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_can_be_renamed_binned_and_purged_while_it_plays() {
    let s = server(|c| c.server.api_token = TOKEN.into()).await;
    let (uuid, file) = film(&s, "a.mp4").await;
    let url = ticket(&s, &uuid).await;
    let mut playing = s.get(&url).await;
    assert!(playing.chunk().await.unwrap().is_some());

    let moved = file.with_file_name("b.mp4");
    std::fs::rename(&file, &moved).unwrap();
    std::fs::rename(&moved, &file).unwrap();
    let headers = [("X-Api-Token", TOKEN), ("X-Confirm-Destructive", "yes")];
    let r = call(&s, Method::POST, &format!("/api/v2/assets/{uuid}/trash"), &headers, None).await;
    assert_eq!(r.status(), 200);
    let r = call(&s, Method::GET, &url, &[("Range", "bytes=0-9")], None).await;
    assert_eq!(r.status(), 206, "what is in the bin can be looked at before it goes");

    let r = call(&s, Method::DELETE, &format!("/api/v2/assets/{uuid}/purge"), &headers, None).await;
    let v = json_of(r).await;
    assert!(v["media_removed"] == true && v["cleanup_failures"] == json!([]), "{v}");
    assert!(!file.exists());
    assert_eq!(s.get(&url).await.status(), 404);
    assert!(ends_early(playing).await, "the open one ends, or its room would not be free");
}

/// Everything this test binary logs, from the first call on.
/// Emptying the bin takes a while, and somebody may take a clip back meanwhile.
#[tokio::test]
async fn a_clip_that_was_restored_is_not_purged_with_the_bin() {
    let s = spawn_test_server().await;
    let confirm = [("X-Confirm-Destructive", "yes")];
    let (back, kept) = media(&s, "back.mp4", b"back").await;
    let (gone, lost) = media(&s, "gone.mp4", b"gone").await;
    for uuid in [&back, &gone] {
        assert_eq!(call(&s, Method::POST, &format!("/api/assets/{uuid}/trash"), &[], None).await.status(), 200);
    }
    assert_eq!(call(&s, Method::POST, &format!("/api/assets/{back}/restore"), &[], None).await.status(), 200);

    let purge = |uuid: &str| format!("/api/assets/{uuid}/purge?delete_file=true&only_binned=true");
    let r = call(&s, Method::DELETE, &purge(&back), &confirm, None).await;
    assert_eq!(r.status(), 409);
    assert_eq!(json_of(r).await["error"], "not_in_bin");
    assert!(kept.exists());
    assert_eq!(s.get(&format!("/api/assets/{back}")).await.status(), 200);

    let r = call(&s, Method::DELETE, &purge(&gone), &confirm, None).await;
    assert_eq!(r.status(), 200);
    assert_eq!(json_of(r).await["media_removed"], true);
    assert!(!lost.exists());
    assert_eq!(call(&s, Method::DELETE, &purge(&gone), &confirm, None).await.status(), 404);

    // What cannot be read is not taken for "no condition".
    let odd = format!("/api/assets/{back}/purge?delete_file=true&only_binned=1");
    assert_eq!(call(&s, Method::DELETE, &odd, &confirm, None).await.status(), 400);
    assert!(kept.exists());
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
async fn a_ticket_is_in_no_log_line() {
    let log = log();
    let s = server(|c| c.server.api_token = TOKEN.into()).await;
    let (uuid, _) = media(&s, "a.mp4", b"abc").await;
    let url = ticket(&s, &uuid).await;
    let value = url.rsplit('/').next().unwrap().to_string();
    let with_token = [("X-Api-Token", TOKEN)];
    assert_eq!(s.get(&url).await.status(), 200);
    assert_eq!(call(&s, Method::GET, &format!("{url}?x={value}"), &[], None).await.status(), 200);
    assert_eq!(s.get(&format!("{url}x")).await.status(), 404);
    assert_eq!(call(&s, Method::PUT, &url, &[], None).await.status(), 401);
    assert_eq!(call(&s, Method::PUT, &url, &with_token, Some(json!({}))).await.status(), 405);
    let r = call(&s, Method::PUT, &url, &[("Origin", "https://evil.example")], None).await;
    assert_eq!(r.status(), 403);
    s.raw_request(&format!("GET {url}/../../x HTTP/1.1"), &format!("127.0.0.1:{}", s.port)).await;
    s.raw_request(&format!("GET {url} HTTP/1.1"), "evil.example").await;
    for _ in 0..35 {
        s.get(&format!("{url}x")).await;
    }

    let text = String::from_utf8_lossy(&log.lock()).into_owned();
    for line in ["path=/api/v2/play/…", "rejected SPA path traversal attempt: /api/v2/play/…", "too many wrong player tickets"] {
        assert!(text.contains(line), "the log is listened to: {line}");
    }
    let lines: Vec<&str> = text.lines().filter(|l| l.contains(&value)).collect();
    assert!(lines.is_empty(), "{lines:#?}");
}

/// Same bytes, same settings, same answer: unless a person asks for another look.
#[tokio::test]
async fn a_retry_overrules_the_verdict_on_the_file() {
    for path in ["/api/jobs/{id}/retry", "/api/jobs/retry-failed"] {
        let s = server(|_| {}).await;
        let (uuid, file) = (id(), s.watch_dir.join("a.mxf"));
        std::fs::write(&file, b"no media").unwrap();
        db::insert_processing(&s.pool, &uuid, 1, None, &file.to_string_lossy(), "a").await.unwrap();
        sqlx::query("UPDATE media_assets SET status = 'error', qc_verdict_key = 'k' WHERE uuid = ?1")
            .bind(&uuid)
            .execute(&*s.pool)
            .await
            .unwrap();
        let mut job = JobRecord::new(&file.to_string_lossy(), "a");
        job.uuid = Some(uuid.clone());
        let id = job.id.clone();
        s.jobs.push(job);
        s.jobs.transition(&id, JobPhase::Probing, None, |_| {}).unwrap();
        s.jobs.transition(&id, JobPhase::Failed, None, |_| {}).unwrap();
        let held = || async { db::find_by_uuid(&s.pool, &uuid).await.unwrap().unwrap().qc_verdict_key };
        assert_eq!(held().await.as_deref(), Some("k"));
        s.confirmed(Method::POST, &path.replace("{id}", &id), json!({})).await;
        assert!(!db::is_retry_suppressed(held().await.as_deref()), "{path}");
    }
}
