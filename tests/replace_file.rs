//! Another file for an asset (C-17), through the API and on real files: what
//! follows the asset, what goes with the file, and that the registry and the
//! sidecars agree whatever happens at the same moment.

mod common;

use common::{insert_ready_asset, spawn_test_server_with, TestServer, TestServerOptions};
use playout_transcode::{db, identity, replace};
use reqwest::Method;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

async fn server() -> TestServer {
    let config = Box::new(|c: &mut playout_transcode::config::AppConfig| c.ingestion.replace_file = true);
    spawn_test_server_with(TestServerOptions { config, ..Default::default() }).await
}

struct Clip {
    uuid: String,
    file: PathBuf,
}

/// A published asset with its file and its sidecar.
async fn clip(s: &TestServer, name: &str, ms: i64, fps: (i64, i64)) -> Clip {
    let file = s.target_dir.join("videos").join(format!("{name}.mp4"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, name).unwrap();
    let uuid = uuid::Uuid::new_v4().to_string();
    let print = name.bytes().fold(7i64, |n, b| n * 31 + i64::from(b));
    insert_ready_asset(&s.pool, &uuid, print, &file, name).await;
    db::set_source_sha256(&s.pool, &uuid, &format!("sha-{name}")).await.unwrap();
    let (rate, path) = (fps.0 as f64 / fps.1 as f64, file.to_string_lossy().into_owned());
    let frames = ms * fps.0 / fps.1 / 1000;
    db::mark_ready(&s.pool, &uuid, &path, ms, true, rate, fps.0, fps.1, frames, 50, 0, &[], "[0,2000,4000]", None)
        .await
        .unwrap();
    db::record_qc_and_loudness(&s.pool, &uuid, &path, Some(&json!({ "of": name }).to_string()), None).await.unwrap();
    let sidecar = identity::sidecar_path_for(&file);
    std::fs::create_dir_all(sidecar.parent().unwrap()).unwrap();
    let doc = json!({ "playoutvue_id": uuid, "id": uuid, "trim_in_ms": 0, "trim_out_ms": ms, "duration_ms": ms, "of": name });
    std::fs::write(&sidecar, doc.to_string()).unwrap();
    Clip { uuid, file }
}

async fn row(s: &TestServer, uuid: &str) -> db::MediaAsset {
    db::find_by_uuid_raw(&s.pool, uuid).await.unwrap().expect("the row is there")
}

fn sidecar(file: &Path) -> (String, i64, i64, String) {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(identity::sidecar_path_for(file)).unwrap()).unwrap();
    assert_eq!(v["id"], v["playoutvue_id"]);
    let text = |k: &str| v[k].as_str().unwrap().to_string();
    (text("id"), v["trim_in_ms"].as_i64().unwrap(), v["trim_out_ms"].as_i64().unwrap(), text("of"))
}

/// Every full-length row and its sidecar say the same, and every window is
/// inside its file, but of a sub-clip that says that it is not.
async fn all_agree(s: &TestServer) {
    let all: Vec<String> = sqlx::query_scalar("SELECT uuid FROM media_assets").fetch_all(&*s.pool).await.unwrap();
    let mut files = std::collections::HashSet::new();
    for uuid in all {
        let a = row(s, &uuid).await;
        if a.warnings.contains(db::SUBCLIP_OUTSIDE_PARENT) {
            assert_eq!(a.status, "error");
            continue;
        }
        assert!(0 <= a.trim_in_ms && a.trim_in_ms < a.trim_out_ms && a.trim_out_ms <= a.duration_ms, "{a:?}");
        if let Some(parent) = &a.parent_uuid {
            let p = row(s, parent).await;
            assert_eq!((&a.current_path, a.duration_ms, a.fps_num, a.fps_den), (&p.current_path, p.duration_ms, p.fps_num, p.fps_den));
            continue;
        }
        assert!(files.insert(a.current_path.clone()), "two assets on {}", a.current_path);
        let (id, t_in, t_out, of) = sidecar(Path::new(&a.current_path));
        assert_eq!((id, t_in, t_out), (a.uuid.clone(), a.trim_in_ms, a.trim_out_ms), "{}", a.current_path);
        assert_eq!(a.qc_report_json, Some(json!({ "of": of }).to_string()), "the report goes with its file");
    }
}

async fn post(s: &TestServer, path: String, body: Value) -> (u16, Value) {
    let r = s.post_json(&format!("/api/v2/assets/{path}"), body).await;
    (r.status().as_u16(), r.json().await.unwrap())
}

async fn swap(s: &TestServer, old: &Clip, new: &Clip) -> Value {
    let (status, v) = post(s, format!("{}/replace", old.uuid), json!({ "with_uuid": new.uuid })).await;
    assert_eq!(status, 200, "{v}");
    v
}

const PAL: (i64, i64) = (25, 1);

