//! The operator's housekeeping surface: dismissing job records, removing and
//! deleting assets, and overriding a recorded QC verdict.
//!
//! The distinction these tests defend is the one an operator actually cares
//! about — what survives each kind of "delete":
//!
//! | Action                  | job record | registry row | media file |
//! |-------------------------|------------|--------------|------------|
//! | dismiss job             | gone       | kept         | kept       |
//! | remove from library     | kept       | recycle bin  | kept       |
//! | delete, keep media      | kept       | gone         | kept       |
//! | delete, and the media   | kept       | gone         | gone       |

mod common;

use common::spawn_test_server;
use playout_transcode::db;

/// A published, airable asset with its mezzanine on disk.
async fn ready_asset(s: &common::TestServer, uuid: &str, sha: &str, file: &std::path::Path) {
    std::fs::write(file, b"not really an mp4, but it is a file").unwrap();
    db::insert_processing(&s.pool, uuid, 4242, Some(sha), "D:/w/src.mxf", uuid)
        .await
        .unwrap();
    db::mark_ready(
        &s.pool,
        uuid,
        &file.to_string_lossy(),
        1_000,
        true,
        25.0,
        25,
        1,
        25,
        50,
        0,
        &[],
        "[0]",
        None,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn dismissing_a_job_clears_the_record_and_nothing_else() {
    let s = spawn_test_server().await;

    // A finished job the operator wants off their screen.
    let mut job = playout_transcode::jobs::JobRecord::new("D:/w/bad.mxf", "ProfileA");
    let _ = job.transition_to(playout_transcode::jobs::JobPhase::Probing, None);
    let _ = job.transition_to(playout_transcode::jobs::JobPhase::Failed, None);
    let id = job.id.clone();
    s.jobs.push(job);

    let r = s
        .client()
        .delete(s.url(&format!("/api/jobs/{}", id)))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "no confirmation header: an × must just work");

    let listed: Vec<serde_json::Value> = s
        .client()
        .get(s.url("/api/jobs"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !listed.iter().any(|j| j["id"] == id.as_str()),
        "the record is gone from the queue"
    );

    // Gone for good: it must not come back from the durable table on restart.
    let rows: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM transcode_jobs WHERE id = ?1")
        .bind(&id)
        .fetch_one(&*s.pool)
        .await
        .unwrap();
    assert_eq!(rows.0, 0);

    // And a second dismiss of the same id is a clean 404, not a 500.
    let again = s
        .client()
        .delete(s.url(&format!("/api/jobs/{}", id)))
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), 404);
}

/// Dismissing a running job would leave an encoder with nothing tracking it.
#[tokio::test]
async fn a_running_job_cannot_be_dismissed_over_the_wire() {
    let s = spawn_test_server().await;

    let mut job = playout_transcode::jobs::JobRecord::new("D:/w/live.mxf", "ProfileA");
    let _ = job.transition_to(playout_transcode::jobs::JobPhase::Probing, None);
    let _ = job.transition_to(playout_transcode::jobs::JobPhase::Planned, None);
    let _ = job.transition_to(playout_transcode::jobs::JobPhase::Encoding, None);
    let id = job.id.clone();
    s.jobs.push(job);

    let r = s
        .client()
        .delete(s.url(&format!("/api/jobs/{}", id)))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409);
    let body: serde_json::Value = r.json().await.unwrap();
    assert!(
        body["detail"].as_str().unwrap_or("").contains("Cancel it first"),
        "the refusal must say what to do instead: {}",
        body
    );
    assert!(s.jobs.get(&id).is_some(), "and the job stays on the queue");
}

