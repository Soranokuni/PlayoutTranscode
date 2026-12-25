//! Thumbnail, filmstrip and waveform of a published file (`analysis` on the
//! asset).
//!
//! Made after the publish, so `ready` never waits for them, and from the
//! published file, so they show what goes on air. They are kept in the data
//! folder and not beside the media: CasparCG's scanner reads every file it finds
//! in there, whatever its extension.
//!
//! The filmstrip and the waveform belong to the file, and a sub-clip shares
//! them with its parent. The thumbnail belongs to the row, from inside its trim.
//! Whether a thumbnail still fits the trim is worked out from the row, so a new
//! trim needs no message here. Nothing in this module can change an asset, a
//! trim or a status, and everything it makes can be thrown away and made again.

use crate::bootstrap::ToolPaths;
use crate::db::{self, MediaAsset};
use crate::jobs::JobQueue;
use crate::service_handle::ServiceHandle;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) const TILE_W: usize = 160;
pub(crate) const TILE_H: usize = 90;
const MAX_TILES: i64 = 60;
/// Up to here every picture is decoded; above, only the keyframes that are shown.
const SHORT_MS: i64 = 40_000;
const SHORT_TILES: i64 = 20;

/// The small picture a thumbnail is judged by.
const LOOK_W: usize = 64;
const LOOK_H: usize = 36;
/// How long the picture has to hold still in brightness around a thumbnail.
const LOOK_MS: i64 = 1_200;
const LOOK_STEP_MS: i64 = 200;

const RATE: usize = 48_000;
const MAX_POINTS: i64 = 4_000;
/// Level of byte 0, as in Aether's `audioPeaks.ts`. 255 is 0 dBFS.
const FLOOR_DB: f64 = -72.0;

/// Never fill the volume the registry lives on.
const MIN_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// After trouble that is not the file's: until the next file, and until the same
/// one again.
const PAUSE: Duration = Duration::from_secs(30);
const LATER: Duration = Duration::from_secs(300);
/// Sound and picture do not end together to the frame.
const END_TOLERANCE_MS: i64 = 2_000;
/// A file that is gone while its folder is there.
const LATER_IF_GONE: Duration = Duration::from_secs(60 * 60);

/// How fast a waveform may read an old file, in times real time. About 40 MB/s
/// at the usual bitrate, on a disk that CasparCG may be playing from.
const BACKLOG_SOUND_RATE: u32 = 20;
const SOUND_BYTES_PER_SEC: u64 = 48_000 * 4;
/// The same for a whole decode, which FFmpeg paces itself. From about 7 up, a
/// wait makes it fall behind by more than the 0.3 s it allows (FFmpeg 8): it
/// starts to count anew at every packet, and comes down to real time.
const BACKLOG_DECODE_RATE: &str = "5";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
#[cfg(windows)]
const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Thumb,
    Filmstrip,
    Waveform,
}

impl Kind {
    pub fn content_type(self) -> &'static str {
        match self {
            Kind::Waveform => "application/json",
            _ => "image/jpeg",
        }
    }
}

/// What there is of a file, for every row that plays it. In `previews_json`,
/// which stays empty until both were made, or could not be.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shared {
    pub filmstrip: bool,
    pub waveform: bool,
    /// The file has no sound, so there is no waveform to make. Rows from before
    /// this was noted look like a failure, and are tried once more on request.
    pub silent: bool,
    /// Somebody asked for what failed: one more try, which takes this away again
    /// ([`db::forget_failed_previews`]).
    pub again: bool,
}

impl Shared {
    /// Nothing failed.
    pub fn is_complete(&self) -> bool {
        self.filmstrip && (self.waveform || self.silent)
    }
}

/// `<data>/previews`, beside the registry. `None` for one in memory.
pub fn dir_of(pool: &SqlitePool) -> Option<PathBuf> {
    let options = pool.connect_options();
    let file = options.get_filename();
    let dir = file.parent()?;
    file.is_file().then(|| dir.join("previews"))
}

/// Where the preview of a row is, whether it is there or not.
pub fn file_of(dir: &Path, kind: Kind, uuid: &str, current_path: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let of_the_file = || {
        let hash = format!("{:x}", Sha256::digest(current_path.as_bytes()));
        hash[..32].to_string()
    };
    dir.join(match kind {
        Kind::Thumb => format!("{uuid}.thumb.jpg"),
        Kind::Filmstrip => format!("{}.film.jpg", of_the_file()),
        Kind::Waveform => format!("{}.wave.json", of_the_file()),
    })
}

/// The end of the part that plays. 0 meant "to the end" in old rows.
fn out_ms(a: &MediaAsset) -> i64 {
    if a.trim_out_ms > 0 { a.trim_out_ms } else { a.duration_ms }
}

/// Where the thumbnail of a row is from, if it is inside its trim.
pub fn valid_thumb(a: &MediaAsset) -> Option<i64> {
    a.thumb_ms.filter(|ms| (a.trim_in_ms..out_ms(a)).contains(ms))
}

pub fn shared_of(a: &MediaAsset) -> Option<Shared> {
    serde_json::from_str(a.previews_json.as_deref()?).ok()
}

/// Remove what belonged to a row that is gone. `last` when no other row plays
/// its file: then nothing here reads that file any more when this returns, so
/// that it can be deleted.
pub async fn forget(pool: &SqlitePool, uuid: &str, current_path: &str, last: bool) {
    if last {
        let_go(current_path).await;
    }
    let Some(dir) = dir_of(pool) else { return };
    let kinds: &[Kind] = if last {
        &[Kind::Thumb, Kind::Filmstrip, Kind::Waveform]
    } else {
        &[Kind::Thumb]
    };
    let files: Vec<PathBuf> = kinds.iter().map(|k| file_of(&dir, *k, uuid, current_path)).collect();
    let _ = tokio::task::spawn_blocking(move || files.iter().for_each(|f| remove(f))).await;
}

/// The published files that are being read here. Windows does not delete a file
/// that FFmpeg has open.
static READING: parking_lot::Mutex<Vec<(String, Arc<AtomicBool>)>> = parking_lot::Mutex::new(Vec::new());

/// Held while a file is read, here or by a player. The flag tells the reader to
/// stop.
pub(crate) struct Reading(Arc<AtomicBool>);

impl Reading {
    pub(crate) fn of(path: &str) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        READING.lock().push((path.to_string(), stop.clone()));
        Self(stop)
    }

    /// Returns when the reader has to stop. For one that is no child.
    pub(crate) fn told_to_stop(&self) -> impl std::future::Future<Output = ()> {
        let stop = self.0.clone();
        async move {
            while !stop.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        READING.lock().retain(|(_, stop)| !Arc::ptr_eq(stop, &self.0));
    }
}

#[cfg(test)]
pub(crate) fn is_read(path: &str) -> bool {
    READING.lock().iter().any(|(p, _)| p == path)
}

/// Stop reading a file, and wait until that is so.
async fn let_go(path: &str) {
    // A child is looked at ten times a second and killed at once.
    for _ in 0..100 {
        let mut free = true;
        for (_, stop) in READING.lock().iter().filter(|(p, _)| p == path) {
            stop.store(true, Ordering::SeqCst);
            free = false;
        }
        if free {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tracing::warn!("Previews: {} is still being read", path);
}

fn remove(path: &Path) {
    if let Err(e) = std::fs::remove_file(path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!("Could not remove {}: {}", path.display(), e);
        }
    }
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

/// What decides whether a preview may be made now.
#[derive(Debug, Clone, Copy, Default)]
pub struct Situation {
    pub paused: bool,
    /// Aether is on air here, or was when it was last heard.
    pub on_air: bool,
    /// ... and says that playout is short of time.
    pub tight: bool,
    /// An ingest runs or is about to.
    pub busy: bool,
    pub light: bool,
    /// No Aether ever reported here, so nobody knows what is on air, and the
    /// operator did not ask for the old files either.
    pub unasked: bool,
}

/// What old files wait for, for the status. What somebody can do something
/// about comes first.
fn in_the_way(s: Situation) -> Option<&'static str> {
    [(s.light, "light"), (s.unasked, "start"), (s.on_air, "on_air"), (s.paused, "paused"), (s.busy, "ingest")]
        .into_iter()
        .find_map(|(is, why)| is.then_some(why))
}

/// `due`: a file that was just ingested or cut, which somebody is waiting to
/// see. Anything else is catching up, and gives way to everything.
pub fn may_run(due: bool, s: Situation) -> bool {
    if due {
        !(s.paused || s.on_air && s.tight)
    } else {
        in_the_way(s).is_none()
    }
}

/// For the status of the service.
#[derive(Debug, Default)]
pub struct Progress {
    /// There is a worker.
    works: AtomicBool,
    light: AtomicBool,
    active: AtomicBool,
    backlog: AtomicUsize,
    /// The operator wants the old files now. Until they are done, or the run ends.
    asked: AtomicBool,
    /// There is a worker that makes the previews of a single file when asked.
    takes_single: AtomicBool,
    /// The files somebody asked for by hand, and whether the worker has yet to
    /// hear of it. In memory: on disk `preview_due` marks every new file, which
    /// the light profile leaves alone.
    single: parking_lot::Mutex<HashMap<String, bool>>,
    wake: tokio::sync::Notify,
}

impl Progress {
    pub(crate) fn situation(&self, handle: &ServiceHandle) -> Situation {
        let guard = &handle.air_guard;
        Situation {
            paused: handle.slots.paused_since().is_some(),
            on_air: guard.mode() == crate::air_guard::Mode::Guarded,
            tight: guard.playout_is_tight(),
            busy: !handle.slots.idle(),
            light: self.light.load(Ordering::SeqCst),
            unasked: !guard.was_ever_heard() && !self.asked.load(Ordering::SeqCst),
        }
    }

    fn status(&self, handle: &ServiceHandle) -> serde_json::Value {
        let backlog = self.backlog.load(Ordering::SeqCst);
        serde_json::json!({
            "active": self.active.load(Ordering::SeqCst),
            "backlog": backlog,
            // Null when nothing is in the way, or nothing is left.
            "waiting_for": if backlog == 0 { None } else { in_the_way(self.situation(handle)) },
            "asked": self.asked.load(Ordering::SeqCst),
        })
    }
}

impl ServiceHandle {
    pub fn previews_status(&self) -> serde_json::Value {
        self.previews.status(self)
    }

    /// The operator starts or stops the catching up with old files. It reads
    /// each of them, from the disk that may be on air.
    pub fn catch_up(&self, on: bool) -> Result<(), &'static str> {
        let p = &self.previews;
        if on && !p.works.load(Ordering::SeqCst) {
            return Err("not_running");
        }
        if on && p.light.load(Ordering::SeqCst) {
            return Err("light");
        }
        p.asked.store(on, Ordering::SeqCst);
        p.wake.notify_one();
        Ok(())
    }

    /// Somebody wants to see the previews of this one file, in any profile.
    /// Under the rules of a new file, and before everything else that is old.
    pub fn make_previews_of(&self, uuid: &str) -> Result<(), &'static str> {
        let p = &self.previews;
        if !p.takes_single.load(Ordering::SeqCst) {
            return Err("not_running");
        }
        p.single.lock().insert(uuid.to_string(), true);
        p.wake.notify_one();
        Ok(())
    }
}