#[tokio::test]
async fn the_asset_keeps_what_people_decided_and_plays_the_new_file() {
    let s = server().await;
    // The rates that a registry can hold, exactly as they are.
    for (n, fps) in [PAL, (30_000, 1001), (50, 1)].into_iter().enumerate() {
        let old = clip(&s, &format!("old{n}"), 60_000, PAL).await;
        let new = clip(&s, &format!("new{n}"), 50_000, fps).await;
        db::set_trim(&s.pool, &old.uuid, 2_000, 40_000).await.unwrap();
        db::set_rating(&s.pool, &old.uuid, "K12").await.unwrap();
        db::set_rating(&s.pool, &new.uuid, "16").await.unwrap();
        db::set_virtual_folder(&s.pool, &old.uuid, "/Films").await.unwrap();
        for (sub, from, to) in [("fits", 4_000, 9_000), ("end", 50_000, 60_000), ("last", 45_000, 60_000), ("over", 45_000, 55_000), ("binned", 1_000, 2_000)] {
            db::create_subclip(&s.pool, &format!("{sub}{n}"), &old.uuid, sub, from, to, true, "[]").await.unwrap();
        }
        db::trash_asset(&s.pool, &format!("binned{n}")).await.unwrap();
        let (before_a, before_b) = (row(&s, &old.uuid).await, row(&s, &new.uuid).await);

        let (status, plan) = post(&s, format!("{}/replace", old.uuid), json!({ "with_uuid": new.uuid, "dry_run": true })).await;
        assert_eq!((status, &plan["applied"], &plan["trim"]["fits"]), (200, &json!(false), &json!(true)));
        assert_eq!((&plan["old"]["rating"], &plan["new"]["rating"]), (&json!("K12"), &json!("16")));
        assert_eq!((&plan["new"]["fps_num"], &plan["new"]["fps_den"]), (&json!(fps.0), &json!(fps.1)));
        let fits: std::collections::BTreeMap<_, _> = plan["subclips"].as_array().unwrap().iter()
            .map(|v| (v["display_name"].as_str().unwrap(), (v["fits"].as_bool().unwrap(), v["after_out_ms"].as_i64()))).collect();
        assert_eq!(fits.into_iter().collect::<Vec<_>>(), [
            ("binned", (true, Some(2_000))), ("end", (false, None)), ("fits", (true, Some(9_000))),
            ("last", (true, Some(50_000))), ("over", (false, None)),
        ]);
        assert_eq!(row(&s, &old.uuid).await.current_path, before_a.current_path, "a dry run changes nothing");

        let done = swap(&s, &old, &new).await;
        assert_eq!((&done["applied"], done["replaced_at"].is_string()), (&json!(true), true));
        let (a, b) = (row(&s, &old.uuid).await, row(&s, &new.uuid).await);
        assert_eq!((a.trim_in_ms, a.trim_out_ms, a.rating.as_str(), a.virtual_folder.as_str()), (2_000, 40_000, "K12", "/Films"));
        assert_eq!((&a.display_name, a.duration_ms, a.fps_num, a.fps_den, a.total_frames), (&before_a.display_name, 50_000, fps.0, fps.1, before_b.total_frames));
        assert_eq!((&a.current_path, a.fingerprint, &a.source_sha256), (&before_b.current_path, before_b.fingerprint, &before_b.source_sha256));
        assert_eq!((b.display_name.as_str(), b.rating.as_str(), b.virtual_folder.as_str()), (format!("old{n} (before replacement)").as_str(), "K12", "/Films"));
        assert!(b.deleted_at.is_some() && b.current_path == before_a.current_path);
        for (sub, status) in [("fits", "ready"), ("last", "ready"), ("binned", "ready"), ("end", "error"), ("over", "error")] {
            assert_eq!(row(&s, &format!("{sub}{n}")).await.status, status, "{sub}");
        }
        all_agree(&s).await;

        // Cut again, inside the new file: it is as good as its parent.
        let over = format!("over{n}");
        db::set_trim(&s.pool, &over, 45_000, 49_000).await.unwrap();
        let cut = row(&s, &over).await;
        assert_eq!(cut.status, "ready");
        assert!(!cut.warnings.contains(db::SUBCLIP_OUTSIDE_PARENT));
        let (status, v) = post(&s, format!("{}/replace/undo", old.uuid), json!({})).await;
        assert_eq!((status, &v["error"]), (409, &json!("changed_since")), "somebody has worked on it since");
        db::set_trim(&s.pool, &over, 45_000, 55_000).await.unwrap();
        db::set_rating(&s.pool, &old.uuid, "18").await.unwrap();
        // The other one was given a mark in the recycle bin.
        sqlx::query("UPDATE media_assets SET tp = 'by hand' WHERE uuid = ?1").bind(&new.uuid).execute(&*s.pool).await.unwrap();

        let (status, v) = post(&s, format!("{}/replace/undo", new.uuid), json!({})).await;
        assert_eq!((status, &v["asset_uuid"], &v["back_uuid"]), (200, &json!(old.uuid), &json!(new.uuid)), "from either side");
        let (a, b) = (row(&s, &old.uuid).await, row(&s, &new.uuid).await);
        assert_eq!((&a.current_path, a.trim_in_ms, a.trim_out_ms, a.rating.as_str()), (&before_a.current_path, 2_000, 40_000, "18"));
        assert_eq!((&b.current_path, &b.display_name, b.rating.as_str(), &b.virtual_folder, b.deleted_at.is_none()), (&before_b.current_path, &before_b.display_name, "16", &before_b.virtual_folder, true));
        assert_eq!(b.tp, "by hand");
        for sub in ["fits", "end", "last", "over", "binned"] {
            let c = row(&s, &format!("{sub}{n}")).await;
            assert_eq!((c.status.as_str(), c.duration_ms), ("ready", 60_000), "{sub}");
        }
        assert_eq!(row(&s, &format!("last{n}")).await.trim_out_ms, 60_000);
        all_agree(&s).await;
        assert!([&old.file, &new.file].iter().all(|f| f.is_file()), "no file was touched");
    }
}

