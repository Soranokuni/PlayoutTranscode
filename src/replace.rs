//! Another file for an asset (C-17, `docs/REPLACE-FILE-PROPOSAL.md`).
//!
//! A corrected master is ingested as an asset of its own. Then the two rows swap
//! files, so the old uuid keeps its name, trim, rating and sub-clips and plays the
//! new file, and every rundown stays as it is. No file is moved, renamed or
//! deleted: the old one may be on air, held open by CasparCG.
//!
//! The registry changes in one transaction. The sidecars follow after it, and a
//! record that is not `sidecars_done` is repaired at the next start.

use crate::db::{self, MediaAsset};
use crate::server::{is_valid_display_name, AssetId, ServerState};
use crate::upload::Refusal;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use std::path::Path;

/// How long the file that was replaced is kept from being deleted in passing: it
/// can still be on air, or be wanted back.
const KEPT_HOURS: i64 = 24;
/// Added to the name of the old file when the caller has no words of its own.
const BEFORE: &str = " (before replacement)";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IfTrimDoesNotFit {
    #[default]
    Refuse,
    /// Keep the IN, and play to the end of the new file.
    Clamp,
    /// The whole new file.
    Reset,
}

#[derive(Debug, Default, Deserialize)]
pub struct Request {
    pub with_uuid: String,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub if_trim_does_not_fit: Option<String>,
    #[serde(default)]
    pub old_name: Option<String>,
    /// From a dry run: refuse when something changed since.
    #[serde(default)]
    pub seen: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct UndoRequest {
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrimPlan {
    pub fits: bool,
    /// Not trimmed, so it plays the whole of the new file too.
    pub whole_file: bool,
    pub in_ms: i64,
    pub out_ms: i64,
    /// `None`: refused.
    pub after_in_ms: Option<i64>,
    pub after_out_ms: Option<i64>,
    pub can_clamp: bool,
}

/// The trim of the asset on the new file.
///
/// An OUT at the end of the old file means "to the end", so it follows the end of
/// the new one. Else a master two frames shorter would not fit, and a longer one
/// would be cut. At least one whole frame of the new file has to be left.
pub fn plan_trim(old: &MediaAsset, new: &MediaAsset, policy: IfTrimDoesNotFit) -> TrimPlan {
    let new_duration = new.duration_ms;
    let (in_ms, out_ms) = (old.trim_in_ms, old.trim_out_ms);
    let to_the_end = out_ms <= 0 || out_ms == old.duration_ms;
    let whole_file = in_ms <= 0 && to_the_end;
    let (num, den) = if new.fps_num > 0 && new.fps_den > 0 { (new.fps_num, new.fps_den) } else { (25, 1) };
    let can_clamp = (new_duration - in_ms) * num >= 1000 * den;
    let fits = whole_file || if to_the_end { can_clamp } else { in_ms < out_ms && out_ms <= new_duration };
    let after = match (fits, policy) {
        (true, _) if whole_file => Some((0, new_duration)),
        (true, _) => Some((in_ms, if to_the_end { new_duration } else { out_ms })),
        (false, IfTrimDoesNotFit::Clamp) if can_clamp => Some((in_ms, new_duration)),
        (false, IfTrimDoesNotFit::Reset) => Some((0, new_duration)),
        (false, _) => None,
    };
    TrimPlan {
        fits,
        whole_file,
        in_ms,
        out_ms,
        after_in_ms: after.map(|a| a.0),
        after_out_ms: after.map(|a| a.1),
        can_clamp,
    }
}

/// `row` with the file of `file`, and with everything that describes a file. What
/// people decided stays the row's own.
fn with_file_of(row: &MediaAsset, file: &MediaAsset) -> MediaAsset {
    let without_trim_notes: Vec<String> = codes(&file.warnings)
        .into_iter()
        .filter(|w| w != db::TRIM_RESET_AFTER_REENCODE)
        .collect();
    MediaAsset {
        uuid: row.uuid.clone(),
        trim_in_ms: row.trim_in_ms,
        trim_out_ms: row.trim_out_ms,
        rating: row.rating.clone(),
        tp: row.tp.clone(),
        display_name: row.display_name.clone(),
        virtual_folder: row.virtual_folder.clone(),
        deleted_at: row.deleted_at.clone(),
        original_virtual_folder: row.original_virtual_folder.clone(),
        parent_uuid: row.parent_uuid.clone(),
        warnings: to_json(&without_trim_notes),
        ..file.clone()
    }
}

/// A sub-clip on the new file of its parent, judged again. One that does not fit
/// keeps its window and is `error` until somebody cuts it again.
fn subclip_on(sub: &MediaAsset, parent: &MediaAsset) -> MediaAsset {
    let trim = plan_trim(sub, parent, IfTrimDoesNotFit::Refuse);
    let moved = MediaAsset {
        trim_in_ms: trim.after_in_ms.unwrap_or(sub.trim_in_ms),
        trim_out_ms: trim.after_out_ms.unwrap_or(sub.trim_out_ms),
        ..sub.clone()
    };
    judged_again(&moved, parent)
}

/// A sub-clip with the file of its parent and the verdict that its window gets.
pub fn judged_again(sub: &MediaAsset, parent: &MediaAsset) -> MediaAsset {
    let mut after = with_file_of(sub, parent);
    // Only a full-length row answers for the source.
    after.source_sha256 = sub.source_sha256.clone();
    after.ingest_source = sub.ingest_source.clone();
    after.qc_verdict_key = sub.qc_verdict_key.clone();
    let mut warnings = codes(&sub.warnings);
    warnings.retain(|w| w != "trim_in_not_keyframe_aligned" && w != db::SUBCLIP_OUTSIDE_PARENT);
    let offsets: Vec<i64> = serde_json::from_str(&parent.keyframe_offsets_json).unwrap_or_default();
    warnings.extend(db::subclip_keyframe_warnings(parent.mezzanine_ok, &offsets, fps(parent), sub.trim_in_ms));
    if !inside(sub, parent.duration_ms) {
        warnings.push(db::SUBCLIP_OUTSIDE_PARENT.to_string());
        after.status = "error".into();
    }
    after.warnings = to_json(&warnings);
    after
}

fn inside(sub: &MediaAsset, duration_ms: i64) -> bool {
    sub.trim_in_ms >= 0 && sub.trim_out_ms > sub.trim_in_ms && sub.trim_out_ms <= duration_ms
}

fn fps(a: &MediaAsset) -> f64 {
    if a.fps_den > 0 { a.fps_num as f64 / a.fps_den as f64 } else { a.fps }
}

fn codes(json: &str) -> Vec<String> {
    serde_json::from_str(json).unwrap_or_default()
}

fn to_json(value: &impl Serialize) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "[]".to_string())
}