/// While there is a worker. Gone with it, however it ends: the next run asks again.
struct Working(Arc<Progress>);

impl Working {
    fn new(progress: &Arc<Progress>, light: bool) -> Self {
        progress.light.store(light, Ordering::SeqCst);
        // Asked for in the moment the last run ended.
        progress.asked.store(false, Ordering::SeqCst);
        progress.single.lock().clear();
        progress.works.store(true, Ordering::SeqCst);
        Self(progress.clone())
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        let p = &self.0;
        for flag in [&p.works, &p.active, &p.asked, &p.takes_single] {
            flag.store(false, Ordering::SeqCst);
        }
        p.backlog.store(0, Ordering::SeqCst);
    }
}

#[derive(Clone)]
pub struct Worker {
    pub handle: ServiceHandle,
    pub generation: u64,
    pub jobs: JobQueue,
    pub pool: Arc<SqlitePool>,
    pub tools: ToolPaths,
    pub light: bool,
    /// Whether to make previews by itself.
    pub previews: bool,
    /// Whether to make those of a file that somebody asks for.
    pub on_request: bool,
    /// Whether to look for black, silence and freeze in files that were
    /// published without it. A whole decode of each, so after everything else.
    pub findings: bool,
}

/// What was set aside, and until when. By asset, and whether it is the findings.
type Later = HashMap<(String, bool), Instant>;

/// One thing to do. The previews of a file are one, whatever is missing of them.
#[derive(Debug, Clone)]
struct Task {
    row: db::PreviewCandidate,
    findings: bool,
}

impl Task {
    fn key(&self) -> (String, bool) {
        (self.row.uuid.clone(), self.findings)
    }
}

/// Whether what the operator asked for is done. What cannot be made is no
/// reason to go on; a disk that is full or a share that is away for a while is.
fn old_ones_are_done(todo: &[Task], later: &Later) -> bool {
    let soon = Instant::now() + LATER;
    todo.iter().all(|t| t.row.due || later.get(&t.key()).is_some_and(|until| *until > soon))
}

impl Worker {
    async fn todo(&self) -> Result<Vec<Task>, sqlx::Error> {
        let mut todo = Vec::new();
        let single = &self.handle.previews.single;
        let asked: HashSet<String> = single.lock().keys().cloned().collect();
        if self.previews || !asked.is_empty() {
            let mut rows = db::preview_candidates(&self.pool).await?;
            // Made, or hopeless. Not one that was asked for again just now.
            single.lock().retain(|uuid, news| *news || !asked.contains(uuid) || rows.iter().any(|r| r.uuid == *uuid));
            rows.retain(|r| self.previews || asked.contains(&r.uuid));
            todo.extend(rows.into_iter().map(|mut row| {
                row.due |= asked.contains(&row.uuid);
                Task { row, findings: false }
            }));
        }
        if self.findings && !self.light {
            let rows = db::analysis_candidates(&self.pool).await?;
            todo.extend(rows.into_iter().map(|uuid| Task {
                row: db::PreviewCandidate { uuid, due: false, tries: 0 },
                findings: true,
            }));
        }
        Ok(todo)
    }

    fn situation(&self) -> Situation {
        self.handle.previews.situation(&self.handle)
    }

    /// Runs beside the ingest for as long as its run lasts, one file at a time.
    pub async fn run(self) {
        let Some(dir) = dir_of(&self.pool) else { return };
        let progress = &self.handle.previews;
        let _working = Working::new(progress, self.light);
        let by_itself = self.previews || self.findings;
        progress.works.store(by_itself, Ordering::SeqCst);
        progress.takes_single.store(self.on_request, Ordering::SeqCst);
        // Not even a look at the folder before somebody asks.
        while !by_itself && progress.single.lock().is_empty() {
            progress.wake.notified().await;
        }
        if let Err(e) = tidy(&self.pool, &dir).await {
            tracing::warn!("Previews: the folder could not be checked: {}", e);
        }
        // Rows to come back to later, for a reason that is not in the file.
        let mut later: Later = HashMap::new();
        // Whole decodes that something came between. They begin at the start again,
        // so a film that never gets the hour it needs must not hold up the rest.
        let mut cut_short: HashMap<String, u32> = HashMap::new();
        let mut said = String::new();
        let mut unannounced = false;
        let mut announced = Instant::now();
        loop {
            let asked = progress.asked.load(Ordering::SeqCst);
            for (uuid, news) in progress.single.lock().iter_mut().filter(|(_, news)| **news) {
                *news = false;
                later.remove(&(uuid.clone(), false));
            }
            let found = self.todo().await;
            let known = found.is_ok();
            let mut todo = found.unwrap_or_else(|e| {
                tracing::warn!("Previews: could not read the registry: {}", e);
                Vec::new()
            });
            later.retain(|_, until| *until > Instant::now());
            let done = known && old_ones_are_done(&todo, &later);
            let waiting = todo.len();
            todo.retain(|t| !later.contains_key(&t.key()));
            todo.sort_by_key(|t| (t.findings, !t.row.due, if t.findings { cut_short.get(&t.row.uuid).copied().unwrap_or(0) } else { 0 }));
            let backlog = todo.iter().filter(|t| !t.row.due).count();
            progress.backlog.store(backlog, Ordering::SeqCst);
            if asked && done {
                progress.asked.store(false, Ordering::SeqCst);
            }

            // Old files are told in groups: each one would make every open
            // library read its whole list again.
            if unannounced && (backlog == 0 || announced.elapsed() > Duration::from_secs(30)) {
                self.announce(None);
                unannounced = false;
                announced = Instant::now();
            }

            let now = self.situation();
            let Some(task) = todo.into_iter().find(|t| may_run(t.row.due, now)) else {
                // What is in the way ends without telling.
                let look_again = Duration::from_secs(if waiting == 0 { 24 * 60 * 60 } else { 5 });
                tokio::select! {
                    _ = self.jobs.library_change() => {}
                    _ = progress.wake.notified() => {}
                    _ = tokio::time::sleep(look_again) => {}
                }
                continue;
            };

            progress.active.store(true, Ordering::SeqCst);
            let next = &task.row;
            let made = if task.findings { self.look_at(&next.uuid, &later).await } else { self.make_one(&dir, next).await };
            progress.active.store(false, Ordering::SeqCst);
            match made {
                Ok(()) if next.due => self.announce(Some(&next.uuid)),
                Ok(()) => unannounced = true,
                Err(Failure::Interrupted) if task.findings => {
                    *cut_short.entry(next.uuid.clone()).or_default() += 1;
                }
                Err(Failure::Interrupted) => {}
                Err(Failure::NoFile) => {
                    progress.single.lock().remove(&next.uuid);
                    later.insert(task.key(), Instant::now() + LATER_IF_GONE);
                }
                Err(Failure::NotNow(why)) => {
                    // A share that is away, or a full disk, is the same for the
                    // next file: no reason to run through all of them.
                    if why != said {
                        tracing::warn!("Previews: {}", why);
                    }
                    said = why;
                    later.insert(task.key(), Instant::now() + LATER);
                    let _ = tokio::time::timeout(PAUSE, self.jobs.library_change()).await;
                }
                Err(Failure::Bad(why)) => {
                    tracing::warn!(uuid = %next.uuid, "No preview: {}", why);
                    // After three of them the row is no candidate, until its
                    // trim or its file is another one.
                    if task.findings {
                        // Not soon: it is a whole decode. But the share may have
                        // gone away in the middle, or a scanner held the sidecar.
                        later.insert(task.key(), Instant::now() + Duration::from_secs(24 * 60 * 60));
                    } else if db::count_failed_preview(&self.pool, &next.uuid).await.is_err() {
                        later.insert(task.key(), Instant::now() + LATER);
                    }
                }
            }
        }
    }

    fn announce(&self, uuid: Option<&str>) {
        self.jobs
            .broadcast("assets_changed", &serde_json::json!({ "uuid": uuid }).to_string());
    }

    /// The row as it is now, with its file held.
    async fn hold(&self, uuid: &str) -> Result<Option<(MediaAsset, Reading)>, Failure> {
        let Some(asset) = self.row(uuid).await? else { return Ok(None) };
        let reading = Reading::of(&asset.current_path);
        // Once more: who deletes the row first and then waits for the readers
        // has either been seen here or sees this one.
        let again = self.row(uuid).await?;
        Ok(again.filter(|a| a.current_path == asset.current_path).map(|a| (a, reading)))
    }

    /// Out of the bin as well: `preview_candidates` names some that are in it, and
    /// one that is not found here would be named again at once, for ever.
    async fn row(&self, uuid: &str) -> Result<Option<MediaAsset>, Failure> {
        db::find_by_uuid_raw(&self.pool, uuid).await.map_err(no_answer)
    }