#[tokio::test]
async fn a_trim_that_does_not_fit_is_never_changed_without_a_word() {
    let s = server().await;
    let old = clip(&s, "old", 60_000, PAL).await;
    let new = clip(&s, "new", 40_000, PAL).await;
    db::set_trim(&s.pool, &old.uuid, 5_000, 50_000).await.unwrap();
    let ask = |policy: &'static str, dry: bool| {
        post(&s, format!("{}/replace", old.uuid), json!({ "with_uuid": new.uuid, "if_trim_does_not_fit": policy, "dry_run": dry }))
    };
    let (status, v) = ask("refuse", false).await;
    assert_eq!((status, &v["error"], &v["trim"]["can_clamp"]), (409, &json!("trim_does_not_fit"), &json!(true)));
    for (policy, window) in [("clamp", (5_000, 40_000)), ("reset", (0, 40_000))] {
        let (_, v) = ask(policy, true).await;
        assert_eq!((v["trim"]["after_in_ms"].as_i64(), v["trim"]["after_out_ms"].as_i64()), (Some(window.0), Some(window.1)));
    }
    assert_eq!(ask("else", false).await.0, 422);
    db::set_trim(&s.pool, &old.uuid, 45_000, 60_000).await.unwrap();
    let (status, v) = ask("clamp", false).await;
    assert_eq!((status, &v["error"]), (409, &json!("clamp_not_possible")));
    assert_eq!(ask("reset", false).await.0, 200);
    assert_eq!(row(&s, &old.uuid).await.trim_out_ms, 40_000);
    all_agree(&s).await;
}

/// An IN just before the new end would "fit", and show nothing on air.
#[tokio::test]
async fn a_clip_keeps_at_least_one_frame_of_the_new_file() {
    let s = server().await;
    for (n, (fps, left, fits)) in [(PAL, 39, false), (PAL, 40, true), ((30_000, 1001), 33, false), ((30_000, 1001), 34, true)].into_iter().enumerate() {
        let old = clip(&s, &format!("old{n}"), 60_000, PAL).await;
        let new = clip(&s, &format!("new{n}"), 40_000, fps).await;
        let sub = uuid::Uuid::new_v4().to_string();
        db::create_subclip(&s.pool, &sub, &old.uuid, "Last part", 40_000 - left, 60_000, true, "[]").await.unwrap();
        db::set_trim(&s.pool, &old.uuid, 40_000 - left, 60_000).await.unwrap();
        let ask = |policy: &'static str| post(&s, format!("{}/replace", old.uuid), json!({ "with_uuid": new.uuid, "if_trim_does_not_fit": policy }));
        if !fits {
            let (status, v) = ask("clamp").await;
            assert_eq!((status, &v["error"], &v["trim"]["can_clamp"]), (409, &json!("clamp_not_possible"), &json!(false)), "{left} ms");
        }
        assert_eq!(ask(if fits { "refuse" } else { "reset" }).await.0, 200, "{left} ms");
        let part = row(&s, &sub).await;
        assert_eq!((part.status == "ready", part.warnings.contains(db::SUBCLIP_OUTSIDE_PARENT)), (fits, !fits), "{left} ms");
        all_agree(&s).await;
    }
}

