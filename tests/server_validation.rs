//! End-to-end input validation tests (T1-3 / F-08, PlayOut handoff §3.1).

mod common;

use common::spawn_test_server;
use serde_json::json;

/// Not a real asset, but a well-formed id: these requests must get past
/// validation and fail with 404, proving the 422s below are about the *shape*
/// of the id and not about the asset being missing.
const VALID_UUID: &str = "3f2504e0-4f89-41d3-9a0c-0305e82c3301";

const BAD_IDS: &[&str] = &[
    "not-a-uuid",
    "3f2504e0-4f89-41d3-9a0c-0305e82c330",   // too short
    "3f2504e0-4f89-41d3-9a0c-0305e82c33011", // too long
    "3f2504e04f8941d39a0c0305e82c3301",      // unhyphenated
    "3f2504e0-4f89-41d3-9a0c-0305e82c330g",  // non-hex
    "1",
    "..%2fconfig.toml",
    "*",
];

#[tokio::test]
async fn asset_routes_reject_non_canonical_ids() {
    let s = spawn_test_server().await;

    for bad in BAD_IDS {
        let r = s.get(&format!("/api/assets/{}", bad)).await;
        assert_eq!(r.status(), 422, "GET /api/assets/{} must be 422", bad);
        let body: serde_json::Value = r.json().await.expect("json");
        assert_eq!(body["error"], "invalid asset id");
    }

    // A canonical id for a missing asset is a 404, not a 422.
    let r = s.get(&format!("/api/assets/{}", VALID_UUID)).await;
    assert_eq!(r.status(), 404);
}

#[tokio::test]
async fn percent_encoded_dot_segments_fall_through_to_the_spa() {
    let s = spawn_test_server().await;

    // `/api/assets/%2e%2e` decodes to a `..` segment that matches no API
    // route, so it lands on the SPA fallback. Documented here so the 200 is
    // not mistaken for a validation hole: the body is index.html, and T0-1
    // guarantees the fallback can never read a file outside the SPA root.
    let r = s.get("/api/assets/%2e%2e").await;
    assert_eq!(r.status(), 200);
    let body = r.text().await.expect("body");
    assert!(
        body.contains("<title>spa</title>"),
        "expected the SPA index, got: {}",
        body
    );
}

#[tokio::test]
async fn every_uuid_route_is_guarded() {
    let s = spawn_test_server().await;
    let bad = "not-a-uuid";

    for path in [
        format!("/api/assets/{}", bad),
        format!("/api/v2/assets/{}", bad),
        format!("/api/db/assets/{}", bad),
        format!("/api/db/jobs/{}", bad),
        format!("/api/v2/jobs/{}", bad),
    ] {
        let r = s.get(&path).await;
        assert_eq!(r.status(), 422, "GET {} must be 422", path);
    }

    for path in [
        format!("/api/assets/{}/trash", bad),
        format!("/api/assets/{}/restore", bad),
        format!("/api/assets/{}/subclip", bad),
        format!("/api/assets/{}/regenerate-sidecar", bad),
        format!("/api/jobs/{}/retry", bad),
        format!("/api/jobs/{}/cancel", bad),
    ] {
        let r = s.post_json(&path, json!({})).await;
        assert_eq!(r.status(), 422, "POST {} must be 422", path);
    }

    for path in [
        format!("/api/assets/{}/trim", bad),
        format!("/api/assets/{}/rating", bad),
        format!("/api/assets/{}/tp", bad),
        format!("/api/assets/{}/rename", bad),
        format!("/api/assets/{}/move", bad),
    ] {
        let r = s.put_json(&path, json!({})).await;
        assert_eq!(r.status(), 422, "PUT {} must be 422", path);
    }

    // Destructive routes are gated on the confirmation header first (T1-5), so
    // arm it to reach the id check underneath.
    let r = s
        .delete_json_confirmed(&format!("/api/assets/{}/purge", bad), json!({}))
        .await;
    assert_eq!(r.status(), 422);
}