fn refuse(status: u16, code: &'static str) -> Refusal {
    Refusal { status, code, more: json!({}) }
}

fn conflict(code: &'static str) -> Refusal {
    refuse(409, code)
}

fn broken(e: sqlx::Error) -> Refusal {
    tracing::error!("Replace file: {}", e);
    refuse(500, "database_error")
}

/// Both assets, and who else plays their files.
#[derive(Debug, Clone)]
struct Found {
    old: MediaAsset,
    new: MediaAsset,
    /// Of the old asset, those in the recycle bin too, by uuid.
    subclips: Vec<MediaAsset>,
    /// Rows that play the old file and are no sub-clips of the asset. They stay
    /// with it.
    beside_old: Vec<MediaAsset>,
}

impl Found {
    async fn read(conn: &mut SqliteConnection, uuid: &str, with: &str) -> Result<Self, Refusal> {
        let missing = |uuid: &str| Refusal { status: 404, code: "asset_not_found", more: json!({ "uuid": uuid }) };
        let old = db::row_of(conn, uuid).await.map_err(broken)?.ok_or_else(|| missing(uuid))?;
        let new = db::row_of(conn, with).await.map_err(broken)?.ok_or_else(|| missing(with))?;
        if old.uuid == new.uuid {
            return Err(conflict("same_asset"));
        }
        if old.parent_uuid.is_some() || new.parent_uuid.is_some() {
            return Err(conflict("is_subclip"));
        }
        if old.deleted_at.is_some() || new.deleted_at.is_some() {
            return Err(conflict("in_bin"));
        }
        if old.status == "processing" {
            return Err(conflict("old_busy"));
        }
        if new.status != "ready" || !new.mezzanine_ok || new.duration_ms <= 0 {
            return Err(conflict("new_not_ready"));
        }
        let children_of_new = db::rows_of_parent(conn, &new.uuid).await.map_err(broken)?;
        let on_new_file = db::rows_on_path(conn, &new.current_path).await.map_err(broken)?;
        if !children_of_new.is_empty() || on_new_file.len() != 1 {
            return Err(conflict("new_has_subclips"));
        }
        let subclips = db::rows_of_parent(conn, &old.uuid).await.map_err(broken)?;
        let mut beside_old = db::rows_on_path(conn, &old.current_path).await.map_err(broken)?;
        beside_old.retain(|r| r.uuid != old.uuid && r.parent_uuid.as_ref() != Some(&old.uuid));
        Ok(Self { old, new, subclips, beside_old })
    }