#[tokio::test]
async fn what_cannot_be_replaced_says_why() {
    let s = server().await;
    let old = clip(&s, "old", 60_000, PAL).await;
    let new = clip(&s, "new", 60_000, PAL).await;
    let sub = uuid::Uuid::new_v4().to_string();
    let why = async |of: &str, with: &str| {
        let (status, v) = post(&s, format!("{of}/replace"), json!({ "with_uuid": with })).await;
        (status, v["error"].as_str().unwrap_or("").to_string())
    };
    let is = |code: &str| (409, code.to_string());
    assert_eq!(why(&old.uuid, &old.uuid).await, is("same_asset"));
    assert_eq!(why(&old.uuid, &sub).await, (404, "asset_not_found".into()));
    db::create_subclip(&s.pool, &sub, &new.uuid, "Sub", 0, 1_000, true, "[]").await.unwrap();
    assert_eq!(why(&sub, &new.uuid).await, is("is_subclip"));
    assert_eq!(why(&old.uuid, &new.uuid).await, is("new_has_subclips"));
    db::purge_row_by_uuid(&s.pool, &sub).await.unwrap();
    db::trash_asset(&s.pool, &new.uuid).await.unwrap();
    assert_eq!(why(&old.uuid, &new.uuid).await, is("in_bin"));
    db::restore_asset(&s.pool, &new.uuid, None).await.unwrap();
    for (status, of_old, of_new) in [("processing", Some("old_busy"), "new_not_ready"), ("error", None, "new_not_ready"), ("missing", None, "new_not_ready")] {
        let set = async |uuid: &str, to: &str| {
            sqlx::query("UPDATE media_assets SET status = ?1 WHERE uuid = ?2").bind(to).bind(uuid).execute(&*s.pool).await.unwrap();
        };
        set(&new.uuid, status).await;
        assert_eq!(why(&old.uuid, &new.uuid).await, is(of_new));
        set(&new.uuid, "ready").await;
        set(&old.uuid, status).await;
        let (code, v) = post(&s, format!("{}/replace", old.uuid), json!({ "with_uuid": new.uuid, "dry_run": true })).await;
        assert_eq!((code, v["error"].as_str()), if of_old.is_some() { (409, of_old) } else { (200, None) });
        set(&old.uuid, "ready").await;
    }
    // Seen before a change, confirmed after it.
    let (_, plan) = post(&s, format!("{}/replace", old.uuid), json!({ "with_uuid": new.uuid, "dry_run": true })).await;
    db::set_trim(&s.pool, &old.uuid, 1_000, 2_000).await.unwrap();
    let (status, v) = post(&s, format!("{}/replace", old.uuid), json!({ "with_uuid": new.uuid, "seen": plan["seen"] })).await;
    assert_eq!((status, &v["error"]), (409, &json!("changed")));
    std::fs::remove_file(&new.file).unwrap();
    assert_eq!(why(&old.uuid, &new.uuid).await, is("new_file_missing"));
    let v = s.get_json(&format!("/api/v2/assets/{}/replace", old.uuid)).await;
    assert_eq!(v, json!({ "enabled": true, "replacement": null }));
    let (status, v) = post(&s, format!("{}/replace/undo", old.uuid), json!({})).await;
    assert_eq!((status, &v["error"]), (409, &json!("nothing_to_undo")));
}

/// Off as delivered, until Aether knows of it. What was done can be undone.
#[tokio::test]
async fn it_is_off_unless_the_settings_say_otherwise() {
    let s = common::spawn_test_server().await;
    let old = clip(&s, "old", 60_000, PAL).await;
    let new = clip(&s, "new", 60_000, PAL).await;
    let (status, v) = post(&s, format!("{}/replace", old.uuid), json!({ "with_uuid": new.uuid, "dry_run": true })).await;
    assert_eq!((status, &v["error"]), (409, &json!("replace_disabled")));
    let ask = replace::Request { with_uuid: new.uuid.clone(), ..Default::default() };
    replace::replace(&s.pool, &old.uuid, &ask).await.unwrap();
    let v = s.get_json(&format!("/api/v2/assets/{}/replace", new.uuid)).await;
    assert_eq!((&v["enabled"], &v["replacement"]["undo"]["possible"]), (&json!(false), &json!(true)));
    assert_eq!(post(&s, format!("{}/replace/undo", old.uuid), json!({})).await.0, 200);
}

/// The service dies between the registry and the sidecars, or the share is
/// away: the next start, or the next look, ends it.
#[tokio::test]
async fn sidecars_that_were_not_written_are_written_later() {
    let s = server().await;
    let old = clip(&s, "old", 60_000, PAL).await;
    let new = clip(&s, "new", 50_000, PAL).await;
    let third = clip(&s, "third", 55_000, PAL).await;
    db::set_trim(&s.pool, &old.uuid, 2_000, 40_000).await.unwrap();
    let all = [&old, &new, &third].map(|c| identity::sidecar_path_for(&c.file));
    let as_before: Vec<_> = all.iter().map(|p| std::fs::read(p).unwrap()).collect();
    let die = async || {
        for (path, text) in all.iter().zip(&as_before) {
            std::fs::write(path, text).unwrap();
        }
        sqlx::query("UPDATE asset_replacements SET sidecars_done = 0").execute(&*s.pool).await.unwrap();
    };
    swap(&s, &old, &new).await;
    die().await;
    assert_eq!(sidecar(&new.file).0, new.uuid, "as it was before");

    // The folder is away: nothing is given up.
    let (videos, away) = (s.target_dir.join("videos"), s.target_dir.join("away"));
    std::fs::rename(&videos, &away).unwrap();
    assert_eq!(replace::settle_the_rest(&s.pool).await, 1);
    std::fs::rename(&away, &videos).unwrap();
    replace::settle_the_rest(&s.pool).await;
    all_agree(&s).await;

    // Two of one asset, and neither had written anything.
    swap(&s, &old, &third).await;
    die().await;
    replace::settle_the_rest(&s.pool).await;
    all_agree(&s).await;
    let open: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM asset_replacements WHERE sidecars_done = 0").fetch_one(&*s.pool).await.unwrap();
    assert_eq!(open, 0);

    // A sidecar was made anew for an asset that got another file meanwhile.
    std::fs::write(&all[1], &as_before[1]).unwrap();
    replace::sidecar_was_written(&s.pool, &old.uuid, &new.file.to_string_lossy()).await;
    all_agree(&s).await;

    // Back one by one, to the first file.
    for _ in 0..2 {
        assert_eq!(post(&s, format!("{}/replace/undo", old.uuid), json!({})).await.0, 200);
        all_agree(&s).await;
    }
    assert_eq!(row(&s, &old.uuid).await.current_path, old.file.to_string_lossy());
}