    /// Black, silence and freeze of an old file, for the registry and its sidecar.
    async fn look_at(&self, uuid: &str, later: &Later) -> Result<(), Failure> {
        let Some((asset, reading)) = self.hold(uuid).await? else { return Ok(()) };
        // Thrown away since it was listed: no reason for a whole decode.
        if asset.deleted_at.is_some() {
            return Ok(());
        }
        let found = {
            let work = self.work(Path::new(""), false, &reading, &asset, |m, a| m.findings(a));
            tokio::pin!(work);
            loop {
                tokio::select! {
                    found = &mut work => break found?,
                    // Minutes of decoding, and somebody may wait for a thumbnail.
                    _ = self.jobs.library_change(), if self.previews => {
                        let rows = db::preview_candidates(&self.pool).await.unwrap_or_default();
                        if rows.into_iter().any(|r| r.due && !later.contains_key(&(r.uuid, false))) {
                            reading.0.store(true, Ordering::SeqCst);
                        }
                    }
                    _ = self.handle.previews.wake.notified() => {
                        if !self.handle.previews.single.lock().is_empty() {
                            reading.0.store(true, Ordering::SeqCst);
                        }
                    }
                }
            }
        };
        let json = serde_json::to_string(&found).unwrap_or_default();
        // The sidecar first: once the registry has it, nobody comes back here.
        let (id, path) = (uuid.to_string(), asset.current_path.clone());
        let patched = tokio::task::spawn_blocking(move || {
            crate::identity::patch_sidecar_analysis(Path::new(&asset.current_path), &id, &found)
        });
        if let Ok(Err(e)) = patched.await {
            return Err(Failure::Bad(format!("the sidecar does not take the analysis: {e}")));
        }
        db::fill_analysis(&self.pool, uuid, &path, &json).await.map_err(no_answer)?;
        drop(reading);
        Ok(())
    }

    async fn make_one(&self, dir: &Path, next: &db::PreviewCandidate) -> Result<(), Failure> {
        let Some((asset, reading)) = self.hold(&next.uuid).await? else { return Ok(()) };

        // The one that is seen first. A failure of one is no failure of the other.
        let mut trouble = None;
        if valid_thumb(&asset).is_none() {
            match self.work(dir, next.due, &reading, &asset, |m, a| m.thumb(a)).await {
                Ok(ms) => {
                    // Gone, or with another file: then that one is due.
                    if db::save_thumb(&self.pool, &next.uuid, &asset.current_path, ms).await.map_err(no_answer)? == 0 {
                        self.gone(dir, &asset, &[Kind::Thumb]).await;
                    }
                }
                Err(Failure::Bad(why)) => trouble = Some(Failure::Bad(why)),
                Err(e) => return Err(e),
            }
        }
        if asset.previews_json.is_none() || shared_of(&asset).is_some_and(|s| s.again) {
            // At the last try with what there is, or it would never be shown.
            // One that was asked for after a failure is the last at once.
            let last = next.tries >= 2 || asset.previews_json.is_some();
            let shared = self.work(dir, next.due, &reading, &asset, move |m, a| m.shared(a, last)).await?;
            let json = serde_json::to_string(&shared).unwrap_or_default();
            if db::save_shared_previews(&self.pool, &asset.current_path, &json).await.map_err(no_answer)? == 0 {
                self.gone(dir, &asset, &[Kind::Filmstrip, Kind::Waveform]).await;
            }
        }
        trouble.map_or(Ok(()), Err)
    }

    /// On a thread of its own, and only as long as it may run.
    async fn work<T: Send + 'static>(
        &self,
        dir: &Path,
        due: bool,
        reading: &Reading,
        asset: &MediaAsset,
        make: impl FnOnce(&Maker, &MediaAsset) -> Result<T, Failure> + Send + 'static,
    ) -> Result<T, Failure> {
        let (worker, dir, a, let_go) = (self.clone(), dir.to_path_buf(), asset.clone(), reading.0.clone());
        tokio::task::spawn_blocking(move || {
            let stop = worker.clone();
            let _scope = crate::child::interrupt_scope(Arc::new(move || {
                let_go.load(Ordering::SeqCst)
                    || !stop.handle.is_current_run(stop.generation)
                    || !may_run(due, stop.situation())
            }));
            let maker = Maker { tools: &worker.tools, dir: &dir, gently: !due };
            maker.can_read(&a)?;
            make(&maker, &a)
        })
        .await
        .unwrap_or_else(|e| Err(Failure::Bad(format!("it panicked: {e}"))))
    }

    /// A row that was deleted meanwhile has nobody to delete these.
    async fn gone(&self, dir: &Path, asset: &MediaAsset, kinds: &[Kind]) {
        let files: Vec<PathBuf> = kinds.iter().map(|k| file_of(dir, *k, &asset.uuid, &asset.current_path)).collect();
        let _ = tokio::task::spawn_blocking(move || files.iter().for_each(|f| remove(f))).await;
    }
}

/// Bring the folder and the registry in line, once per start: what no row owns
/// goes, and what a row says it has but is not there is made again.
async fn tidy(pool: &SqlitePool, dir: &Path) -> Result<(), sqlx::Error> {
    // Nobody waits any more for what an earlier run did not make, or was not
    // asked to make: from here on that is catching up.
    db::nobody_waits_for_previews(pool).await?;
    let rows = db::preview_owners(pool).await?;
    let dir = dir.to_path_buf();
    let work = tokio::task::spawn_blocking(move || clean_folder(&dir, &rows)).await;
    let (lost_thumbs, lost_shared) = work.unwrap_or_default();
    for uuid in lost_thumbs {
        db::clear_thumb(pool, &uuid).await?;
    }
    for path in lost_shared {
        db::clear_shared_previews(pool, &path).await?;
    }
    Ok(())
}

/// Removes what no row owns. Returns the rows without the thumbnail, and the
/// files without the shared previews, that they are said to have.
fn clean_folder(dir: &Path, rows: &[db::PreviewOwner]) -> (Vec<String>, HashSet<String>) {
    let mut lost_thumbs = Vec::new();
    let mut lost_shared = HashSet::new();
    {
        let there: HashSet<PathBuf> = std::fs::read_dir(dir)
            .map(|entries| entries.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        let mut owned = HashSet::new();
        for row in rows {
            let file = |kind| file_of(dir, kind, &row.uuid, &row.current_path);
            let (thumb, film, wave) = (file(Kind::Thumb), file(Kind::Filmstrip), file(Kind::Waveform));
            if row.thumb_ms.is_some() && !there.contains(&thumb) {
                lost_thumbs.push(row.uuid.clone());
            }
            let has: Shared = row
                .previews_json
                .as_deref()
                .and_then(|j| serde_json::from_str(j).ok())
                .unwrap_or_default();
            if (has.filmstrip && !there.contains(&film)) || (has.waveform && !there.contains(&wave)) {
                lost_shared.insert(row.current_path.clone());
            }
            owned.extend([thumb, film, wave]);
        }
        for file in there.difference(&owned) {
            // Only what this module makes, should anybody keep a file here.
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            if [".thumb.jpg", ".film.jpg", ".wave.json", ".tmp"].iter().any(|end| name.ends_with(end)) {
                remove(file);
            }
        }
    }
    (lost_thumbs, lost_shared)
}

// ---------------------------------------------------------------------------
// What
// ---------------------------------------------------------------------------

/// How far FFmpeg came, from its last line of numbers.
fn decoded_ms(log: &str) -> Option<i64> {
    let at = log.rsplit("time=").find_map(|t| t.split_whitespace().next()?.split(':').map(|n| n.parse::<f64>().ok()).collect::<Option<Vec<_>>>())?;
    let [h, m, s] = at[..] else { return None };
    Some(((h * 3600.0 + m * 60.0 + s) * 1000.0).round() as i64)
}

fn no_answer(e: sqlx::Error) -> Failure {
    Failure::NotNow(format!("the registry did not answer: {e}"))
}

#[derive(Debug)]
pub(crate) enum Failure {
    /// The run ended or something more important came. Not a try.
    Interrupted,
    /// Says nothing about the file.
    NotNow(String),
    /// This one file is not there.
    NoFile,
    Bad(String),
}

impl From<std::io::Error> for Failure {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::Interrupted => Failure::Interrupted,
            _ => Failure::NotNow(e.to_string()),
        }
    }
}

pub(crate) struct Maker<'a> {
    pub(crate) tools: &'a ToolPaths,
    pub(crate) dir: &'a Path,
    /// For catching up: lowest priority, and a limit on the reading.
    pub(crate) gently: bool,
}