    /// Changes when anything does that the person was shown.
    fn seen(&self) -> String {
        let of = |a: &MediaAsset| json!([a.uuid, a.current_path, a.duration_ms, a.trim_in_ms, a.trim_out_ms, a.status, a.deleted_at]);
        let all: Vec<_> = [&self.old, &self.new].into_iter().chain(&self.subclips).map(of).collect();
        let sum = Sha256::digest(to_json(&all));
        sum.iter().take(8).map(|b| format!("{b:02x}")).collect()
    }

    fn answer(&self, trim: &TrimPlan, old_file_present: bool, replaced_at: Option<&str>) -> serde_json::Value {
        let name = |a: &MediaAsset| json!({ "uuid": a.uuid, "display_name": a.display_name });
        // With the marks and the rate, so that a page can say what differs. The
        // marks of the clip stay.
        let of = |a: &MediaAsset, there: bool| json!({
            "duration_ms": a.duration_ms,
            "fps_num": a.fps_num,
            "fps_den": a.fps_den,
            "rating": a.rating,
            "tp": a.tp,
            "status": a.status,
            "current_path": a.current_path,
            "file_present": there,
        });
        json!({
            "applied": replaced_at.is_some(),
            "seen": self.seen(),
            "old": of(&self.old, old_file_present),
            "new": of(&self.new, true),
            "trim": trim,
            "subclips": self.subclips.iter().map(|s| {
                let trim = plan_trim(s, &self.new, IfTrimDoesNotFit::Refuse);
                json!({
                    "uuid": s.uuid,
                    "display_name": s.display_name,
                    "in_ms": s.trim_in_ms,
                    "out_ms": s.trim_out_ms,
                    "fits": trim.fits,
                    "after_in_ms": trim.after_in_ms,
                    "after_out_ms": trim.after_out_ms,
                    "in_bin": s.deleted_at.is_some(),
                })
            }).collect::<Vec<_>>(),
            "also_on_old_file": self.beside_old.iter().map(name).collect::<Vec<_>>(),
            "replaced_at": replaced_at,
        })
    }
}

/// What undo gives back.
#[derive(Debug, Serialize, Deserialize)]
struct Before {
    trim_in_ms: i64,
    trim_out_ms: i64,
    /// Of the asset that brought the new file.
    new_trim_in_ms: i64,
    new_trim_out_ms: i64,
    /// IN and OUT of each sub-clip: one at the end of the file moved with it.
    subclips: Vec<(String, i64, i64)>,
    new_name: String,
    new_rating: String,
    new_tp: String,
    new_folder: String,
    /// The name it got for the recycle bin. Its marks there are the asset's.
    bin_name: String,
    rating: String,
    tp: String,
    folder: String,
}

/// How the replacement left things. Undo goes back only from exactly here.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Left {
    trim_in_ms: i64,
    trim_out_ms: i64,
    old_binned_at: Option<String>,
    old_trim_in_ms: i64,
    old_trim_out_ms: i64,
    /// uuid, IN, OUT, in the recycle bin.
    subclips: Vec<(String, i64, i64, bool)>,
}