/// All that can come at the same moment, many times. Whoever is first: at the end
/// each file has one owner, no window is outside its file, and nothing is lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whatever_comes_at_once_leaves_one_truth() {
    let s = server().await;
    for n in 0..12 {
        let old = clip(&s, &format!("old{n}"), 60_000, PAL).await;
        let one = clip(&s, &format!("one{n}"), 30_000, PAL).await;
        let two = clip(&s, &format!("two{n}"), 20_000, PAL).await;
        let to = |new: &Clip| post(&s, format!("{}/replace", old.uuid), json!({ "with_uuid": new.uuid, "if_trim_does_not_fit": "reset" }));
        let trim = async {
            let r = s.put_json(&format!("/api/assets/{}/trim", old.uuid), json!({ "trim_in_ms": 1_000, "trim_out_ms": 25_000 })).await;
            r.status().as_u16()
        };
        let sub = json!({ "display_name": "Sub", "trim_in_ms": 0, "trim_out_ms": 10_000 });
        let cut = async { s.post_json(&format!("/api/assets/{}/subclip", old.uuid), sub).await.status().as_u16() };
        let empty = s.confirmed(Method::DELETE, "/api/v2/recycle-bin/purge", json!({}));
        let (a, b, t, c, e) = tokio::join!(to(&one), to(&two), trim, cut, empty);
        // One after the other both can, at once only the first.
        for r in [&a, &b] {
            assert!(r.0 == 200 || r.1["error"] == "changed", "{r:?}");
        }
        assert!([a.0, b.0].contains(&200));
        assert!([200, 422].contains(&t), "a window outside the file it has now: {t}");
        assert_eq!((c, e.status().as_u16()), (201, 200));
        assert!([&old, &one, &two].iter().all(|c| c.file.is_file()), "the bin was emptied, and none of them left");
        all_agree(&s).await;
        // Undo against a change by a person, at once.
        let undo = post(&s, format!("{}/replace/undo", old.uuid), json!({}));
        let path = format!("/api/assets/{}/trim", old.uuid);
        let by_hand = s.put_json(&path, json!({ "trim_in_ms": 3_000, "trim_out_ms": 9_000 }));
        let (u, t) = tokio::join!(undo, by_hand);
        assert_eq!(t.status(), 200);
        assert!(u.0 == 200 || u.1["error"] == "changed_since", "{u:?}");
        all_agree(&s).await;
        let a = row(&s, &old.uuid).await;
        assert_eq!((a.trim_in_ms, a.trim_out_ms), (3_000, 9_000), "the later change stays");
    }
}