#[tokio::test]
async fn clear_all_takes_the_failed_ones_and_spares_the_rest() {
    let s = spawn_test_server().await;

    for _ in 0..3 {
        let mut j = playout_transcode::jobs::JobRecord::new("D:/w/bad.mxf", "ProfileA");
        let _ = j.transition_to(playout_transcode::jobs::JobPhase::Probing, None);
        let _ = j.transition_to(playout_transcode::jobs::JobPhase::Failed, None);
        s.jobs.push(j);
    }
    let mut running = playout_transcode::jobs::JobRecord::new("D:/w/live.mxf", "ProfileA");
    let _ = running.transition_to(playout_transcode::jobs::JobPhase::Probing, None);
    let _ = running.transition_to(playout_transcode::jobs::JobPhase::Planned, None);
    let _ = running.transition_to(playout_transcode::jobs::JobPhase::Encoding, None);
    let running_id = running.id.clone();
    s.jobs.push(running);

    let r = s
        .client()
        .delete(s.url("/api/jobs/finished?state=failed"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let body: serde_json::Value = r.json().await.unwrap();
    assert_eq!(body["dismissed"], 3);

    assert!(
        s.jobs.get(&running_id).is_some(),
        "a bulk clear must never take a running encode"
    );

    // An unknown state is a 422, not a silent no-op that looks like success.
    let bad = s
        .client()
        .delete(s.url("/api/jobs/finished?state=banana"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 422);
}

#[tokio::test]
async fn delete_can_keep_the_media_file_or_take_it() {
    let s = spawn_test_server().await;
    let media = s.target_dir.join("videos");
    std::fs::create_dir_all(&media).unwrap();

    // 1. Delete the row, keep the file.
    let keep = media.join("keep.mp4");
    ready_asset(&s, "11111111-1111-4111-8111-111111111111", "aa", &keep).await;
    let r = s
        .client()
        .delete(s.url("/api/assets/11111111-1111-4111-8111-111111111111/purge?delete_file=false"))
        .header("X-Confirm-Destructive", "yes")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(
        db::find_by_uuid_raw(&s.pool, "11111111-1111-4111-8111-111111111111")
            .await
            .unwrap()
            .is_none(),
        "the row goes"
    );
    assert!(keep.exists(), "and the media file stays");

    // 2. Delete the row and the file.
    let nuke = media.join("nuke.mp4");
    ready_asset(&s, "22222222-2222-4222-8222-222222222222", "bb", &nuke).await;
    let r = s
        .client()
        .delete(s.url("/api/assets/22222222-2222-4222-8222-222222222222/purge?delete_file=true"))
        .header("X-Confirm-Destructive", "yes")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let body: serde_json::Value = r.json().await.unwrap();
    assert_eq!(body["media_removed"], true);
    assert!(!nuke.exists(), "the media file goes too");
}

/// The reference count is not the caller's to override. A file a sub-clip still
/// plays survives `delete_file=true`, and the response says why rather than
/// reporting a deletion that did not happen.
#[tokio::test]
async fn a_file_a_subclip_still_plays_is_never_deleted() {
    let s = spawn_test_server().await;
    let media = s.target_dir.join("videos");
    std::fs::create_dir_all(&media).unwrap();
    let shared = media.join("shared.mp4");

    let parent = "33333333-3333-4333-8333-333333333333";
    ready_asset(&s, parent, "cc", &shared).await;
    db::create_subclip(&s.pool, "44444444-4444-4444-8444-444444444444", parent, "Cut", 100, 500, true, "[]")
        .await
        .unwrap()
        .expect("sub-clip");

    let r = s
        .client()
        .delete(s.url(&format!("/api/assets/{}/purge?delete_file=true", parent)))
        .header("X-Confirm-Destructive", "yes")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let body: serde_json::Value = r.json().await.unwrap();
    assert_eq!(body["media_removed"], false);
    assert!(shared.exists(), "the sub-clip would have nothing to play");
    let warnings = body["warnings"].as_array().cloned().unwrap_or_default();
    assert!(
        warnings.iter().any(|w| w.as_str().unwrap_or("").contains("reference")),
        "the response must say why the file was kept: {}",
        body
    );
}

/// Purge is destructive and stays behind the confirmation header, whatever the
/// new query parameter says.
#[tokio::test]
async fn the_delete_file_parameter_does_not_bypass_confirmation() {
    let s = spawn_test_server().await;
    let r = s
        .client()
        .delete(s.url("/api/assets/55555555-5555-4555-8555-555555555555/purge?delete_file=false"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 428);
}

#[tokio::test]
async fn clearing_a_verdict_lets_the_service_reconsider_the_media() {
    let s = spawn_test_server().await;
    let uuid = "66666666-6666-4666-8666-666666666666";

    db::insert_processing(&s.pool, uuid, 99, Some("dd"), "D:/w/bad.ts", "Bad")
        .await
        .unwrap();
    db::mark_ready(
        &s.pool,
        uuid,
        "D:/media/bad.mp4",
        40_000,
        false,
        25.0,
        25,
        1,
        1000,
        50,
        0,
        &["duration_delta_exceeded".to_string()],
        "[0,2000]",
        Some("settings-now"),
    )
    .await
    .unwrap();

    // While the verdict stands, the service skips this media.
    assert!(
        db::find_reproducible_qc_failure(&s.pool, "settings-now", "dd")
            .await
            .unwrap()
            .is_some()
    );
    let held = |d: serde_json::Value| d["metrics"]["permanently_failed_assets"].clone();
    assert_eq!(held(s.get_json("/api/v2/diagnostics").await), 1);

    let r = s
        .client()
        .post(s.url(&format!("/api/assets/{}/clear-verdict", uuid)))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.json::<serde_json::Value>().await.unwrap()["cleared"], true);

    // Now it will be examined again.
    assert!(
        db::find_reproducible_qc_failure(&s.pool, "settings-now", "dd")
            .await
            .unwrap()
            .is_none(),
        "clearing the verdict must actually release the media"
    );
    // W-5. And diagnostics stops counting it as held back.
    assert_eq!(held(s.get_json("/api/v2/diagnostics").await), 0);

    // Clearing twice is honest about having done nothing the second time.
    let again = s
        .client()
        .post(s.url(&format!("/api/assets/{}/clear-verdict", uuid)))
        .send()
        .await
        .unwrap();
    assert_eq!(again.json::<serde_json::Value>().await.unwrap()["cleared"], false);
}

/// W-5. A `ready` asset with no keyframe evidence stays `ready` -- demoting on
/// an environmental scan failure would pull it off air -- but it is counted.
#[tokio::test]
async fn diagnostics_counts_ready_assets_with_no_keyframe_evidence() {
    let s = spawn_test_server().await;
    sqlx::query(
        "INSERT INTO media_assets
           (uuid, fingerprint, current_path, duration_ms, status, mezzanine_ok,
            keyframe_offsets_json)
         VALUES
           ('77777777-7777-4777-8777-777777777771', 1, 'D:/m/a.mp4', 400, 'ready', 1, '[]'),
           ('77777777-7777-4777-8777-777777777772', 2, 'D:/m/b.mp4', 400, 'ready', 1, '[0]'),
           ('77777777-7777-4777-8777-777777777773', 3, 'D:/m/c.mp4', 400, 'error', 0, '[]')",
    )
    .execute(&*s.pool)
    .await
    .unwrap();

    let diag = s.get_json("/api/v2/diagnostics").await;
    assert_eq!(
        diag["metrics"]["unverified_keyframe_assets"], 1,
        "only the ready one with an empty list: {}",
        diag["metrics"]
    );
}

/// Handoff #1: an operator's cancel is remembered for that exact file, and a
/// retry -- the answer to the held record -- forgets it again.
#[tokio::test]
async fn a_cancel_is_remembered_and_a_retry_forgets_it() {
    use playout_transcode::jobs::{JobPhase, JobRecord};
    let s = spawn_test_server().await;
    let src = s.watch_dir.join("cancel-me.mxf");
    std::fs::write(&src, b"source bytes").unwrap();
    let path = src.to_string_lossy().into_owned();
    let meta = std::fs::metadata(&src).unwrap();
    let mtime = meta
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let job = JobRecord::new(&path, "pending");
    let id = job.id.clone();
    s.jobs.push(job);
    let r = s
        .post_json(&format!("/api/jobs/{id}/cancel"), serde_json::json!({}))
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(
        db::check_cancel_hold(&s.pool, &path, meta.len(), mtime)
            .await
            .unwrap(),
        db::CancelHold::Ask
    );

    // The next start's held record, retried from the UI. The service is not
    // running, so the dispatch itself is refused -- the cancel is forgotten
    // either way, because the operator has answered.
    db::record_cancelled_source(&s.pool, &path, meta.len(), mtime)
        .await
        .unwrap();
    let mut held = JobRecord::new(&path, "pending");
    held.transition_to(JobPhase::Skipped, None).unwrap();
    held.error_category = Some("held_after_cancel".into());
    let held_id = held.id.clone();
    s.jobs.push(held);
    let _ = s
        .post_json(&format!("/api/jobs/{held_id}/retry"), serde_json::json!({}))
        .await;
    assert_eq!(
        db::check_cancel_hold(&s.pool, &path, meta.len(), mtime)
            .await
            .unwrap(),
        db::CancelHold::None
    );
}

/// Retry of a file whose clip is in the recycle bin holds from the click: the
/// job can wait for a slot, and what it remembers ends with the process.
#[tokio::test]
async fn a_retry_out_of_the_recycle_bin_outlives_a_restart() {
    use playout_transcode::db;
    use playout_transcode::jobs::{JobPhase, JobRecord};
    let s = spawn_test_server().await;
    let src = s.watch_dir.join("binned.mov");
    std::fs::write(&src, b"not media").unwrap();
    let path = src.to_string_lossy().into_owned();
    let clip = "55555555-5555-4555-8555-555555555555";
    db::insert_processing(&s.pool, clip, 7, Some("aa"), &path, "Clip").await.unwrap();
    db::trash_asset(&s.pool, clip).await.unwrap();
    let held = || db::check_bin_hold(&s.pool, 7, "aa", None, false);
    assert_eq!(held().await.unwrap().map(|h| h.uuid).as_deref(), Some(clip));

    let mut job = JobRecord::new(&path, "pending");
    job.transition_to(JobPhase::Skipped, None).unwrap();
    job.error_category = Some("in_recycle_bin".into());
    job.uuid = Some(clip.into());
    let id = job.id.clone();
    s.jobs.push(job);
    let _ = s.post_json(&format!("/api/jobs/{id}/retry"), serde_json::json!({})).await;
    assert_eq!(held().await.unwrap(), None);
}

/// A job that waits for a slot, as the dispatcher leaves it.
async fn waiting_job(s: &common::TestServer, path: &str) -> String {
    let job = playout_transcode::jobs::JobRecord::new(path, "pending");
    let id = job.id.clone();
    s.jobs.push_waiting(job);
    let (slots, of) = (s.service_handle.slots.clone(), id.clone());
    tokio::spawn(async move {
        let _slot = slots.acquire(&of, Default::default()).await;
        std::future::pending::<()>().await
    });
    while !s.service_handle.slots.order().contains(&id) {
        tokio::task::yield_now().await;
    }
    id
}

/// Every route of the queue, as the web UI uses it. The pause is on disk
/// before it is confirmed; `startup_bind` restarts the program.
#[tokio::test]
async fn the_queue_can_be_paused_and_a_waiting_job_moved() {
    let s = spawn_test_server().await;
    let send = |method: reqwest::Method, path: &str, body: serde_json::Value| {
        let r = s.client().request(method, s.url(path)).json(&body).send();
        async move {
            let r = r.await.unwrap();
            (r.status().as_u16(), r.json::<serde_json::Value>().await.unwrap())
        }
    };
    let (get, put, post) = (reqwest::Method::GET, reqwest::Method::PUT, reqwest::Method::POST);
    let none = serde_json::json!(null);

    // Nothing starts: the ingest of this server is off, so there is no slot.
    let (a, b) = (waiting_job(&s, "D:/w/a.mxf").await, waiting_job(&s, "D:/w/b.mxf").await);
    let (_, q) = send(get.clone(), "/api/v2/queue", none.clone()).await;
    assert_eq!((&q["paused"], &q["waiting"]), (&serde_json::json!(false), &serde_json::json!(2)));
    assert_eq!(q["order"], serde_json::json!([a, b]));

    let (code, first) = send(post.clone(), "/api/v2/queue/pause", none.clone()).await;
    assert_eq!((code, &first["queue"]["paused"]), (200, &serde_json::json!(true)));
    let saved = playout_transcode::db::meta_get(&s.pool, playout_transcode::db::META_QUEUE_PAUSED)
        .await
        .unwrap();
    assert_eq!(saved.as_deref(), first["queue"]["paused_since"].as_str());
    let (_, again) = send(post.clone(), "/api/queue/pause", none.clone()).await;
    assert_eq!(again["queue"]["paused_since"], first["queue"]["paused_since"], "since the first");
    let (_, status) = send(get.clone(), "/api/service/status", none.clone()).await;
    assert_eq!(status["queue"]["paused"], true);

    let path = |id: &str| format!("/api/v2/jobs/{id}/priority");
    let to = |p: &str| serde_json::json!({ "priority": p });
    let (code, _) = send(put.clone(), &path(&b), to("high")).await;
    assert_eq!(code, 200);
    let (_, q) = send(get.clone(), "/api/v2/queue", none.clone()).await;
    assert_eq!(q["order"], serde_json::json!([b, a]));
    let (_, job) = send(get.clone(), &format!("/api/v2/jobs/{b}"), none.clone()).await;
    assert_eq!(job["priority"], "high");
    let (_, job) = send(get.clone(), &format!("/api/v2/jobs/{a}"), none.clone()).await;
    assert!(job.get("priority").is_none(), "as before for a job nobody touched");

    // Refused: no such job, one that does not wait, a word that is none.
    assert_eq!(send(put.clone(), &path("3f2504e0-4f89-41d3-9a0c-0305e82c3301"), to("now")).await.0, 404);
    let done = playout_transcode::jobs::JobRecord::new("D:/w/c.mxf", "ProfileA");
    let done_id = done.id.clone();
    s.jobs.push(done);
    assert_eq!(send(put.clone(), &path(&done_id), to("now")).await.0, 409);
    let r = s.client().put(s.url(&path(&a))).json(&to("fastest")).send().await.unwrap();
    assert_eq!(r.status(), 422);

    // A cancelled file does not wait any more, though nothing runs.
    let (code, _) = send(post.clone(), &format!("/api/jobs/{b}/cancel"), none.clone()).await;
    assert_eq!(code, 200);
    let (_, q) = send(get.clone(), "/api/v2/queue", none.clone()).await;
    assert_eq!(q["order"], serde_json::json!([a]));
    let (_, job) = send(get.clone(), &format!("/api/v2/jobs/{b}"), none.clone()).await;
    assert_eq!((&job["state"], job.get("priority")), (&serde_json::json!("Cancelled"), None));

    let (_, q) = send(post, "/api/v2/queue/resume", none).await;
    assert_eq!((&q["queue"]["paused"], &q["queue"]["paused_since"]), (&serde_json::json!(false), &serde_json::json!(null)));

    // Not saved, not done.
    s.pool.close().await;
    let r = s.client().post(s.url("/api/v2/queue/pause")).send().await.unwrap();
    assert_eq!(r.status(), 500);
    assert!(s.service_handle.slots.paused_since().is_none());
}