impl Left {
    fn of(asset: &MediaAsset, old: &MediaAsset, subclips: &[MediaAsset]) -> Self {
        Self {
            trim_in_ms: asset.trim_in_ms,
            trim_out_ms: asset.trim_out_ms,
            old_binned_at: old.deleted_at.clone(),
            old_trim_in_ms: old.trim_in_ms,
            old_trim_out_ms: old.trim_out_ms,
            subclips: subclips
                .iter()
                .map(|s| (s.uuid.clone(), s.trim_in_ms, s.trim_out_ms, s.deleted_at.is_some()))
                .collect(),
        }
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct Record {
    id: i64,
    asset_uuid: String,
    old_uuid: String,
    replaced_at: String,
    undone_at: Option<String>,
    old_path: String,
    new_path: String,
    old_file_present: bool,
    before_json: String,
    left_json: String,
}

const RECORD: &str = "SELECT id, asset_uuid, old_uuid, replaced_at, undone_at, old_path, new_path,
    old_file_present, before_json, left_json FROM asset_replacements";

pub async fn create_table(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    // Outlives both assets: it is also how a replaced source is known when it is
    // offered again, long after the old file was deleted.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS asset_replacements (
            id                INTEGER PRIMARY KEY AUTOINCREMENT,
            asset_uuid        TEXT NOT NULL,
            old_uuid          TEXT NOT NULL,
            replaced_at       TEXT NOT NULL,
            undone_at         TEXT,
            old_path          TEXT NOT NULL,
            new_path          TEXT NOT NULL,
            old_file_present  INTEGER NOT NULL DEFAULT 1,
            old_fingerprint   INTEGER NOT NULL,
            old_source_sha256 TEXT,
            before_json       TEXT NOT NULL,
            left_json         TEXT NOT NULL,
            sidecars_done     INTEGER NOT NULL DEFAULT 0,
            source_released   INTEGER NOT NULL DEFAULT 0
        )",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn exists(path: &str) -> bool {
    let path = path.to_string();
    // On a share that does not answer it waits: not on the runtime.
    tokio::task::spawn_blocking(move || !path.is_empty() && Path::new(&path).is_file()).await.unwrap_or(false)
}

/// Give the asset `uuid` the file of `req.with_uuid`. The answer, and the assets
/// that changed.
pub async fn replace(pool: &SqlitePool, uuid: &str, req: &Request) -> Result<(serde_json::Value, Vec<String>), Refusal> {
    let policy = match req.if_trim_does_not_fit.as_deref() {
        None | Some("refuse") => IfTrimDoesNotFit::Refuse,
        Some("clamp") => IfTrimDoesNotFit::Clamp,
        Some("reset") => IfTrimDoesNotFit::Reset,
        Some(_) => return Err(refuse(422, "bad_if_trim_does_not_fit")),
    };
    if req.old_name.as_deref().is_some_and(|n| !is_valid_display_name(n)) {
        return Err(refuse(422, "bad_old_name"));
    }

    // The files are looked at first. Nobody else waits for a slow share.
    let before = {
        let mut conn = pool.acquire().await.map_err(broken)?;
        Found::read(&mut conn, uuid, &req.with_uuid).await?
    };
    let (old_there, new_there) = tokio::join!(exists(&before.old.current_path), exists(&before.new.current_path));
    if !new_there {
        return Err(conflict("new_file_missing"));
    }

    let _one = db::file_change().await;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(broken)?;
    let found = Found::read(&mut tx, uuid, &req.with_uuid).await?;
    let same_files = found.old.current_path == before.old.current_path && found.new.current_path == before.new.current_path;
    if !same_files || req.seen.as_ref().is_some_and(|s| *s != found.seen()) {
        return Err(conflict("changed"));
    }
    let trim = plan_trim(&found.old, &found.new, policy);
    if req.dry_run {
        return Ok((found.answer(&trim, old_there, None), Vec::new()));
    }
    let (Some(trim_in_ms), Some(trim_out_ms)) = (trim.after_in_ms, trim.after_out_ms) else {
        let code = if policy == IfTrimDoesNotFit::Clamp { "clamp_not_possible" } else { "trim_does_not_fit" };
        return Err(Refusal { status: 409, code, more: found.answer(&trim, old_there, None) });
    };

    let now = chrono::Utc::now().to_rfc3339();
    let Found { old, new, subclips, .. } = &found;
    let asset = MediaAsset { trim_in_ms, trim_out_ms, ..with_file_of(old, new) };
    // It carries the marks of the programme that it is: whoever restores it must
    // not put it on air without them.
    let binned = MediaAsset {
        trim_in_ms: old.trim_in_ms,
        trim_out_ms: old.trim_out_ms,
        rating: old.rating.clone(),
        tp: old.tp.clone(),
        display_name: req.old_name.clone().unwrap_or_else(|| {
            let room = db::MAX_DISPLAY_NAME_LEN - BEFORE.len();
            let mut name = old.display_name.as_str();
            while name.len() > room {
                name = &name[..name.char_indices().next_back().map_or(0, |(i, _)| i)];
            }
            format!("{}{BEFORE}", name.trim_end())
        }),
        virtual_folder: old.virtual_folder.clone(),
        original_virtual_folder: Some(old.virtual_folder.clone()),
        deleted_at: Some(now.clone()),
        ..with_file_of(new, old)
    };
    let subclips_after: Vec<MediaAsset> = subclips.iter().map(|s| subclip_on(s, &asset)).collect();
    for row in [&asset, &binned].into_iter().chain(&subclips_after) {
        db::save_with_new_file(&mut tx, row).await.map_err(broken)?;
    }
    let before = Before {
        trim_in_ms: old.trim_in_ms,
        trim_out_ms: old.trim_out_ms,
        new_trim_in_ms: new.trim_in_ms,
        new_trim_out_ms: new.trim_out_ms,
        subclips: subclips.iter().map(|s| (s.uuid.clone(), s.trim_in_ms, s.trim_out_ms)).collect(),
        new_name: new.display_name.clone(),
        new_rating: new.rating.clone(),
        new_tp: new.tp.clone(),
        new_folder: new.virtual_folder.clone(),
        bin_name: binned.display_name.clone(),
        rating: old.rating.clone(),
        tp: old.tp.clone(),
        folder: old.virtual_folder.clone(),
    };
    let id = sqlx::query(
        "INSERT INTO asset_replacements (asset_uuid, old_uuid, replaced_at, old_path, new_path, old_file_present,
             old_fingerprint, old_source_sha256, before_json, left_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )
    .bind(&asset.uuid)
    .bind(&binned.uuid)
    .bind(&now)
    .bind(&old.current_path)
    .bind(&new.current_path)
    .bind(old_there)
    .bind(old.fingerprint)
    .bind(&old.source_sha256)
    .bind(to_json(&before))
    .bind(to_json(&Left::of(&asset, &binned, &subclips_after)))
    .execute(&mut *tx)
    .await
    .map_err(broken)?
    .last_insert_rowid();
    tx.commit().await.map_err(broken)?;
    drop(_one);

    tracing::info!(
        "Asset {} plays {} now; its file before, {}, is in the recycle bin as {} (replacement {id})",
        asset.uuid, new.current_path, old.current_path, binned.uuid
    );
    if let Err(e) = settle(pool, id).await {
        tracing::warn!("Replacement {id} is written into the sidecars later: {e}");
    }
    let touched = [&asset, &binned].into_iter().chain(&subclips_after).map(|a| a.uuid.clone()).collect();
    Ok((found.answer(&trim, old_there, Some(&now)), touched))
}

/// The replacement that can still be taken back, for either of its two assets.
async fn standing(conn: &mut SqliteConnection, uuid: &str) -> Result<Option<Record>, sqlx::Error> {
    let sql = format!("{RECORD} WHERE undone_at IS NULL AND (asset_uuid = ?1 OR old_uuid = ?1) ORDER BY id DESC LIMIT 1");
    sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(uuid).fetch_optional(conn).await
}

/// The rows as they are, if nobody changed anything since the replacement.
async fn unchanged(
    conn: &mut SqliteConnection,
    r: &Record,
) -> Result<Option<(MediaAsset, MediaAsset, Vec<MediaAsset>)>, sqlx::Error> {
    let (Some(asset), Some(old)) = (db::row_of(conn, &r.asset_uuid).await?, db::row_of(conn, &r.old_uuid).await?) else {
        return Ok(None);
    };
    let subclips = db::rows_of_parent(conn, &asset.uuid).await?;
    let none_of_old = db::rows_of_parent(conn, &old.uuid).await?.is_empty();
    let as_left = serde_json::from_str::<Left>(&r.left_json).ok() == Some(Left::of(&asset, &old, &subclips));
    let same = as_left
        && none_of_old
        && asset.deleted_at.is_none()
        && asset.current_path == r.new_path
        && old.current_path == r.old_path;
    Ok(same.then_some((asset, old, subclips)))
}

/// Why the replacement cannot be taken back, if it cannot.
async fn why_not(pool: &SqlitePool, r: &Record) -> Result<Option<&'static str>, sqlx::Error> {
    // Broken before it was replaced: then it goes back to that.
    if r.old_file_present && !exists(&r.old_path).await {
        return Ok(Some("old_file_missing"));
    }
    let mut conn = pool.acquire().await?;
    Ok(unchanged(&mut conn, r).await?.is_none().then_some("changed_since"))
}