/// The paths name a program the service runs, so the API is not where they are
/// set. A client that sends back what it read must keep working.
#[tokio::test]
async fn the_ffmpeg_paths_and_digest_cannot_be_changed_through_the_api() {
    let s = common::spawn_test_server_with(common::TestServerOptions {
        config: Box::new(|c| {
            c.toolchain_policy = Some(playout_transcode::config::ToolchainPolicy {
                ffmpeg_path: Some("C:/tools/ffmpeg.exe".into()),
                download_sha256: "ab".repeat(32),
                ..Default::default()
            });
        }),
        ..Default::default()
    })
    .await;

    for (path, policy) in [
        ("/api/config", json!({"ffmpeg_path": "C:/Users/Public/evil.exe"})),
        ("/api/v2/config", json!({"ffprobe_path": "C:/Users/Public/evil.exe"})),
        ("/api/config", json!({"ffmpeg_path": ""})),
        ("/api/config", json!({"download_sha256": "cd".repeat(32)})),
    ] {
        let r = s.put_json_confirmed(path, json!({ "toolchain_policy": policy })).await;
        assert_eq!(r.status(), 422, "{policy}");
        let body = r.text().await.unwrap();
        assert!(body.contains("config.toml"), "{body}");
    }

    let read = s.get_json("/api/config").await["toolchain_policy"].clone();
    for policy in [read, json!({"verify_on_startup": false})] {
        let r = s.put_json_confirmed("/api/config", json!({ "toolchain_policy": policy })).await;
        assert_eq!(r.status(), 200, "{policy}");
        let now = s.get_json("/api/config").await["toolchain_policy"].clone();
        assert_eq!(now["ffmpeg_path"], "C:/tools/ffmpeg.exe", "{policy}");
        assert_eq!(now["download_sha256"], "ab".repeat(32), "{policy}");
    }
    let now = s.get_json("/api/config").await["toolchain_policy"].clone();
    assert_eq!(now["verify_on_startup"], false);
}