/// The file before the change can be on air, and undo needs it.
#[tokio::test]
async fn the_old_file_is_kept_for_a_day_and_known_as_in_use() {
    let s = server().await;
    let old = clip(&s, "old", 60_000, PAL).await;
    let new = clip(&s, "new", 60_000, PAL).await;
    let texts = |file: &Path| playout_transcode::subtitles::files_of(file).unwrap().len();
    for name in ["old.ell.srt", "old.ell.2.srt", "new.ell.srt"] {
        std::fs::write(s.target_dir.join("sidecars").join(name), name).unwrap();
    }
    s.put_json("/api/v2/in-use", json!({ "client": "aether", "uuids": [old.uuid] })).await;
    swap(&s, &old, &new).await;
    let used = async || {
        let r = s.post_json("/api/v2/in-use/check", json!({ "uuids": [new.uuid] })).await;
        r.json::<Value>().await.unwrap()["used"][0]["by_uuid"].clone()
    };
    assert_eq!(used().await, json!(old.uuid));

    let purge = async |more: &str| {
        let path = format!("/api/v2/assets/{}/purge?only_binned=true{more}", new.uuid);
        let r = s.confirmed(Method::DELETE, &path, json!({})).await;
        (r.status().as_u16(), r.json::<Value>().await.unwrap())
    };
    let (status, v) = purge("").await;
    assert_eq!((status, &v["error"]), (409, &json!("recently_replaced")));
    // Undo needs the asset as well, not only its file.
    assert_eq!(purge("&delete_file=false").await.0, 409);
    let kept = async || {
        let v = s.get_json("/api/v2/recycle-bin/replaced").await;
        v["kept"].as_array().unwrap().iter().map(|k| k["uuid"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    assert_eq!(kept().await, std::slice::from_ref(&new.uuid));
    let r = s.confirmed(Method::DELETE, "/api/v2/recycle-bin/purge", json!({})).await;
    let v: Value = r.json().await.unwrap();
    assert_eq!((&v["rows_deleted"], &v["warnings"]), (&json!(0), &json!([format!("recently_replaced:{}", new.uuid)])));
    assert!(old.file.is_file());

    // Also when only a part of it is in the list.
    let sub = uuid::Uuid::new_v4().to_string();
    db::create_subclip(&s.pool, &sub, &old.uuid, "Sub", 0, 1_000, true, "[]").await.unwrap();
    s.put_json("/api/v2/in-use", json!({ "client": "aether", "uuids": [sub] })).await;
    assert_eq!(used().await, json!(sub));
    db::purge_row_by_uuid(&s.pool, &sub).await.unwrap();
    s.put_json("/api/v2/in-use", json!({ "client": "aether", "uuids": [old.uuid] })).await;

    // After an undo it is the other one that was on air.
    let (_, v) = post(&s, format!("{}/replace/undo", old.uuid), json!({ "dry_run": true })).await;
    assert_eq!((&v["now"]["current_path"], &v["after"]["current_path"]), (&json!(new.file), &json!(old.file)));
    assert_eq!(v["applied"], false);
    assert_eq!(post(&s, format!("{}/replace/undo", old.uuid), json!({})).await.0, 200);
    assert_eq!((texts(&old.file), texts(&new.file)), (2, 1));
    db::trash_asset(&s.pool, &new.uuid).await.unwrap();
    assert_eq!((purge("").await.0, used().await, kept().await), (409, json!(old.uuid), vec![new.uuid.clone()]));
    db::restore_asset(&s.pool, &new.uuid, None).await.unwrap();
    swap(&s, &old, &new).await;

    // The old source does not come back by itself: not while its clip is in the
    // bin, and not when that is gone for good.
    let offered = || db::check_bin_hold(&s.pool, print_of("old"), "sha-old", None, false);
    let hold = offered().await.unwrap().unwrap();
    assert_eq!((hold.uuid.as_str(), hold.replaced), (new.uuid.as_str(), false));
    assert_eq!(purge("&confirm_replaced=true").await.0, 200);
    assert!(!old.file.exists() && new.file.is_file());
    // The subtitles went with their file, through the swaps and the undo.
    assert_eq!((texts(&old.file), texts(&new.file)), (0, 1));
    let hold = offered().await.unwrap().unwrap();
    assert_eq!((hold.uuid.as_str(), hold.replaced), (old.uuid.as_str(), true));
    let v = s.get_json(&format!("/api/v2/assets/{}/replace", old.uuid)).await;
    assert_eq!(v["replacement"]["undo"], json!({ "possible": false, "reason": "old_file_missing" }));

    // Another one in its place, and that source is held as well. A person who
    // wants one of the two gets that one.
    let next = clip(&s, "next", 60_000, PAL).await;
    swap(&s, &old, &next).await;
    let source = s.watch_dir.join("old.mov");
    std::fs::write(&source, "x").unwrap();
    let source = source.to_string_lossy().into_owned();
    db::store_source_sha256(&s.pool, &source, 1, 1, print_of("old"), "sha-old").await.unwrap();
    let mut job = playout_transcode::jobs::JobRecord::new(&source, "pending");
    job.transition_to(playout_transcode::jobs::JobPhase::Skipped, None).unwrap();
    job.error_category = Some("source_replaced".into());
    job.uuid = Some(old.uuid.clone());
    let id = job.id.clone();
    s.jobs.push(job);
    let _ = s.post_json(&format!("/api/jobs/{id}/retry"), json!({})).await;
    assert_eq!(offered().await.unwrap(), None, "a person wants it");
    sqlx::query("DELETE FROM media_assets WHERE uuid = ?1").bind(&next.uuid).execute(&*s.pool).await.unwrap();
    let hold = db::check_bin_hold(&s.pool, print_of("new"), "sha-new", None, false).await.unwrap();
    assert_eq!(hold.map(|h| (h.uuid, h.replaced)), Some((old.uuid.clone(), true)));
    insert_ready_asset(&s.pool, &next.uuid, print_of("new"), &new.file, "new").await;
    db::trash_asset(&s.pool, &next.uuid).await.unwrap();

    // A day later nothing is special about it.
    sqlx::query("UPDATE asset_replacements SET replaced_at = '2001-01-01T00:00:00+00:00', undone_at = CASE WHEN undone_at IS NOT NULL THEN '2001-01-01T00:00:00+00:00' END").execute(&*s.pool).await.unwrap();
    assert!(kept().await.is_empty());
    let r = s.confirmed(Method::DELETE, "/api/v2/recycle-bin/purge", json!({})).await;
    assert_eq!(r.json::<Value>().await.unwrap()["rows_deleted"], 1);
    assert!(!new.file.exists() && next.file.is_file());
}

fn print_of(name: &str) -> i64 {
    name.bytes().fold(7i64, |n, b| n * 31 + i64::from(b))
}

/// Work that began on the old file ends after the change: it says nothing about
/// the new one.
#[tokio::test]
async fn a_late_answer_about_the_old_file_is_not_given_to_the_new_one() {
    let s = server().await;
    let old = clip(&s, "old", 60_000, PAL).await;
    let new = clip(&s, "new", 60_000, PAL).await;
    db::save_thumb(&s.pool, &old.uuid, &old.file.to_string_lossy(), 500).await.unwrap();
    db::save_shared_previews(&s.pool, &old.file.to_string_lossy(), r#"{"filmstrip":true,"waveform":true}"#).await.unwrap();
    // The look for missing files saw the old one gone, and then it was replaced.
    let (path, other) = (old.file.clone(), new.clone_path());
    std::fs::remove_file(&old.file).unwrap();
    let pool = s.pool.clone();
    let (uuid, with) = (old.uuid.clone(), new.uuid.clone());
    let seen = db::reconcile_missing_paths(&s.pool, move |p| {
        if Path::new(p) == path {
            // Between the look and the write.
            let (pool, uuid, with) = (pool.clone(), uuid.clone(), with.clone());
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                let ask = replace::Request { with_uuid: with, ..Default::default() };
                rt.block_on(replace::replace(&pool, &uuid, &ask)).unwrap();
            })
            .join()
            .unwrap();
        }
        Path::new(p).is_file()
    })
    .await
    .unwrap();
    assert_eq!(seen.went_missing, 0);
    let a = row(&s, &old.uuid).await;
    assert_eq!((a.status.as_str(), a.current_path.as_str()), ("ready", other.as_str()));
    assert_eq!((a.thumb_ms, a.previews_json), (None, None), "the pictures were of the old one");
    let (path, of_new) = (old.file.to_string_lossy(), a.qc_report_json.clone());
    let late = [
        db::save_thumb(&s.pool, &old.uuid, &path, 500).await.unwrap(),
        db::fill_analysis(&s.pool, &old.uuid, &path, "{}").await.unwrap(),
        db::record_qc_and_loudness(&s.pool, &old.uuid, &path, Some("{}"), None).await.unwrap(),
    ];
    let a = row(&s, &old.uuid).await;
    assert_eq!((late, a.thumb_ms, a.analysis_json, a.qc_report_json), ([0; 3], None, None, of_new));
    db::adopt_qc_verdict_key(&s.pool, &old.uuid, "sha-old", "key").await.unwrap();
    assert_eq!(row(&s, &old.uuid).await.qc_verdict_key, None);
    // It was gone before, so undo goes back to that.
    assert_eq!(post(&s, format!("{}/replace/undo", old.uuid), json!({})).await.0, 200);
}

impl Clip {
    fn clone_path(&self) -> String {
        self.file.to_string_lossy().into_owned()
    }
}

/// The cleanup after a new ingest of the source looks at the files between its
/// read and its delete. A broken clip that is repaired in that moment stays.
#[tokio::test]
async fn a_clip_repaired_during_a_cleanup_is_not_deleted() {
    let s = server().await;
    let new = clip(&s, "new", 60_000, PAL).await;
    let old = uuid::Uuid::new_v4().to_string();
    let source = s.watch_dir.join("old.mxf");
    std::fs::write(&source, "x").unwrap();
    insert_ready_asset(&s.pool, &old, 77, &source, "old").await;
    sqlx::query("UPDATE media_assets SET status = 'error' WHERE uuid = ?1").bind(&old).execute(&*s.pool).await.unwrap();
    // The first of the two rows makes the sweep look at the disk.
    let first = clip(&s, "first", 60_000, PAL).await;
    sqlx::query("UPDATE media_assets SET fingerprint = 77, rowid = -1 WHERE uuid = ?1").bind(&first.uuid).execute(&*s.pool).await.unwrap();
    let (pool, uuid, with) = (s.pool.clone(), old.clone(), new.uuid.clone());
    let out = db::purge_unusable_rows_by_fingerprint(&s.pool, 77, move |p| {
        let (pool, uuid, with) = (pool.clone(), uuid.clone(), with.clone());
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let ask = replace::Request { with_uuid: with, ..Default::default() };
            rt.block_on(replace::replace(&pool, &uuid, &ask)).unwrap();
        })
        .join()
        .unwrap();
        Path::new(p).is_file()
    })
    .await
    .unwrap();
    assert_eq!((out.protected, out.deleted), (1, 0));
    let a = row(&s, &old).await;
    assert_eq!((a.status.as_str(), a.current_path), ("ready", new.file.to_string_lossy().into_owned()));
}

