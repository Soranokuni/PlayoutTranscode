//! The stop/start lifecycle as seen over HTTP (T2-5).
//!
//! The state machine itself is unit-tested in `src/service_handle.rs`; these
//! pin the wire shape PlayOut and the web UI read, because `state` is the field
//! that tells a client the difference between "stopped" and "still stopping" —
//! a distinction the old `running` boolean could not express.

mod common;

#[tokio::test]
async fn service_status_reports_the_lifecycle_state() {
    let s = common::spawn_test_server().await;

    let status = s.get_json("/api/service/status").await;

    // The pre-existing field is unchanged. Clients that only read it keep
    // working.
    assert_eq!(
        status["running"], false,
        "a freshly spawned harness has no processing loop"
    );

    // Additive.
    assert_eq!(status["state"], "stopped");
    assert!(
        status["generation"].is_number(),
        "generation identifies the run: {}",
        status
    );
    assert_eq!(
        status["generation"], 0,
        "no run has started, so no generation has been issued"
    );
}

#[tokio::test]
async fn diagnostics_carries_the_same_state_string() {
    let s = common::spawn_test_server().await;

    let diag = s.get_json("/api/diagnostics").await;
    assert_eq!(diag["service"]["running"], false);
    assert_eq!(diag["service"]["state"], "stopped");
}

#[tokio::test]
async fn stopping_an_already_stopped_service_is_a_no_op() {
    let s = common::spawn_test_server().await;

    let response = s
        .post_json_confirmed("/api/service/stop", serde_json::json!({}))
        .await;
    assert_eq!(response.status(), 200);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["success"], true);
    assert_eq!(body["state"], "stopped");

    // And it must not have moved the state machine anywhere.
    let status = s.get_json("/api/service/status").await;
    assert_eq!(status["state"], "stopped");
    assert_eq!(status["generation"], 0);
}

#[tokio::test]
async fn a_start_that_cannot_run_reports_a_status_code_and_not_a_bare_200() {
    let s = common::spawn_test_server().await;

    let response = s.post_json("/api/service/start", serde_json::json!({})).await;
    // The harness has watch and target folders but no FFmpeg, so the start
    // fails at the toolchain check. Before T2-5 every one of these refusals was
    // a 200 carrying `success: false`, which a client could only distinguish by
    // parsing the body. Now the status code carries it: 503 for a missing
    // toolchain, 400 for unconfigured folders, 409 for a state-machine refusal.
    assert_eq!(response.status(), 503);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["success"], false);
    assert!(
        body["error"].as_str().unwrap().contains("FFmpeg toolchain"),
        "error should name the toolchain: {}",
        body
    );

    // A refused start must leave the state machine where it found it -- no
    // generation is burned and nothing is left in `Starting`.
    let status = s.get_json("/api/service/status").await;
    assert_eq!(status["state"], "stopped");
    assert_eq!(status["generation"], 0);
}

/// Start is refused for want of FFmpeg, and saving something unrelated does not
/// bring FFmpeg: the reason has to outlive the save.
#[tokio::test]
async fn a_failed_start_keeps_its_reason_until_it_is_fixed() {
    let s = common::spawn_test_server().await;
    let r = s.post_json("/api/service/start", serde_json::json!({})).await;
    assert_eq!(r.status(), 503, "this harness has no FFmpeg");

    let reason = |v: serde_json::Value| v["start_error"].as_str().unwrap_or("").to_string();
    let before = reason(s.get_json("/api/service/status").await);
    assert!(before.contains("FFmpeg"), "{before:?}");

    let r = s
        .put_json_confirmed("/api/config", serde_json::json!({"profile_a": {"crf": 20}}))
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(reason(s.get_json("/api/service/status").await), before);
    assert!(s.get_json("/api/health").await["ingest_error"].is_string());
}

/// The settings of the on-air limit are used the moment they are saved, and
/// nobody is told to restart processing for them.
#[tokio::test]
async fn the_on_air_settings_work_without_a_restart() {
    use serde_json::json;
    let s = common::spawn_test_server().await;
    let put = |v: serde_json::Value| s.put_json_confirmed("/api/config", json!({ "air_guard": v }));

    assert_eq!(s.get_json("/api/config").await["air_guard"]["cpu_percent"], 40);
    assert_eq!(put(json!({"cpu_percent": 4})).await.status(), 422);
    assert_eq!(put(json!({"cpu_percent": 101})).await.status(), 422);

    s.service_handle.air_guard.hint(
        playout_transcode::air_guard::HostHint { on_air: true, headroom: None },
        true,
    );
    assert_eq!(put(json!({"cpu_percent": 55})).await.status(), 200);
    let guard = s.get_json("/api/service/status").await["air_guard"].clone();
    assert_eq!((&guard["mode"], &guard["cpu_percent"]), (&json!("guarded"), &json!(55)));

    assert_eq!(put(json!({"enabled": false})).await.status(), 200);
    let guard = s.get_json("/api/v2/health").await["air_guard"].clone();
    assert_eq!((&guard["mode"], &guard["enabled"]), (&json!("normal"), &json!(false)));
}