impl Maker<'_> {
    fn can_write(&self) -> Result<(), Failure> {
        std::fs::create_dir_all(self.dir)?;
        crate::processor::check_disk_space(self.dir, MIN_FREE_BYTES).map_err(Failure::NotNow)
    }

    fn can_read(&self, a: &MediaAsset) -> Result<(), Failure> {
        let file = Path::new(&a.current_path);
        if file.is_file() {
            return Ok(());
        }
        // Where its folder is away too, so are the other files.
        if file.parent().is_some_and(Path::is_dir) {
            return Err(Failure::NoFile);
        }
        Err(Failure::NotNow(format!("{} is not there", a.current_path)))
    }

    /// The filmstrip and the waveform. What is there from an earlier try, or
    /// from another row of the file, is not made again.
    fn shared(&self, a: &MediaAsset, last_try: bool) -> Result<Shared, Failure> {
        self.can_write()?;
        let film = file_of(self.dir, Kind::Filmstrip, &a.uuid, &a.current_path);
        let wave = file_of(self.dir, Kind::Waveform, &a.uuid, &a.current_path);
        // `None`: it failed.
        let made = |r: Result<bool, Failure>| match r {
            Err(Failure::Bad(why)) if last_try => {
                tracing::warn!(uuid = %a.uuid, "Previews: {}", why);
                Ok(None)
            }
            other => other.map(Some),
        };
        let filmstrip = made(if film.is_file() { Ok(true) } else { self.filmstrip(a, &film).map(|()| true) })?;
        let waveform = made(if wave.is_file() { Ok(true) } else { self.waveform(a, &wave) })?;
        Ok(Shared {
            filmstrip: filmstrip.is_some(),
            waveform: waveform == Some(true),
            silent: waveform == Some(false),
            again: false,
        })
    }

    fn findings(&self, a: &MediaAsset) -> Result<crate::analysis::Analysis, Failure> {
        let mut args = vec!["-readrate".to_string(), BACKLOG_DECODE_RATE.to_string()];
        args.extend(crate::analysis::args_for_a_file(&a.current_path));
        let timeout = Duration::from_secs(600) + Duration::from_millis(a.duration_ms.max(0) as u64 * 2);
        let (_, log) = self.ffmpeg_and_log(&args, timeout, read_all)?;
        let log = String::from_utf8_lossy(&log);
        // FFmpeg ends well where a file breaks off, or its share went away. What
        // was not seen must not be told as "nothing there".
        let seen = decoded_ms(&log).unwrap_or(0);
        if seen < a.duration_ms - END_TOLERANCE_MS {
            return Err(Failure::Bad(format!("only {seen} of {} ms could be read", a.duration_ms)));
        }
        let mut reader = crate::analysis::Reader::default();
        for line in log.lines() {
            reader.take(line);
        }
        Ok(reader.finish(a.duration_ms))
    }

    fn ffmpeg<T: Send + 'static>(
        &self,
        args: &[String],
        timeout: Duration,
        read: impl FnOnce(std::process::ChildStdout) -> T + Send + 'static,
    ) -> Result<T, Failure> {
        self.ffmpeg_and_log(args, timeout, read).map(|(answer, _)| answer)
    }

    pub(crate) fn ffmpeg_and_log<T: Send + 'static>(
        &self,
        args: &[String],
        timeout: Duration,
        read: impl FnOnce(std::process::ChildStdout) -> T + Send + 'static,
    ) -> Result<(T, Vec<u8>), Failure> {
        let mut cmd = Command::new(&self.tools.ffmpeg);
        cmd.args(["-hide_banner", "-nostdin", "-v", "error", "-y"]).args(args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let class = if self.gently { IDLE_PRIORITY_CLASS } else { BELOW_NORMAL_PRIORITY_CLASS };
            cmd.creation_flags(CREATE_NO_WINDOW | class);
        }
        let (status, result, stderr) = match crate::child::read_with_timeout(&mut cmd, timeout, read) {
            // It hangs on this file, and would every time.
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => return Err(Failure::Bad(format!("ffmpeg: {e}"))),
            other => other?,
        };
        match result {
            Some(r) if status.success() => Ok((r, stderr)),
            _ => {
                let text = String::from_utf8_lossy(&stderr);
                // The first one says why, those after it that it was in vain.
                let said: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
                Err(Failure::Bad(format!("ffmpeg: {}", said[said.len().saturating_sub(4)..].join(" | "))))
            }
        }
    }

    /// Tries a few moments of the part that plays, and takes the first that
    /// shows something and is not in a fade. If none does, the best of them:
    /// a clip that is black from end to end has a black thumbnail.
    fn thumb(&self, a: &MediaAsset) -> Result<i64, Failure> {
        self.can_write()?;
        let file = file_of(self.dir, Kind::Thumb, &a.uuid, &a.current_path);
        let (tmp, keep) = (file.with_extension("a.tmp"), file.with_extension("b.tmp"));
        let _tidy = RemoveOnDrop(vec![tmp.clone(), keep.clone()]);
        let mut best: Option<(f64, i64)> = None;
        let mut why = None;
        for from in thumb_moments(a.trim_in_ms, out_ms(a)) {
            let length = LOOK_MS.min(out_ms(a) - from);
            let shown = (length / LOOK_STEP_MS).max(1) / 2;
            let args = thumb_args(&a.current_path, from, length, shown, &tmp);
            let frames = match self.ffmpeg(&args, Duration::from_secs(60), read_all) {
                Ok(f) => f,
                Err(Failure::Bad(e)) => {
                    why = Some(e);
                    continue;
                }
                Err(e) => return Err(e),
            };
            let Some(look) = Look::of(&frames).filter(|_| tmp.is_file()) else { continue };
            if best.is_none_or(|(score, _)| look.score() > score) {
                std::fs::rename(&tmp, &keep)?;
                best = Some((look.score(), from + shown * LOOK_STEP_MS));
            }
            if look.is_good() {
                break;
            }
        }
        let (_, ms) = best.ok_or_else(|| {
            Failure::Bad(why.unwrap_or_else(|| "no picture could be decoded".into()))
        })?;
        std::fs::rename(&keep, &file)?;
        Ok(ms.min(out_ms(a) - 1))
    }

    fn filmstrip(&self, a: &MediaAsset, file: &Path) -> Result<(), Failure> {
        let tmp = file.with_extension("tmp");
        let list = file.with_extension("list.tmp");
        let _tidy = RemoveOnDrop(vec![tmp.clone(), list.clone()]);
        let keyframes: Vec<i64> = serde_json::from_str(&a.keyframe_offsets_json).unwrap_or_default();
        let tiles = tile_count(a.duration_ms);
        let args = if a.duration_ms <= SHORT_MS || keyframes.is_empty() {
            short_film_args(&a.current_path, a.duration_ms, tiles, &tmp)
        } else {
            std::fs::write(&list, film_list(&a.current_path, &tile_times(a.duration_ms, tiles, &keyframes)))?;
            long_film_args(&list, tiles, &tmp)
        };
        // The same pictures once more in gray, only to count them: a tile that
        // was not decoded would be a black one.
        let gray = self.ffmpeg(&args, Duration::from_secs(300), read_all)?;
        let decoded = gray.len() / (TILE_W * TILE_H);
        if decoded != tiles as usize || !tmp.is_file() {
            return Err(Failure::Bad(format!("{decoded} of {tiles} pictures for the filmstrip")));
        }
        std::fs::rename(&tmp, file)?;
        Ok(())
    }

    /// `false` for a file without sound.
    fn waveform(&self, a: &MediaAsset, file: &Path) -> Result<bool, Failure> {
        // `?`: no sound is not an error of the file.
        let args = ["-vn", "-i", &a.current_path, "-map", "0:a:0?", "-ac", "2", "-ar", "48000", "-f", "s16le", "pipe:1"].map(String::from);
        let duration_ms = a.duration_ms;
        let rate = self.gently.then_some(BACKLOG_SOUND_RATE);
        let timeout = Duration::from_secs(300) + Duration::from_millis(duration_ms.max(0) as u64 / 2);
        let read = self.ffmpeg(&args, timeout, move |pipe| read_sound(pipe, duration_ms, rate));
        let sound = match read {
            Ok(s) => s,
            Err(Failure::Bad(e)) if e.contains("does not contain any stream") => return Ok(false),
            Err(e) => return Err(e),
        };
        let json = serde_json::to_vec(&sound.finish()).map_err(std::io::Error::from)?;
        let tmp = file.with_extension("tmp");
        let _tidy = RemoveOnDrop(vec![tmp.clone()]);
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, file)?;
        Ok(true)
    }
}

struct RemoveOnDrop(Vec<PathBuf>);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        self.0.iter().for_each(|p| remove(p));
    }
}

fn read_all(mut pipe: std::process::ChildStdout) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = pipe.read_to_end(&mut buf);
    buf
}

/// With a rate, FFmpeg gets no further ahead than the pipe holds.
fn read_sound(mut pipe: impl Read, duration_ms: i64, rate: Option<u32>) -> Sound {
    let mut sound = Sound::new(duration_ms);
    let mut buf = vec![0u8; 1 << 16];
    let (started, mut bytes) = (Instant::now(), 0u64);
    loop {
        match pipe.read(&mut buf) {
            Ok(0) | Err(_) => return sound,
            Ok(n) => {
                sound.push(&buf[..n]);
                bytes += n as u64;
            }
        }
        if let Some(rate) = rate {
            let due = Duration::from_micros(bytes * 1_000_000 / SOUND_BYTES_PER_SEC / u64::from(rate));
            std::thread::sleep(due.saturating_sub(started.elapsed()));
        }
    }
}