pub async fn undo(pool: &SqlitePool, uuid: &str, dry_run: bool) -> Result<(serde_json::Value, Vec<String>), Refusal> {
    let record = {
        let mut conn = pool.acquire().await.map_err(broken)?;
        standing(&mut conn, uuid).await.map_err(broken)?.ok_or_else(|| conflict("nothing_to_undo"))?
    };
    if let Some(why) = why_not(pool, &record).await.map_err(broken)? {
        return Err(conflict(why));
    }
    let answer = json!({ "applied": !dry_run, "asset_uuid": record.asset_uuid, "back_uuid": record.old_uuid });
    if dry_run {
        let mut answer = answer;
        let mut conn = pool.acquire().await.map_err(broken)?;
        if let Some((asset, old, _)) = unchanged(&mut conn, &record).await.map_err(broken)? {
            let of = |a: &MediaAsset| json!({ "duration_ms": a.duration_ms, "current_path": a.current_path });
            answer["now"] = of(&asset);
            answer["after"] = of(&old);
        }
        return Ok((answer, Vec::new()));
    }

    let _one = db::file_change().await;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(broken)?;
    let still = standing(&mut tx, uuid).await.map_err(broken)?.is_some_and(|r| r.id == record.id);
    let rows = unchanged(&mut tx, &record).await.map_err(broken)?.filter(|_| still);
    let (asset, old, subclips) = rows.ok_or_else(|| conflict("changed_since"))?;
    let before: Before = serde_json::from_str(&record.before_json).map_err(|e| broken(sqlx::Error::Decode(e.into())))?;
    let asset_after =
        MediaAsset { trim_in_ms: before.trim_in_ms, trim_out_ms: before.trim_out_ms, ..with_file_of(&asset, &old) };
    // What a person gave it since then stays.
    let back = |now: &String, left: &String, was: String| if now == left { was } else { now.clone() };
    let new_after = MediaAsset {
        trim_in_ms: before.new_trim_in_ms,
        trim_out_ms: before.new_trim_out_ms,
        rating: back(&old.rating, &before.rating, before.new_rating),
        tp: back(&old.tp, &before.tp, before.new_tp),
        display_name: back(&old.display_name, &before.bin_name, before.new_name),
        virtual_folder: back(&old.virtual_folder, &before.folder, before.new_folder),
        original_virtual_folder: None,
        deleted_at: None,
        ..with_file_of(&old, &asset)
    };
    let subclips_after: Vec<MediaAsset> = subclips
        .iter()
        .map(|s| {
            // `unchanged` has compared them: each is there.
            let (_, trim_in_ms, trim_out_ms) = before.subclips.iter().find(|b| b.0 == s.uuid).cloned().unwrap_or_default();
            judged_again(&MediaAsset { trim_in_ms, trim_out_ms, ..s.clone() }, &asset_after)
        })
        .collect();
    for row in [&asset_after, &new_after].into_iter().chain(&subclips_after) {
        db::save_with_new_file(&mut tx, row).await.map_err(broken)?;
    }
    sqlx::query("UPDATE asset_replacements SET undone_at = ?1, sidecars_done = 0 WHERE id = ?2")
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(record.id)
        .execute(&mut *tx)
        .await
        .map_err(broken)?;
    tx.commit().await.map_err(broken)?;
    drop(_one);

    tracing::info!("Asset {} has its file from before replacement {} again", asset_after.uuid, record.id);
    if let Err(e) = settle(pool, record.id).await {
        tracing::warn!("Replacement {} is written into the sidecars later: {e}", record.id);
    }
    let touched = [&asset_after, &new_after].into_iter().chain(&subclips_after).map(|a| a.uuid.clone()).collect();
    Ok((answer, touched))
}