/// A client keeps the pictures of an address for a year.
#[tokio::test]
async fn the_pictures_of_the_new_file_have_other_addresses() {
    let s = server().await;
    let (old, new) = (clip(&s, "old", 60_000, PAL).await, clip(&s, "new", 60_000, PAL).await);
    let addresses = async |of: &Clip| {
        // The thumbnail of both is of the same moment.
        let path = row(&s, &old.uuid).await.current_path;
        assert_eq!(db::save_thumb(&s.pool, &old.uuid, &path, 500).await.unwrap(), 1);
        db::save_shared_previews(&s.pool, &of.clone_path(), r#"{"filmstrip":true,"waveform":true}"#).await.unwrap();
        let v = s.get_json(&format!("/api/v2/assets/{}", old.uuid)).await;
        ["thumb", "filmstrip", "waveform"].map(|k| v["analysis"][k].as_str().unwrap().to_string())
    };
    let before = addresses(&old).await;
    swap(&s, &old, &new).await;
    let after = addresses(&new).await;
    assert!(before.iter().zip(&after).all(|(a, b)| a != b), "{before:?} {after:?}");
    post(&s, format!("{}/replace/undo", old.uuid), json!({})).await;
    assert_eq!(addresses(&old).await, before);
}

/// The parent is gone for good, and its file stays for the sub-clip.
#[tokio::test]
async fn a_part_without_its_parent_can_be_cut_again() {
    let s = server().await;
    let (old, new) = (clip(&s, "old", 60_000, PAL).await, clip(&s, "new", 40_000, PAL).await);
    let sub = uuid::Uuid::new_v4().to_string();
    db::create_subclip(&s.pool, &sub, &old.uuid, "Sub", 45_000, 50_000, true, "[]").await.unwrap();
    swap(&s, &old, &new).await;
    db::purge_row_by_uuid(&s.pool, &old.uuid).await.unwrap();
    let r = s.put_json(&format!("/api/assets/{sub}/trim"), json!({ "trim_in_ms": 2_000, "trim_out_ms": 40_000 })).await;
    let part = row(&s, &sub).await;
    assert_eq!((r.status().as_u16(), part.status.as_str(), part.warnings.as_str()), (200, "ready", "[]"));
}

/// What a replacement left undone is done by the next start itself.
#[tokio::test]
async fn a_start_writes_the_sidecars_that_are_open() {
    let s = server().await;
    let (old, new) = (clip(&s, "old", 60_000, PAL).await, clip(&s, "new", 60_000, PAL).await);
    let path = identity::sidecar_path_for(&new.file);
    let before = std::fs::read(&path).unwrap();
    swap(&s, &old, &new).await;
    std::fs::write(&path, before).unwrap();
    sqlx::query("UPDATE asset_replacements SET sidecars_done = 0").execute(&*s.pool).await.unwrap();
    playout_transcode::ingest_start::spawn_target_backfills(&s.pool, &tokio::runtime::Handle::current(), &s.target_dir);
    for _ in 0..100 {
        if sidecar(&new.file).0 == old.uuid {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the sidecar still names the wrong asset");
}

/// Aether learns of every asset that changed, and of nothing from a question.
#[tokio::test]
async fn each_asset_that_changed_is_announced() {
    let s = server().await;
    let old = clip(&s, "old", 60_000, PAL).await;
    let new = clip(&s, "new", 60_000, PAL).await;
    let sub = uuid::Uuid::new_v4().to_string();
    db::create_subclip(&s.pool, &sub, &old.uuid, "Sub", 0, 1_000, true, "[]").await.unwrap();
    let mut events = s.jobs.event_sender().subscribe();
    let mut told = || {
        let mut uuids = std::collections::BTreeSet::new();
        while let Ok(frame) = events.try_recv() {
            let text = format!("{frame:?}");
            if text.contains("assets_changed") {
                uuids.extend([&old.uuid, &new.uuid, &sub].into_iter().filter(|u| text.contains(u.as_str())).cloned());
            }
        }
        uuids.len()
    };
    post(&s, format!("{}/replace", old.uuid), json!({ "with_uuid": new.uuid, "dry_run": true })).await;
    assert_eq!(told(), 0);
    swap(&s, &old, &new).await;
    assert_eq!(told(), 3);
    post(&s, format!("{}/replace/undo", old.uuid), json!({})).await;
    assert_eq!(told(), 3);
}

#[tokio::test]
async fn its_entry_alone_goes_too_after_a_clear_yes() {
    let s = server().await;
    let old = clip(&s, "old", 60_000, PAL).await;
    let new = clip(&s, "new", 60_000, PAL).await;
    swap(&s, &old, &new).await;
    let path = format!("/api/v2/assets/{}/purge?delete_file=false&confirm_replaced=true", new.uuid);
    assert_eq!(s.confirmed(Method::DELETE, &path, json!({})).await.status(), 200);
    assert!(db::find_by_uuid_raw(&s.pool, &new.uuid).await.unwrap().is_none() && old.file.is_file());
}

/// Whoever looks for it in the bin has to see which film it is.
#[tokio::test]
async fn the_old_file_gets_its_picture_in_the_bin() {
    let s = server().await;
    let old = clip(&s, "old", 60_000, PAL).await;
    let new = clip(&s, "new", 60_000, PAL).await;
    let gone = clip(&s, "gone", 60_000, PAL).await;
    db::trash_asset(&s.pool, &gone.uuid).await.unwrap();
    swap(&s, &old, &new).await;
    let wait: Vec<String> = db::preview_candidates(&s.pool).await.unwrap().into_iter().map(|c| c.uuid).collect();
    assert!(wait.contains(&new.uuid) && wait.contains(&old.uuid) && !wait.contains(&gone.uuid), "{wait:?}");
}