pub(crate) fn secs(ms: i64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

/// Where to look for a thumbnail, best guesses first.
fn thumb_moments(from: i64, to: i64) -> Vec<i64> {
    let room = (to - from - LOOK_MS).max(0);
    let mut moments: Vec<i64> = Vec::new();
    for percent in [25, 40, 55, 70, 12, 85, 33, 62] {
        let at = from + room * percent / 100;
        if !moments.contains(&at) {
            moments.push(at);
        }
    }
    moments
}

/// Both fields of an interlaced picture as one full picture, without combing.
/// Progressive pictures pass untouched. It looks at one picture at a time and is
/// the dearest step, so it comes after the choice of pictures.
pub(crate) const NO_COMBING: &str = "estdif=mode=frame:deint=interlaced";

fn thumb_args(path: &str, from: i64, length: i64, shown: i64, jpeg: &Path) -> Vec<String> {
    let graph = format!(
        "[0:v:0]fps=1000/{LOOK_STEP_MS},{NO_COMBING},split[a][b];\
         [a]select=eq(n\\,{shown}),scale=480:270:force_original_aspect_ratio=decrease:out_range=full,setsar=1,format=yuvj420p[j];\
         [b]scale={LOOK_W}:{LOOK_H}:out_range=full,format=gray[g]"
    );
    [
        "-threads", "2", "-ss", &secs(from), "-t", &secs(length), "-i", path,
        "-filter_complex", &graph,
        "-map", "[j]", "-frames:v", "1", "-q:v", "4", "-f", "image2", "-update", "1", &jpeg.to_string_lossy(),
        "-map", "[g]", "-f", "rawvideo", "pipe:1",
    ]
    .map(String::from)
    .to_vec()
}

fn tile_count(duration_ms: i64) -> i64 {
    if duration_ms <= SHORT_MS {
        SHORT_TILES
    } else {
        (duration_ms / 2_000).min(MAX_TILES)
    }
}

/// The keyframe nearest to the middle of each tile's share of the file.
fn tile_times(duration_ms: i64, tiles: i64, keyframes: &[i64]) -> Vec<i64> {
    (0..tiles)
        .map(|i| {
            let middle = (2 * i + 1) * duration_ms / (2 * tiles);
            *keyframes.iter().min_by_key(|k| (*k - middle).abs()).unwrap_or(&0)
        })
        .collect()
}

/// A list for the concat demuxer: one picture at each of `times`.
fn film_list(path: &str, times: &[i64]) -> String {
    let quoted = path.replace('\'', r"'\''");
    times
        .iter()
        .map(|t| format!("file '{quoted}'\ninpoint {}\noutpoint {}\n", secs(*t), secs(t + 20)))
        .collect()
}

fn film_graph(before: &str, tiles: i64) -> String {
    format!(
        "[0:v:0]{before}{NO_COMBING},scale={TILE_W}:{TILE_H}:force_original_aspect_ratio=decrease:out_range=full,\
         pad={TILE_W}:{TILE_H}:-1:-1,setsar=1,split[a][b];\
         [a]format=yuvj420p,tile={tiles}x1[s];[b]format=gray[g]"
    )
}

fn film_outputs(jpeg: &Path) -> Vec<String> {
    [
        "-map", "[s]", "-frames:v", "1", "-q:v", "5", "-f", "image2", "-update", "1", &jpeg.to_string_lossy(),
        "-map", "[g]", "-fps_mode", "passthrough", "-f", "rawvideo", "pipe:1",
    ]
    .map(String::from)
    .to_vec()
}

fn long_film_args(list: &Path, tiles: i64, jpeg: &Path) -> Vec<String> {
    let mut args = [
        "-threads", "1", "-skip_frame", "nokey", "-f", "concat", "-safe", "0", "-i", &list.to_string_lossy(),
        "-filter_complex", &film_graph("", tiles),
    ]
    .map(String::from)
    .to_vec();
    args.extend(film_outputs(jpeg));
    args
}

/// Starts half a tile in, so that each tile shows the middle of its share. The
/// last picture is held, for a file whose length is not a whole number of them.
fn short_film_args(path: &str, duration_ms: i64, tiles: i64, jpeg: &Path) -> Vec<String> {
    let every = format!(
        "fps={}/{duration_ms}:start_time=0,tpad=stop_mode=clone:stop={tiles},trim=end_frame={tiles},",
        tiles * 1000
    );
    let mut args = [
        "-threads", "2", "-ss", &secs(duration_ms / (2 * tiles)), "-i", path,
        "-filter_complex", &film_graph(&every, tiles),
    ]
    .map(String::from)
    .to_vec();
    args.extend(film_outputs(jpeg));
    args
}

/// What a small gray copy says about a moment.
#[derive(Debug, Clone, Copy)]
struct Look {
    /// 0 to 255.
    brightness: f64,
    /// How much the picture differs from one flat colour.
    detail: f64,
    /// How much the brightness changes around it, as in a fade.
    change: f64,
}

impl Look {
    fn of(frames: &[u8]) -> Option<Self> {
        let (pictures, _) = frames.as_chunks::<{ LOOK_W * LOOK_H }>();
        let mean = |p: &[u8]| p.iter().map(|v| *v as f64).sum::<f64>() / p.len() as f64;
        let means: Vec<f64> = pictures.iter().map(|p| mean(p)).collect();
        let shown = pictures.get(pictures.len() / 2)?;
        let brightness = mean(shown);
        let variance = shown.iter().map(|v| (*v as f64 - brightness).powi(2)).sum::<f64>() / shown.len() as f64;
        let (low, high) = means.iter().fold((f64::MAX, f64::MIN), |(l, h), m| (l.min(*m), h.max(*m)));
        Some(Self { brightness, detail: variance.sqrt(), change: high - low })
    }

    fn is_good(&self) -> bool {
        self.brightness >= 24.0 && self.detail >= 8.0 && self.change <= 12.0
    }

    fn score(&self) -> f64 {
        self.detail.min(40.0) + self.brightness.min(60.0) - self.change.min(40.0)
    }
}

// ---------------------------------------------------------------------------
// Sound
// ---------------------------------------------------------------------------

/// The waveform file.
#[derive(Debug, Serialize)]
struct Wave {
    version: u32,
    duration_ms: i64,
    step_ms: i64,
    floor_db: f64,
    /// The peak of the louder channel in each step.
    peaks: Vec<u8>,
    loudness_step_ms: i64,
    /// Short-term loudness (3 s around the middle of each step), in LUFS. `null`
    /// for silence.
    loudness: Vec<Option<f64>>,
}

/// Folds 48 kHz stereo into a [`Wave`] as it arrives; hours of it are never in
/// memory.
struct Sound {
    duration_ms: i64,
    step_ms: i64,
    /// Bytes of a sample pair that was cut by the end of a read.
    rest: Vec<u8>,
    peak: u32,
    in_step: usize,
    peaks: Vec<u8>,
    channels: [KWeight; 2],
    energy: f64,
    in_block: usize,
    /// Mean square of both channels in each tenth of a second.
    blocks: Vec<f64>,
}

const BLOCK_MS: i64 = 100;

impl Sound {
    fn new(duration_ms: i64) -> Self {
        Self {
            duration_ms,
            step_ms: ((duration_ms + MAX_POINTS - 1) / MAX_POINTS).max(10),
            rest: Vec::new(),
            peak: 0,
            in_step: 0,
            peaks: Vec::new(),
            channels: Default::default(),
            energy: 0.0,
            in_block: 0,
            blocks: Vec::new(),
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let mut bytes = bytes;
        if !self.rest.is_empty() {
            let missing = (4 - self.rest.len()).min(bytes.len());
            self.rest.extend_from_slice(&bytes[..missing]);
            bytes = &bytes[missing..];
            if self.rest.len() < 4 {
                return;
            }
            let pair = std::mem::take(&mut self.rest);
            self.pair(&pair);
        }
        let (pairs, rest) = bytes.as_chunks::<4>();
        self.rest = rest.to_vec();
        pairs.iter().for_each(|p| self.pair(p));
    }

    fn pair(&mut self, p: &[u8]) {
        for (channel, b) in p.as_chunks::<2>().0.iter().enumerate() {
            let v = i16::from_le_bytes(*b);
            self.peak = self.peak.max(v.unsigned_abs() as u32);
            let weighted = self.channels[channel].next(v as f64 / 32768.0);
            self.energy += weighted * weighted;
        }
        self.in_step += 1;
        if self.in_step == self.step_ms as usize * RATE / 1000 {
            self.end_step();
        }
        self.in_block += 1;
        if self.in_block == BLOCK_MS as usize * RATE / 1000 {
            self.end_block();
        }
    }

    fn end_step(&mut self) {
        self.peaks.push(peak_byte(self.peak));
        (self.peak, self.in_step) = (0, 0);
    }

    fn end_block(&mut self) {
        self.blocks.push(self.energy / self.in_block as f64);
        (self.energy, self.in_block) = (0.0, 0);
    }

    fn finish(mut self) -> Wave {
        if self.in_step > 0 {
            self.end_step();
        }
        if self.in_block > 0 {
            self.end_block();
        }
        // The track and the picture need not end together.
        self.peaks.resize(((self.duration_ms + self.step_ms - 1) / self.step_ms).max(0) as usize, 0);
        let loudness_step_ms = ((self.duration_ms + MAX_POINTS / 2 - 1) / (MAX_POINTS / 2)).max(BLOCK_MS);
        let points = (self.duration_ms + loudness_step_ms - 1) / loudness_step_ms;
        let loudness = (0..points)
            .map(|i| {
                let first = (i * loudness_step_ms + loudness_step_ms / 2 - 1_500) / BLOCK_MS;
                let end = (first + 30).clamp(0, self.blocks.len() as i64) as usize;
                let window = self.blocks.get(first.max(0) as usize..end)?;
                let mean = window.iter().sum::<f64>() / window.len() as f64;
                let lufs = -0.691 + 10.0 * mean.log10();
                // The gate of BS.1770, below which it is no programme.
                (lufs > -70.0).then(|| (lufs * 10.0).round() / 10.0)
            })
            .collect();
        Wave {
            version: 1,
            duration_ms: self.duration_ms,
            step_ms: self.step_ms,
            floor_db: FLOOR_DB,
            peaks: self.peaks,
            loudness_step_ms,
            loudness,
        }
    }
}

fn peak_byte(peak: u32) -> u8 {
    let db = 20.0 * (peak as f64 / 32768.0).log10();
    ((db - FLOOR_DB) / -FLOOR_DB * 255.0).round().clamp(0.0, 255.0) as u8
}

/// The two filters of ITU-R BS.1770 at 48 kHz.
#[derive(Default)]
struct KWeight {
    shelf: [f64; 2],
    high_pass: [f64; 2],
}

impl KWeight {
    fn next(&mut self, x: f64) -> f64 {
        fn step(z: &mut [f64; 2], b: [f64; 3], a: [f64; 2], x: f64) -> f64 {
            let y = b[0] * x + z[0];
            z[0] = b[1] * x - a[0] * y + z[1];
            z[1] = b[2] * x - a[1] * y;
            y
        }
        let x = step(
            &mut self.shelf,
            [1.53512485958697, -2.69169618940638, 1.19839281085285],
            [-1.69065929318241, 0.73248077421585],
            x,
        );
        step(&mut self.high_pass, [1.0, -2.0, 1.0], [-1.99004745483398, 0.99007225036621], x)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_files_give_way_to_everything_and_new_ones_only_to_tight_playout() {
        let calm = Situation::default();
        assert!(may_run(true, calm) && may_run(false, calm));
        let check = |s: Situation| (may_run(true, s), may_run(false, s));
        assert_eq!(check(Situation { on_air: true, ..calm }), (true, false));
        assert_eq!(check(Situation { on_air: true, tight: true, ..calm }), (false, false));
        assert_eq!(check(Situation { busy: true, ..calm }), (true, false));
        assert_eq!(check(Situation { light: true, ..calm }), (true, false));
        assert_eq!(check(Situation { paused: true, ..calm }), (false, false));
        assert_eq!(check(Situation { unasked: true, ..calm }), (true, false));
    }

    /// A handle whose guard leaves the children of the other tests alone.
    fn quiet_handle() -> ServiceHandle {
        let mut handle = ServiceHandle::new();
        handle.air_guard = crate::air_guard::AirGuard::new(handle.slots.clone(), Box::new(|_| Ok(())));
        handle.slots.set_max(1);
        handle
    }

    fn hint(handle: &ServiceHandle, on_air: bool) {
        handle.air_guard.hint(crate::air_guard::HostHint { on_air, headroom: None }, true);
    }

    /// Aether of the station does not report yet. Until one does, the library is
    /// not read behind the operator's back, not after a restart either.
    #[test]
    fn old_files_wait_for_an_aether_that_reports_or_for_the_operator() {
        let handle = quiet_handle();
        assert_eq!(handle.catch_up(true), Err("not_running"));
        let run = Working::new(&handle.previews, false);
        let old_and_new = |h: &ServiceHandle| {
            let s = h.previews.situation(h);
            (may_run(false, s), may_run(true, s))
        };
        let waits_for = |h: &ServiceHandle| h.previews_status()["waiting_for"].clone();
        assert!(waits_for(&handle).is_null(), "nothing is left to do");
        handle.previews.backlog.store(3, Ordering::SeqCst);
        assert_eq!((old_and_new(&handle), waits_for(&handle)), ((false, true), "start".into()));

        // Asked for, and taken back. The rest still comes first.
        handle.catch_up(true).unwrap();
        assert_eq!((old_and_new(&handle), waits_for(&handle).is_null()), ((true, true), true));
        assert_eq!(handle.previews_status()["asked"], true);
        let slot = handle.slots.try_acquire();
        assert_eq!((old_and_new(&handle), waits_for(&handle)), ((false, true), "ingest".into()));
        drop(slot);
        handle.catch_up(false).unwrap();
        assert_eq!(waits_for(&handle), "start");

        // It holds until the run ends, and is not remembered.
        handle.catch_up(true).unwrap();
        drop(run);
        let run = Working::new(&handle.previews, false);
        assert_eq!(old_and_new(&handle), (false, true));

        // Nor is what was asked for in the moment it ended.
        drop(run);
        handle.previews.asked.store(true, Ordering::SeqCst);
        let run = Working::new(&handle.previews, false);
        assert_eq!(old_and_new(&handle), (false, true));

        // Once an Aether reports, it decides.
        hint(&handle, false);
        assert_eq!(old_and_new(&handle), (true, true));
        hint(&handle, true);
        handle.catch_up(true).unwrap();
        handle.previews.backlog.store(3, Ordering::SeqCst);
        assert_eq!((old_and_new(&handle), waits_for(&handle)), ((false, true), "on_air".into()));

        // After a restart too: on air when it was last heard is on air, also
        // with the contact lost, and off air is off air.
        for (on_air, old) in [(true, false), (false, true)] {
            hint(&handle, on_air);
            let next = quiet_handle();
            next.air_guard.restore(&handle.air_guard.saved().unwrap());
            let _run = Working::new(&next.previews, false);
            assert_eq!(old_and_new(&next), (old, true));
        }

        drop(run);
        let _run = Working::new(&handle.previews, true);
        assert_eq!(handle.catch_up(true), Err("light"));
    }

    /// FFmpeg's own `-readrate 20` came down to real time on long files.
    #[test]
    fn the_sound_of_an_old_file_is_read_at_its_rate() {
        let ten_seconds = vec![0u8; 10 * SOUND_BYTES_PER_SEC as usize];
        let took = |rate| {
            let started = Instant::now();
            read_sound(&ten_seconds[..], 10_000, rate);
            started.elapsed()
        };
        let paced = took(Some(20));
        assert!(paced >= Duration::from_millis(500) && paced < Duration::from_secs(4), "{paced:?}");
    }

    async fn published(pool: &SqlitePool, uuid: &str, path: &str, ms: i64) {
        db::insert_processing(pool, uuid, 1, None, path, uuid).await.unwrap();
        // As after a publish: the light profile must not take that for a wish.
        let sql = "UPDATE media_assets SET mezzanine_ok = 1, status = 'ready', duration_ms = ?1, trim_out_ms = ?1,
                   preview_due = 1 WHERE uuid = ?2";
        sqlx::query(sql).bind(ms).bind(uuid).execute(pool).await.unwrap();
    }

    fn light_worker(handle: &ServiceHandle, pool: &Arc<SqlitePool>, tools: ToolPaths) -> Worker {
        Worker {
            handle: handle.clone(),
            generation: handle.run_nothing(),
            jobs: JobQueue::new(tokio::sync::broadcast::channel(64).0, None),
            pool: pool.clone(),
            tools,
            light: true,
            previews: false,
            on_request: true,
            findings: false,
        }
    }

    #[tokio::test]
    async fn the_light_profile_makes_what_was_asked_for_and_nothing_else() {
        let root = std::env::temp_dir().join(format!("pt-previews-{}", uuid::Uuid::new_v4()));
        let pool = Arc::new(db::init_pool(&root.join("jobs.db")).await.unwrap());
        for uuid in ["a", "b", "c"] {
            published(&pool, uuid, &format!("D:/t/{uuid}.mp4"), 4_000).await;
        }
        let handle = quiet_handle();
        assert_eq!(handle.make_previews_of("b"), Err("not_running"));
        let worker = light_worker(&handle, &pool, ToolPaths { ffmpeg: "none".into(), ffprobe: "none".into() });
        let _run = Working::new(&handle.previews, true);
        handle.previews.takes_single.store(true, Ordering::SeqCst);
        let todo = || async { worker.todo().await.unwrap().into_iter().map(|t| (t.row.uuid, t.row.due)).collect::<Vec<_>>() };
        assert!(todo().await.is_empty());

        // Twice is once. It waits for no operator and no ingest, and for a pause.
        handle.make_previews_of("b").unwrap();
        handle.make_previews_of("b").unwrap();
        assert_eq!(todo().await, [("b".to_string(), true)]);
        assert!(may_run(true, handle.previews.situation(&handle)));
        // The others of the normal profile stay what they are.
        db::nobody_waits_for_previews(&pool).await.unwrap();
        let normal = Worker { previews: true, light: false, ..worker.clone() };
        let due: Vec<_> = normal.todo().await.unwrap().into_iter().filter(|t| t.row.due).map(|t| t.row.uuid).collect();
        assert_eq!(due, ["b"]);

        // Done, and forgotten, but not a wish that came meanwhile.
        db::save_thumb(&pool, "b", "D:/t/b.mp4", 500).await.unwrap();
        db::save_shared_previews(&pool, "D:/t/b.mp4", "{}").await.unwrap();
        assert!(todo().await.is_empty() && handle.previews.single.lock().contains_key("b"));
        handle.previews.single.lock().insert("b".into(), false);
        assert!(todo().await.is_empty() && handle.previews.single.lock().is_empty());
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The FFmpeg of this one is this test program, which knows none of the
    /// options and says so: every try fails.
    #[tokio::test]
    async fn what_failed_for_good_is_tried_once_more_each_time_somebody_asks() {
        let root = std::env::temp_dir().join(format!("pt-previews-{}", uuid::Uuid::new_v4()));
        let pool = Arc::new(db::init_pool(&root.join("jobs.db")).await.unwrap());
        let dir = dir_of(&pool).unwrap();
        let file = root.join("a.mp4").to_string_lossy().into_owned();
        std::fs::write(&file, b"no media").unwrap();
        published(&pool, "a", &file, 4_000).await;
        db::save_thumb(&pool, "a", &file, 500).await.unwrap();
        let me = std::env::current_exe().unwrap();
        let handle = quiet_handle();
        let light = light_worker(&handle, &pool, ToolPaths { ffmpeg: me.clone(), ffprobe: me });
        // The one that catches up by itself.
        let normal = Worker { previews: true, light: false, ..light.clone() };
        let _run = Working::new(&handle.previews, false);
        handle.previews.takes_single.store(true, Ordering::SeqCst);
        let shared = || async { shared_of(&db::find_by_uuid(&pool, "a").await.unwrap().unwrap()) };

        for _ in 0..3 {
            let todo = normal.todo().await.unwrap();
            assert_eq!((todo.len(), shared().await), (1, None));
            if let Err(Failure::Bad(_)) = normal.make_one(&dir, &todo[0].row).await {
                db::count_failed_preview(&pool, "a").await.unwrap();
            }
        }
        assert_eq!(shared().await, Some(Shared::default()), "with what there is");
        assert!(normal.todo().await.unwrap().is_empty(), "it does not try for ever");

        // As old rows have it, a filmstrip that is there and no word on the sound.
        std::fs::write(file_of(&dir, Kind::Filmstrip, "a", &file), b"film").unwrap();
        db::save_shared_previews(&pool, &file, r#"{"filmstrip":true,"waveform":false}"#).await.unwrap();
        for _ in 0..2 {
            assert!(normal.todo().await.unwrap().is_empty(), "nobody asked");
            db::forget_failed_previews(&pool, "a", true).await.unwrap();
            handle.make_previews_of("a").unwrap();
            let todo = light.todo().await.unwrap();
            assert_eq!(todo.len(), 1);
            assert!(shared().await.unwrap().filmstrip, "what there is stays to be seen meanwhile");
            light.make_one(&dir, &todo[0].row).await.unwrap();
            assert_eq!(shared().await, Some(Shared { filmstrip: true, ..Default::default() }));
        }
        assert!(normal.todo().await.unwrap().is_empty());
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs FFmpeg: set PLAYOUT_TEST_FFMPEG to its folder and pass --include-ignored"]
    async fn the_light_profile_makes_one_file_while_aether_is_on_air() {
        let bin = PathBuf::from(std::env::var_os("PLAYOUT_TEST_FFMPEG").expect("the folder of FFmpeg"));
        let exe = |name: &str| bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let tools = ToolPaths { ffmpeg: exe("ffmpeg"), ffprobe: exe("ffprobe") };
        let root = std::env::temp_dir().join(format!("pt-previews-{}", uuid::Uuid::new_v4()));
        let pool = Arc::new(db::init_pool(&root.join("data").join("jobs.db")).await.unwrap());
        let clip = root.join("clip.mp4").to_string_lossy().into_owned();
        let mut cmd = Command::new(&tools.ffmpeg);
        cmd.args(["-v", "error", "-f", "lavfi", "-i", "testsrc2=s=640x360:r=25:d=4", "-f", "lavfi", "-i", "sine=d=4"]);
        assert!(cmd.args(["-c:v", "libx264", "-preset", "ultrafast", &clip]).status().unwrap().success());
        let other = root.join("other.mp4").to_string_lossy().into_owned();
        std::fs::copy(&clip, &other).unwrap();
        published(&pool, "mine", &clip, 4_000).await;
        published(&pool, "other", &other, 4_000).await;

        let handle = quiet_handle();
        hint(&handle, true);
        let running = tokio::spawn(light_worker(&handle, &pool, tools).run());
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(db::preview_candidates(&pool).await.unwrap().len(), 2, "nothing by itself");
        assert_eq!(handle.catch_up(true), Err("not_running"), "as before");
        handle.make_previews_of("mine").unwrap();
        for n in 0.. {
            if db::preview_candidates(&pool).await.unwrap().len() == 1 {
                break;
            }
            assert!(n < 1_200, "it is not made");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let left = db::preview_candidates(&pool).await.unwrap();
        assert!(left.len() == 1 && left[0].uuid == "other", "{left:?}");
        running.abort();
        let _ = running.await;
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn what_was_asked_for_ends_when_only_hopeless_files_are_left() {
        let task = |uuid: &str, due| Task { row: db::PreviewCandidate { uuid: uuid.into(), due, tries: 0 }, findings: false };
        let mut later = Later::new();
        assert!(old_ones_are_done(&[task("new", true)], &later));
        let old = [task("old", false)];
        assert!(!old_ones_are_done(&old, &later));
        later.insert(old[0].key(), Instant::now() + LATER);
        assert!(!old_ones_are_done(&old, &later), "the share may be back in five minutes");
        later.insert(old[0].key(), Instant::now() + LATER_IF_GONE);
        assert!(old_ones_are_done(&old, &later));
    }

    /// What a deletion left behind goes, what a row lost is made again, and
    /// nothing else in the folder is touched.
    #[tokio::test]
    async fn the_folder_and_the_registry_are_brought_in_line() {
        let root = std::env::temp_dir().join(format!("pt-previews-{}", uuid::Uuid::new_v4()));
        let pool = db::init_pool(&root.join("jobs.db")).await.unwrap();
        let dir = dir_of(&pool).expect("beside the registry");
        std::fs::create_dir_all(&dir).unwrap();
        for (uuid, path) in [("a", "D:/t/a.mp4"), ("b", "D:/t/b.mp4")] {
            db::insert_processing(&pool, uuid, 1, None, path, uuid).await.unwrap();
            db::save_thumb(&pool, uuid, path, 500).await.unwrap();
            db::save_shared_previews(&pool, path, r#"{"filmstrip":true,"waveform":false}"#).await.unwrap();
        }
        let of_a = [Kind::Thumb, Kind::Filmstrip].map(|k| file_of(&dir, k, "a", "D:/t/a.mp4"));
        let orphan = file_of(&dir, Kind::Waveform, "x", "D:/t/x.mp4");
        let (half, other) = (dir.join("a.thumb.a.tmp"), dir.join("notes.txt"));
        for f in of_a.iter().chain([&orphan, &half, &other]) {
            std::fs::write(f, b"x").unwrap();
        }

        tidy(&pool, &dir).await.unwrap();
        assert!(of_a.iter().all(|f| f.exists()) && other.exists());
        assert!(!orphan.exists() && !half.exists());
        let row = |uuid: &'static str| {
            let pool = pool.clone();
            async move { db::find_by_uuid(&pool, uuid).await.unwrap().unwrap() }
        };
        assert_eq!(row("a").await.thumb_ms, Some(500));
        assert!(shared_of(&row("a").await).unwrap().filmstrip);
        assert_eq!((row("b").await.thumb_ms, shared_of(&row("b").await)), (None, None));

        // An unpublished row is not looked at: its path is the source.
        assert!(db::preview_candidates(&pool).await.unwrap().is_empty());

        // What was published while nobody made previews is catching up later.
        let sql = "UPDATE media_assets SET mezzanine_ok = 1, status = 'ready', duration_ms = 1000, preview_due = 1 WHERE uuid = 'b'";
        sqlx::query(sql).execute(&pool).await.unwrap();
        assert!(db::preview_candidates(&pool).await.unwrap()[0].due);
        tidy(&pool, &dir).await.unwrap();
        assert!(!db::preview_candidates(&pool).await.unwrap()[0].due);
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Who deletes a file waits for its reader, and only for that one.
    #[tokio::test]
    async fn a_file_that_goes_is_let_go_first() {
        let (mine, other) = (Reading::of("D:/t/let-go.mp4"), Reading::of("D:/t/let-go-other.mp4"));
        let stop = mine.0.clone();
        let reader = std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(100));
            drop(mine);
            Instant::now()
        });
        let_go("D:/t/let-go.mp4").await;
        let done = Instant::now();
        assert!(reader.join().unwrap() <= done);
        assert!(!other.0.load(Ordering::SeqCst));
        let_go("D:/t/nobody-reads-this.mp4").await;
    }

    /// The worker with the real FFmpeg, whose folder is in PLAYOUT_TEST_FFMPEG.
    /// The CI has none.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs FFmpeg: set PLAYOUT_TEST_FFMPEG to its folder and pass --include-ignored"]
    async fn the_worker_makes_them_keeps_up_with_changes_and_lets_go() {
        let bin = PathBuf::from(std::env::var_os("PLAYOUT_TEST_FFMPEG").expect("the folder of FFmpeg"));
        let exe = |name: &str| bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let tools = ToolPaths { ffmpeg: exe("ffmpeg"), ffprobe: exe("ffprobe") };
        let root = std::env::temp_dir().join(format!("pt-previews-{}", uuid::Uuid::new_v4()));
        let pool = Arc::new(db::init_pool(&root.join("data").join("jobs.db")).await.unwrap());
        let dir = dir_of(&pool).unwrap();

        let clip = |name: &str, sound: bool, secs: i64| {
            let file = root.join(name);
            let mut cmd = Command::new(&tools.ffmpeg);
            // Black in its last second.
            let picture = format!("testsrc2=s=640x360:r=25:d={secs},drawbox=t=fill:c=black:enable='gte(t,{})'", secs - 1);
            cmd.args(["-v", "error", "-f", "lavfi", "-i", &picture]);
            if sound {
                cmd.args(["-f", "lavfi", "-i", &format!("sine=d={secs}")]);
            }
            let made = cmd.args(["-c:v", "libx264", "-preset", "ultrafast"]).arg(&file).status().unwrap();
            assert!(made.success());
            file.to_string_lossy().into_owned()
        };
        let ready = |uuid: &'static str, path: String, ms: i64| {
            let pool = pool.clone();
            async move {
                db::insert_processing(&pool, uuid, 1, None, &path, uuid).await.unwrap();
                let sql = "UPDATE media_assets SET mezzanine_ok = 1, status = 'ready', duration_ms = ?1, trim_out_ms = ?1,
                           preview_due = 1 WHERE uuid = ?2";
                sqlx::query(sql).bind(ms).bind(uuid).execute(&*pool).await.unwrap();
            }
        };
        let row = |uuid: &'static str| {
            let pool = pool.clone();
            async move { db::find_by_uuid(&pool, uuid).await.unwrap().unwrap() }
        };

        let (events, _keep) = tokio::sync::broadcast::channel(64);
        let jobs = JobQueue::new(events, Some(pool.clone()));
        let handle = quiet_handle();
        let generation = handle.run_nothing();
        ready("sound", clip("sound.mp4", true, 4), 4_000).await;
        ready("mute", clip("mute.mp4", false, 4), 4_000).await;
        std::fs::write(root.join("bad.mp4"), b"no media").unwrap();
        ready("bad", root.join("bad.mp4").to_string_lossy().into_owned(), 4_000).await;
        let sidecar = crate::identity::sidecar_path_for(&root.join("sound.mp4"));
        std::fs::create_dir_all(sidecar.parent().unwrap()).unwrap();
        std::fs::write(&sidecar, r#"{"playoutvue_id":"sound","trim_in_ms":7}"#).unwrap();
        let worker = Worker {
            handle: handle.clone(),
            generation,
            jobs: jobs.clone(),
            pool: pool.clone(),
            tools: tools.clone(),
            light: false,
            previews: true,
            on_request: true,
            findings: true,
        };
        let running = tokio::spawn(worker.clone().run());
        let nothing_left = || async {
            for _ in 0..2_400 {
                if db::preview_candidates(&pool).await.unwrap().is_empty() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("{:?}", db::preview_candidates(&pool).await);
        };
        // From before this run, so not by itself: nobody knows what is on air.
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        assert_eq!(db::preview_candidates(&pool).await.unwrap().len(), 3);
        assert_eq!(handle.previews_status()["waiting_for"], "start");
        handle.catch_up(true).unwrap();
        nothing_left().await;
        let has = |a: &MediaAsset, kind| file_of(&dir, kind, &a.uuid, &a.current_path).is_file();
        let sound = row("sound").await;
        assert_eq!(shared_of(&sound), Some(Shared { filmstrip: true, waveform: true, ..Default::default() }));
        assert!(valid_thumb(&sound).is_some());
        assert!(has(&sound, Kind::Thumb) && has(&sound, Kind::Filmstrip) && has(&sound, Kind::Waveform));
        let mute = row("mute").await;
        assert_eq!(shared_of(&mute), Some(Shared { filmstrip: true, silent: true, ..Default::default() }), "no sound is no error");
        assert!(valid_thumb(&mute).is_some());
        let bad = row("bad").await;
        assert_eq!((bad.status.as_str(), bad.trim_out_ms, bad.thumb_ms), ("ready", 4_000, None), "only the preview is missing");

        // The look for black, silence and freeze comes after all of them.
        let looked_at = |uuid: &'static str| async move {
            for _ in 0..2_400 {
                if row(uuid).await.analysis_json.is_some() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("nobody looked at {uuid}");
        };
        looked_at("sound").await;
        looked_at("mute").await;
        for n in 0.. {
            if handle.previews_status()["asked"] == false {
                break;
            }
            assert!(n < 400, "it holds until they are done, and no longer");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // From here on an Aether reports.
        hint(&handle, false);
        let sidecar = std::fs::read_to_string(crate::identity::sidecar_path_for(Path::new(&sound.current_path))).unwrap();
        let sidecar: serde_json::Value = serde_json::from_str(&sidecar).unwrap();
        let black = sidecar["analysis"]["black"][0][0].as_i64().unwrap();
        assert!((2_960..=3_040).contains(&black) && sidecar["trim_in_ms"] == 7, "{sidecar}");
        assert_eq!(row("bad").await.analysis_json, None);
        let in_light = Worker { light: true, ..worker.clone() };
        assert!(in_light.todo().await.unwrap().iter().all(|t| !t.findings));
        let found: crate::analysis::Analysis = serde_json::from_str(&row("mute").await.analysis_json.unwrap()).unwrap();
        assert_eq!(found.black.len(), 1, "{found:?}");

        // A new trim wakes it.
        db::set_trim(&pool, "sound", 2_500, 4_000).await.unwrap();
        jobs.broadcast("assets_changed", "{}");
        nothing_left().await;
        assert!(row("sound").await.thumb_ms.unwrap() >= 2_500);

        // In the bin, only the old file of a replacement gets its picture.
        db::trash_asset(&pool, "mute").await.unwrap();
        db::clear_thumb(&pool, "mute").await.unwrap();
        assert!(db::preview_candidates(&pool).await.unwrap().is_empty());
        let sql = "INSERT INTO asset_replacements (asset_uuid, old_uuid, replaced_at, old_path, new_path, old_fingerprint, before_json, left_json)
                   VALUES ('sound', 'mute', '2026-01-01T00:00:00Z', 'a', 'b', 1, '{}', '{}')";
        sqlx::query(sql).execute(&*pool).await.unwrap();
        jobs.broadcast("assets_changed", "{}");
        nothing_left().await;
        assert!(valid_thumb(&db::find_by_uuid_raw(&pool, "mute").await.unwrap().unwrap()).is_some());

        // Deleted while it is being read: a file of an hour takes a while.
        let hour = clip("long.mp4", true, 120);
        ready("long", hour.clone(), 120_000).await;
        jobs.broadcast("assets_changed", "{}");
        for n in 0.. {
            if READING.lock().iter().any(|(p, _)| *p == hour) {
                break;
            }
            assert!(n < 2_000, "nobody reads it");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        let gone = db::purge_single_asset_with_context(&pool, "long", db::PurgeMode::DeleteMediaIfUnreferenced, Some(&root), None);
        let gone = gone.await.unwrap();
        assert!(gone.media_removed && gone.cleanup_failures.is_empty(), "{gone:?}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mine = |k| file_of(&dir, k, "long", &hour);
        assert!([Kind::Thumb, Kind::Filmstrip, Kind::Waveform].iter().all(|k| !mine(*k).exists()));
        let half: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "tmp")).collect();
        assert!(half.is_empty(), "{half:?}");

        // The decode of an old file, 20 times as fast as it plays, gives way to a
        // thumbnail somebody waits for, starts again, and lets go of its file.
        let old = clip("old.mp4", true, 120);
        db::insert_processing(&pool, "old", 1, None, &old, "old").await.unwrap();
        let sql = "UPDATE media_assets SET mezzanine_ok = 1, status = 'ready', duration_ms = 120000, trim_out_ms = 120000,
                   thumb_ms = 1000, previews_json = '{}' WHERE uuid = 'old'";
        sqlx::query(sql).execute(&*pool).await.unwrap();
        let reads = || async {
            for _ in 0..2_000 {
                if READING.lock().iter().any(|(p, _)| *p == old) {
                    return tokio::time::sleep(Duration::from_millis(300)).await;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("nobody reads it");
        };
        jobs.broadcast("assets_changed", "{}");
        reads().await;
        db::set_trim(&pool, "sound", 0, 1_500).await.unwrap();
        jobs.broadcast("assets_changed", "{}");
        nothing_left().await;
        assert!(row("sound").await.thumb_ms.unwrap() < 1_500);
        assert_eq!(row("old").await.analysis_json, None, "interrupted, not finished first");
        reads().await;

        // It stops for a pause. One that broke off or is gone holds nobody up, and
        // is not said to have nothing in it.
        handle.slots.pause(Some("now".into()));
        for n in 0.. {
            if !READING.lock().iter().any(|(p, _)| *p == old) {
                break;
            }
            assert!(n < 400, "it reads on");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let whole = std::fs::read(clip("whole.ts", true, 8)).unwrap();
        std::fs::write(root.join("half.ts"), &whole[..whole.len() / 2]).unwrap();
        let old_one = |uuid: &'static str, name: &str, ms: i64| {
            let (pool, path) = (pool.clone(), root.join(name).to_string_lossy().into_owned());
            async move {
                db::insert_processing(&pool, uuid, 1, None, &path, uuid).await.unwrap();
                let sql = "UPDATE media_assets SET mezzanine_ok = 1, status = 'ready', duration_ms = ?1, trim_out_ms = ?1,
                           thumb_ms = 1000, previews_json = '{}' WHERE uuid = ?2";
                sqlx::query(sql).bind(ms).bind(uuid).execute(&*pool).await.unwrap();
            }
        };
        old_one("whole", "whole.ts", 8_000).await;
        old_one("half", "half.ts", 8_000).await;
        old_one("away", "away.ts", 8_000).await;
        // The registry says "done" only where the sidecar has it too.
        std::fs::write(root.join("torn.ts"), &whole).unwrap();
        let torn = crate::identity::sidecar_path_for(&root.join("torn.ts"));
        std::fs::create_dir_all(torn.parent().unwrap()).unwrap();
        std::fs::write(&torn, "{").unwrap();
        old_one("torn", "torn.ts", 8_000).await;
        // The newest comes first, unless it was cut short.
        sqlx::query("UPDATE media_assets SET rowid = 1000 WHERE uuid = 'old'").execute(&*pool).await.unwrap();
        handle.slots.pause(None);
        jobs.broadcast("assets_changed", "{}");
        looked_at("whole").await;
        for uuid in ["half", "away", "torn"] {
            assert_eq!(row(uuid).await.analysis_json, None, "{uuid}");
        }
        assert_eq!(row("old").await.analysis_json, None, "the one that was cut short comes after them");
        reads().await;
        let gone = db::purge_single_asset_with_context(&pool, "old", db::PurgeMode::DeleteMediaIfUnreferenced, Some(&root), None);
        let gone = gone.await.unwrap();
        assert!(gone.media_removed && gone.cleanup_failures.is_empty(), "{gone:?}");

        running.abort();
        let _ = running.await;
        assert_eq!(handle.catch_up(true), Err("not_running"), "nor is anything asked of the next run");
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn how_far_a_decode_came_is_in_its_last_line() {
        let log = "frame=1 time=00:00:01.00 bitrate=N/A\nframe= 130 fps=0.0 q=-0.0 Lsize=N/A time=01:02:05.20 bitrate=N/A speed= 260x\n";
        assert_eq!(decoded_ms(log), Some(3_725_200));
        assert_eq!((decoded_ms("time=N/A bitrate=N/A"), decoded_ms("")), (None, None));
    }

    #[test]
    fn a_thumbnail_is_looked_for_inside_the_part_that_plays() {
        let moments = thumb_moments(60_000, 90_000);
        assert_eq!(moments.len(), 8);
        assert!(moments.iter().all(|m| *m >= 60_000 && m + LOOK_MS <= 90_000), "{moments:?}");
        assert_eq!(thumb_moments(5_000, 5_400), [5_000], "shorter than the look itself");
    }

    #[test]
    fn black_flat_and_fading_pictures_are_not_good() {
        let frame = |f: &dyn Fn(usize) -> u8| (0..LOOK_W * LOOK_H).map(f).collect::<Vec<u8>>();
        let scene = frame(&|i| (60 + i % 90) as u8);
        let look = |frames: Vec<Vec<u8>>| Look::of(&frames.concat()).unwrap();
        assert!(look(vec![scene.clone(); 6]).is_good());
        assert!(!look(vec![frame(&|_| 0); 6]).is_good(), "black");
        assert!(!look(vec![frame(&|_| 120); 6]).is_good(), "one flat colour");
        let fade = look((0..6).map(|n| scene.iter().map(|v| (*v as usize * n / 5) as u8).collect()).collect());
        assert!(!fade.is_good(), "{fade:?}");
        assert!(look(vec![scene; 6]).score() > fade.score());
        assert!(Look::of(&[0; 10]).is_none(), "no whole picture");
    }

    #[test]
    fn every_tile_shows_the_middle_of_its_share() {
        let keyframes: Vec<i64> = (0..150).map(|i| i * 2_000).collect();
        assert_eq!(tile_count(300_000), 60);
        let times = tile_times(300_000, 60, &keyframes);
        for (i, t) in times.iter().enumerate() {
            assert!((t - (i as i64 * 5_000 + 2_500)).abs() <= 1_000, "{i}: {t}");
        }
        assert_eq!(tile_count(40_001), 20);
        assert_eq!(tile_count(7_200_000), MAX_TILES);
        assert_eq!(tile_count(500), SHORT_TILES);
        let list = film_list(r"\\nas\it's\a.mp4", &[1_000, 62_040]);
        assert_eq!(
            list,
            "file '\\\\nas\\it'\\''s\\a.mp4'\ninpoint 1.000\noutpoint 1.020\nfile '\\\\nas\\it'\\''s\\a.mp4'\ninpoint 62.040\noutpoint 62.060\n"
        );
    }

    fn sine(amplitude: f64, seconds: usize) -> Vec<u8> {
        (0..RATE * seconds)
            .flat_map(|n| {
                let v = amplitude * (n as f64 * 997.0 * std::f64::consts::TAU / RATE as f64).sin();
                let b = ((v * 32767.0).round() as i16).to_le_bytes();
                [b[0], b[1], b[0], b[1]]
            })
            .collect()
    }

    /// EBU Tech 3341, case 1: a stereo sine at -23 dBFS is -23 LUFS.
    #[test]
    fn the_waveform_has_the_peaks_and_the_loudness_of_the_sound() {
        let mut sound = Sound::new(20_000);
        let mut bytes = sine(10f64.powf(-23.0 / 20.0), 10);
        bytes.extend(vec![0; RATE * 4 * 10]);
        // Reads end anywhere, also inside a sample.
        for part in bytes.chunks(4_099) {
            sound.push(part);
        }
        let wave = sound.finish();
        assert_eq!((wave.step_ms, wave.peaks.len()), (10, 2_000));
        let expected = ((72.0 - 23.0) / 72.0 * 255.0f64).round() as i32;
        assert!((wave.peaks[500] as i32 - expected).abs() <= 1, "{}", wave.peaks[500]);
        assert_eq!(wave.peaks[1_500], 0);
        assert_eq!((wave.loudness_step_ms, wave.loudness.len()), (100, 200));
        assert!((wave.loudness[50].unwrap() + 23.0).abs() <= 0.1, "{:?}", wave.loudness[50]);
        assert_eq!(wave.loudness[150], None);
    }

    #[test]
    fn a_long_file_has_no_more_points_than_a_short_one_and_ends_with_the_picture() {
        let wave = Sound::new(7_200_000).finish();
        assert_eq!((wave.step_ms, wave.peaks.len()), (1_800, 4_000));
        assert_eq!(wave.loudness.len(), 2_000);
        assert!(wave.loudness.iter().all(Option::is_none));
        assert_eq!((peak_byte(0), peak_byte(32_768), peak_byte(8)), (0, 255, 0));
    }
}