/// Carry a replacement into the two sidecars, which are what Aether reads while
/// this service is down. What fails is tried again by [`settle_the_rest`].
async fn settle(pool: &SqlitePool, id: i64) -> Result<(), String> {
    let sql = format!("{RECORD} WHERE id = ?1");
    let record: Record =
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(id).fetch_one(pool).await.map_err(|e| e.to_string())?;
    // The new master first: it is the one that must play.
    for path in [&record.new_path, &record.old_path] {
        sidecar_follows(pool, path, [&record.asset_uuid, &record.old_uuid]).await?;
    }
    // Not when it was undone meanwhile: that has its own turn.
    sqlx::query("UPDATE asset_replacements SET sidecars_done = 1 WHERE id = ?1 AND undone_at IS ?2")
        .bind(id)
        .bind(&record.undone_at)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// The registry decides whose file it is. Read again after the write, so that of
/// a trim and a replacement at the same moment the later one stays.
async fn sidecar_follows(pool: &SqlitePool, path: &str, uuids: [&str; 2]) -> Result<(), String> {
    let row = || async {
        sqlx::query_as::<_, (String, i64, i64)>(
            "SELECT uuid, trim_in_ms, trim_out_ms FROM media_assets
              WHERE current_path = ?1 AND parent_uuid IS NULL
              ORDER BY uuid IN (?2, ?3) DESC, rowid LIMIT 1",
        )
        .bind(path)
        .bind(uuids[0])
        .bind(uuids[1])
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())
    };
    let mut now = row().await?;
    for _ in 0..10 {
        let Some((uuid, trim_in_ms, trim_out_ms)) = now.clone() else { return Ok(()) };
        let media = std::path::PathBuf::from(path);
        tokio::task::spawn_blocking(move || {
            crate::identity::patch_sidecar_owner(&media, &uuid, trim_in_ms, trim_out_ms)
        })
        .await
        .map_err(|e| e.to_string())??;
        let then = std::mem::replace(&mut now, row().await?);
        if then == now {
            return Ok(());
        }
    }
    Err("it changes all the time".into())
}