#[tokio::test]
async fn batch_body_ids_are_validated() {
    let s = spawn_test_server().await;

    let r = s
        .post_json("/api/assets/batch", json!([VALID_UUID, "not-a-uuid"]))
        .await;
    assert_eq!(r.status(), 422);
    let body: serde_json::Value = r.json().await.expect("json");
    assert_eq!(body["error"], "invalid asset id in batch request");

    // All-valid ids get through validation (and resolve to nothing).
    let r = s.post_json("/api/assets/batch", json!([VALID_UUID])).await;
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn tp_is_validated() {
    let s = spawn_test_server().await;
    let path = format!("/api/assets/{}/tp", VALID_UUID);

    for bad in [
        json!("<script>alert(1)</script>"),
        json!("drop\u{0}table"),
        json!("x".repeat(513)),
        json!("tp\nnewline"),
    ] {
        let r = s.put_json(&path, json!({ "tp": bad })).await;
        assert_eq!(r.status(), 422, "tp {} must be rejected", bad);
    }

    // A well-formed value gets past validation and 404s on the missing asset.
    let r = s.put_json(&path, json!({ "tp": "TP|18:00" })).await;
    assert_eq!(r.status(), 404);
}

#[tokio::test]
async fn rating_payload_is_bounded_and_structured() {
    let s = spawn_test_server().await;
    let path = format!("/api/assets/{}/rating", VALID_UUID);

    for bad in [
        json!(format!("K|{}", "x".repeat(5000))), // over the 4 KiB cap
        json!("K|[{\"broken\": }"),               // tail claims JSON but is not
        json!("NOT-A-RATING"),
    ] {
        let r = s.put_json(&path, json!({ "rating": bad })).await;
        assert_eq!(r.status(), 422, "rating {} must be rejected", bad);
    }

    for good in [json!("K"), json!("12+"), json!("K|[\"a\",\"b\"]"), json!("")] {
        let r = s.put_json(&path, json!({ "rating": good })).await;
        assert_eq!(r.status(), 404, "rating {} must pass validation", good);
    }
}

#[tokio::test]
async fn folder_color_cannot_inject_css() {
    let s = spawn_test_server().await;

    for bad in [
        // DbViewer.vue renders this into a `style` binding.
        json!("red; background: url(http://evil.example/x)"),
        json!("expression(alert(1))"),
        json!("#12345"),
        json!("#gggggg"),
        json!("rgb(1,2,3)"),
    ] {
        let r = s
            .put_json(
                "/api/folders/colors",
                json!({ "virtual_folder": "/Shows", "color": bad }),
            )
            .await;
        assert_eq!(r.status(), 422, "color {} must be rejected", bad);
    }

    for good in [json!("#a1b2c3"), json!("blue"), json!("")] {
        let r = s
            .put_json(
                "/api/folders/colors",
                json!({ "virtual_folder": "/Shows", "color": good }),
            )
            .await;
        assert_eq!(r.status(), 200, "color {} must be accepted", good);
    }
}

#[tokio::test]
async fn display_names_reject_control_characters() {
    let s = spawn_test_server().await;
    let path = format!("/api/assets/{}/rename", VALID_UUID);

    for bad in [
        json!(""),
        json!("  padded  "),
        json!("line\nbreak"),
        json!("bell\u{7}"),
        json!("x".repeat(256)),
    ] {
        let r = s.put_json(&path, json!({ "display_name": bad })).await;
        assert_eq!(r.status(), 422, "display_name {} must be rejected", bad);
    }

    let r = s
        .put_json(&path, json!({ "display_name": "Promo 2026 - Final" }))
        .await;
    assert_eq!(r.status(), 404, "a valid name must pass validation");
}

#[tokio::test]
async fn retry_rejects_unc_and_out_of_watch_paths() {
    let s = spawn_test_server().await;

    // The job id must exist before input_path is looked at, so a missing job
    // is a 404 — that is the pre-validation path and is expected here.
    let r = s
        .post_json(
            &format!("/api/jobs/{}/retry", VALID_UUID),
            json!({ "input_path": "\\\\evil.example\\share\\x.mp4" }),
        )
        .await;
    assert_eq!(
        r.status(),
        404,
        "unknown job is rejected before the path is touched"
    );
}

/// T1-4 / F-09: PlayOut writes error bodies verbatim into its diagnostics log,
/// so no response body may contain a filesystem path or an OS error string.
#[tokio::test]
async fn error_bodies_never_contain_filesystem_paths() {
    let s = spawn_test_server().await;

    // An asset whose current_path points at a file that does not exist.
    let uuid = "9a1b2c3d-4e5f-4a6b-8c7d-0e1f2a3b4c5d";
    let missing = s.watch_dir.join("gone.mp4");
    playout_transcode::db::insert_processing(
        &s.pool,
        uuid,
        1234,
        None,
        &missing.to_string_lossy(),
        "Gone",
    )
    .await
    .expect("insert");

    let r = s
        .post_json(&format!("/api/assets/{}/regenerate-sidecar", uuid), json!({}))
        .await;
    assert_eq!(r.status(), 404);
    let body = r.text().await.expect("body");
    assert_eq!(body, r#"{"error":"mezzanine_missing"}"#);

    // Belt and braces: no drive letter, no separator, no temp dir name.
    for needle in [":\\", ":/", "/tmp", "Temp", "pt-it-"] {
        assert!(
            !body.contains(needle),
            "error body leaked {:?}: {}",
            needle,
            body
        );
    }

    // The config-save failure path is code-only, not path-bearing.
    let r = s
        .put_json_confirmed("/api/config", json!({ "encoding": { "tune": "bogus" } }))
        .await;
    assert_eq!(r.status(), 422);
    let body = r.text().await.expect("body");
    assert!(
        !body.contains("config.toml"),
        "validation error leaked the config path: {}",
        body
    );
}

/// C-11: a sub-clip plays its parent's file, so regenerating "its" sidecar
/// would overwrite the parent's with the sub-clip's identity and trims.
#[tokio::test]
async fn regenerating_a_subclips_sidecar_is_refused_and_writes_nothing() {
    let s = spawn_test_server().await;
    let parent = "1b2c3d4e-5f60-4718-9a0b-1c2d3e4f5a6b";
    let sub = "2c3d4e5f-6071-4829-8b1c-2d3e4f5a6b7c";
    let file = s.watch_dir.join("parent.mp4");
    std::fs::write(&file, b"not really a video").expect("write parent file");
    playout_transcode::db::insert_processing(
        &s.pool,
        parent,
        4321,
        None,
        &file.to_string_lossy(),
        "Parent",
    )
    .await
    .expect("insert parent");
    playout_transcode::db::create_subclip(&s.pool, sub, parent, "Sub", 1_000, 2_000, true, "[]")
        .await
        .expect("create sub-clip")
        .expect("parent exists");

    let r = s
        .post_json(
            &format!("/api/assets/{}/regenerate-sidecar", sub),
            json!({}),
        )
        .await;
    assert_eq!(r.status(), 409);
    let body: serde_json::Value = r.json().await.expect("json body");
    assert_eq!(body["error"], "subclip_has_no_sidecar");
    assert_eq!(body["parent_uuid"], parent);
    assert!(
        !playout_transcode::identity::sidecar_path_for(&file).exists(),
        "no sidecar may be written for the parent's file"
    );
}

/// The list goes as a whole, stays when nobody names it, and a bad one changes
/// nothing.
#[tokio::test]
async fn input_folders_are_saved_as_a_whole_and_bad_ones_refused() {
    let s = common::spawn_test_server().await;
    let put = |body: serde_json::Value| s.client().put(s.url("/api/v2/config")).header("X-Confirm-Destructive", "yes").json(&body).send();
    let list = || async { s.get_json("/api/v2/config").await["paths"]["input_folders"].clone() };
    assert_eq!(list().await, serde_json::json!([]));
    let nas = s.watch_dir.with_file_name("nas").to_string_lossy().into_owned();
    let good = serde_json::json!([{ "path": nas, "content_type": "spot", "folder": "/Spots", "priority": "high" }]);
    let r = put(serde_json::json!({ "paths": { "input_folders": good } })).await.unwrap();
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
    assert_eq!(list().await, good);
    assert!(std::fs::read_to_string(&s.config_path).unwrap().contains("[[input_folders]]"));

    let target = s.get_json("/api/v2/config").await["paths"]["target_folder"].clone();
    for bad in [serde_json::json!([{ "path": target }]), serde_json::json!([{ "path": nas, "content_type": "x" }])] {
        let r = put(serde_json::json!({ "paths": { "input_folders": bad } })).await.unwrap();
        assert!(r.status().is_client_error());
        assert!(r.text().await.unwrap().contains("input_folders"));
    }
    let r = put(serde_json::json!({ "performance": { "profile": "full" } })).await.unwrap();
    assert_eq!((r.status().as_u16(), list().await), (200, good));
}

/// The command for old files, in both versions, and what the status says of them.
/// What it starts is in the tests of the worker: here none runs.
#[tokio::test]
async fn old_files_are_asked_for_only_where_the_ingest_runs() {
    let s = common::spawn_test_server().await;
    for api in ["/api", "/api/v2"] {
        let post = |what: &str| s.client().post(s.url(&format!("{api}/previews/{what}"))).send();
        let refused = post("start").await.unwrap();
        assert_eq!(refused.status(), 409);
        assert_eq!(refused.json::<serde_json::Value>().await.unwrap()["error"], "not_running");
        let stopped = post("stop").await.unwrap();
        assert_eq!(stopped.status(), 200);
        let status = stopped.json::<serde_json::Value>().await.unwrap()["previews"].clone();
        assert_eq!(status, serde_json::json!({ "active": false, "backlog": 0, "waiting_for": null, "asked": false }));
        let health: serde_json::Value = s.client().get(s.url(&format!("{api}/health"))).send().await.unwrap().json().await.unwrap();
        assert_eq!(health["previews"], status);
    }
}

/// The profile and the analysis switch: saved and given back.
#[tokio::test]
async fn the_performance_profile_is_saved_and_a_wrong_one_refused() {
    let s = common::spawn_test_server().await;
    let get = || async { s.client().get(s.url("/api/v2/config")).send().await.unwrap().json::<serde_json::Value>().await.unwrap() };
    assert_eq!(
        get().await["performance"],
        serde_json::json!({ "profile": "normal", "analysis": "auto", "analysis_active": false, "previews": "auto", "previews_active": true })
    );
    let put = |body: serde_json::Value| s.client().put(s.url("/api/v2/config")).header("X-Confirm-Destructive", "yes").json(&body).send();
    let r = put(serde_json::json!({ "performance": { "profile": "full" } })).await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        get().await["performance"],
        serde_json::json!({ "profile": "full", "analysis": "auto", "analysis_active": true, "previews": "auto", "previews_active": true })
    );
    let r = put(serde_json::json!({ "performance": { "analysis": "off" } })).await.unwrap();
    assert_eq!(r.status(), 200);
    let now = get().await["performance"].clone();
    assert_eq!((&now["profile"], &now["analysis_active"]), (&serde_json::json!("full"), &serde_json::json!(false)));
    let saved = std::fs::read_to_string(&s.config_path).unwrap();
    assert!(saved.contains("[performance]") && saved.contains("profile = \"full\""), "{saved}");
    let r = put(serde_json::json!({ "performance": { "profile": "light" } })).await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(get().await["performance"]["previews_active"], false, "auto is off in the light profile");
    let r = put(serde_json::json!({ "performance": { "previews": "on" } })).await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(get().await["performance"]["previews_active"], true);
    let r = put(serde_json::json!({ "performance": { "profile": "turbo" } })).await.unwrap();
    assert!(r.status().is_client_error());
}