/// Replacements whose sidecars were not written: the service died, or the share
/// was away. How many still are not.
pub async fn settle_the_rest(pool: &SqlitePool) -> usize {
    let left: Vec<i64> = sqlx::query_scalar("SELECT id FROM asset_replacements WHERE sidecars_done = 0 ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap_or_else(|e| {
            tracing::error!("Replacements with open sidecars cannot be read: {}", e);
            Vec::new()
        });
    let mut open = 0;
    for id in left {
        if let Err(e) = settle(pool, id).await {
            tracing::debug!("Replacement {id} is not in the sidecars yet: {e}");
            open += 1;
        }
    }
    open
}

/// The sidecar of `path` was written whole, for `uuid`. If that plays another
/// file by now, it says the wrong thing.
pub async fn sidecar_was_written(pool: &SqlitePool, uuid: &str, path: &str) {
    if matches!(db::still_plays(pool, uuid, path).await, Ok(true)) {
        return;
    }
    let again = sqlx::query("UPDATE asset_replacements SET sidecars_done = 0 WHERE old_path = ?1 OR new_path = ?1")
        .bind(path)
        .execute(pool)
        .await;
    if let Err(e) = again {
        tracing::warn!("The sidecar of {path} may name the wrong asset: {e}");
    }
    settle_the_rest(pool).await;
}

/// Did an asset stop playing this file a short time ago?
pub async fn recently_replaced(pool: &SqlitePool, path: &str) -> Result<bool, sqlx::Error> {
    let since = (chrono::Utc::now() - chrono::Duration::hours(KEPT_HOURS)).to_rfc3339();
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM asset_replacements
          WHERE (old_path = ?1 AND undone_at IS NULL AND replaced_at > ?2)
             OR (new_path = ?1 AND undone_at > ?2))",
    )
    .bind(path)
    .bind(since)
    .fetch_one(pool)
    .await
}

/// What is in the recycle bin and stays there when that is emptied, and since
/// when it is not played any more: those that [`recently_replaced`] keeps.
async fn kept_in_bin(pool: &SqlitePool) -> Result<Vec<(String, String)>, sqlx::Error> {
    let since = (chrono::Utc::now() - chrono::Duration::hours(KEPT_HOURS)).to_rfc3339();
    sqlx::query_as(
        "SELECT m.uuid, MAX(COALESCE(r.undone_at, r.replaced_at)) FROM asset_replacements r
           JOIN media_assets m ON m.current_path = CASE WHEN r.undone_at IS NULL THEN r.old_path ELSE r.new_path END
          WHERE COALESCE(r.undone_at, r.replaced_at) > ?1 AND m.deleted_at IS NOT NULL
          GROUP BY m.uuid ORDER BY m.uuid",
    )
    .bind(since)
    .fetch_all(pool)
    .await
}

/// The asset that got another file instead of the one made of this source, when,
/// and whether a person wants the source all the same.
pub async fn replaced_source(
    pool: &SqlitePool,
    fingerprint: i64,
    sha256: &str,
) -> Result<Option<(String, String, bool)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT asset_uuid, replaced_at, source_released FROM asset_replacements
          WHERE old_fingerprint = ?1 AND old_source_sha256 = ?2 AND undone_at IS NULL
          ORDER BY id DESC LIMIT 1",
    )
    .bind(fingerprint)
    .bind(sha256)
    .fetch_optional(pool)
    .await
}

/// A person wants this source ingested. Not the others that the same asset had.
pub async fn release_source(pool: &SqlitePool, fingerprint: i64, sha256: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE asset_replacements SET source_released = 1
          WHERE old_fingerprint = ?1 AND old_source_sha256 = ?2 AND undone_at IS NULL",
    )
    .bind(fingerprint)
    .bind(sha256)
    .execute(pool)
    .await?;
    Ok(())
}

/// Which of these assets played another file until a short time ago, and may
/// play it still: the row on air keeps its file to the end. A sub-clip plays
/// that of its parent.
pub async fn was_file_of(pool: &SqlitePool, uuids_json: &str) -> Result<Vec<(String, String)>, sqlx::Error> {
    let since = (chrono::Utc::now() - chrono::Duration::hours(KEPT_HOURS)).to_rfc3339();
    sqlx::query_as(
        "SELECT CASE WHEN r.undone_at IS NULL THEN r.old_path ELSE r.new_path END, j.value
           FROM json_each(?1) j
           LEFT JOIN media_assets m ON m.uuid = j.value
           JOIN asset_replacements r ON r.asset_uuid IN (j.value, m.parent_uuid)
          WHERE COALESCE(r.undone_at, r.replaced_at) > ?2",
    )
    .bind(uuids_json)
    .bind(since)
    .fetch_all(pool)
    .await
}

fn enabled(state: &ServerState) -> bool {
    state.config.lock().ingestion.replace_file
}

fn tell(state: &ServerState, touched: Vec<String>) {
    for uuid in touched {
        state.jobs.broadcast("assets_changed", &json!({ "uuid": uuid }).to_string());
    }
}

pub(crate) async fn post_replace(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
    Json(req): Json<Request>,
) -> Result<Response, Refusal> {
    if !enabled(&state) {
        return Err(conflict("replace_disabled"));
    }
    if !crate::server::is_canonical_uuid(&req.with_uuid) {
        return Err(refuse(422, "bad_with_uuid"));
    }
    // To its end also when the caller goes away: the registry and the sidecars
    // belong together.
    let work = {
        let state = state.clone();
        tokio::spawn(async move {
            let (answer, touched) = replace(&state.pool, &uuid, &req).await?;
            tell(&state, touched);
            Ok(answer)
        })
    };
    finish(work).await
}

pub(crate) async fn post_undo(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
    body: Option<Json<UndoRequest>>,
) -> Result<Response, Refusal> {
    let dry_run = body.is_some_and(|b| b.dry_run);
    let work = tokio::spawn(async move {
        let (answer, touched) = undo(&state.pool, &uuid, dry_run).await?;
        tell(&state, touched);
        Ok(answer)
    });
    finish(work).await
}

async fn finish(work: tokio::task::JoinHandle<Result<serde_json::Value, Refusal>>) -> Result<Response, Refusal> {
    let answer = work.await.unwrap_or_else(|e| {
        tracing::error!("Replace file: {}", e);
        Err(refuse(500, "internal_error"))
    })?;
    Ok(Json(answer).into_response())
}

pub(crate) async fn get_kept_in_bin(State(state): State<ServerState>) -> Result<Response, Refusal> {
    let kept = kept_in_bin(&state.pool).await.map_err(broken)?;
    let kept: Vec<_> = kept.into_iter().map(|(uuid, at)| json!({ "uuid": uuid, "replaced_at": at })).collect();
    Ok(Json(json!({ "hours": KEPT_HOURS, "kept": kept })).into_response())
}

pub(crate) async fn get_replacement(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
) -> Result<Response, Refusal> {
    let mut conn = state.pool.acquire().await.map_err(broken)?;
    if db::row_of(&mut conn, &uuid).await.map_err(broken)?.is_none() {
        return Err(refuse(404, "asset_not_found"));
    }
    let record = standing(&mut conn, &uuid).await.map_err(broken)?;
    drop(conn);
    let replacement = match record {
        None => serde_json::Value::Null,
        Some(r) => {
            let why = why_not(&state.pool, &r).await.map_err(broken)?;
            json!({
                "asset_uuid": r.asset_uuid,
                "old_uuid": r.old_uuid,
                "replaced_at": r.replaced_at,
                "undo": { "possible": why.is_none(), "reason": why },
            })
        }
    };
    Ok(Json(json!({ "enabled": enabled(&state), "replacement": replacement })).into_response())
}
