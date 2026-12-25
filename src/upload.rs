//! Files sent over the API into the watch folder (`POST /api/v2/ingest`).
//!
//! An upload is announced, sent in as many pieces as the client likes, and
//! moved into the watch folder when it is whole and FFprobe has seen a picture
//! in it. From there it is a file like any other: the watcher finds it, and no
//! rule of the ingest knows where it came from.
//!
//! What is on disk is the only state, so an upload goes on after a lost
//! connection and after a restart: `<id>.part` is what arrived, `<id>.at` how
//! much of it is known to be on the disk, and `<id>.json` what was announced.
//! The length of the file does not say where to go on: after a power cut the end
//! of it can be zeros. They are in a folder of their own inside the watch folder,
//! which the watcher skips. Inside, because the last step has to be a rename on
//! the same volume.

use crate::db;
use serde::{Deserialize, Serialize};
use axum::body::{BodyDataStream, HttpBody};
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio_stream::StreamExt;

pub const UPLOAD_DIR: &str = ".playout-upload";

/// Half an upload that nobody touched for this long is not coming back.
pub const ABANDONED_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// Uploads that send at the same time.
const MAX_SENDING: usize = 4;
/// One that did not move for this long takes no place from a new one: its client
/// may never have got the answer to the announcement.
const STILL_THERE: Duration = Duration::from_secs(10 * 60);
/// A client that says nothing for this long is gone; what arrived stays.
const IDLE_LIMIT: Duration = Duration::from_secs(30);
/// How long a client that was refused may go on sending.
const READ_AFTER_REFUSAL: Duration = Duration::from_secs(10);
/// How much a power cut or a crash can cost.
const SYNC_EVERY: u64 = 64 * 1024 * 1024;
/// Left free on the volume of the watch folder, whatever is sent.
const RESERVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Aether's content types (`contentTypes.ts`).
const CONTENT_TYPES: &[&str] = &[
    "movie", "show", "documentary", "news", "kids", "spot", "promo", "jingle", "telemarketing",
];

/// What the containers we take are called by FFprobe. A playlist is not one of
/// them: it would make FFmpeg open the files and addresses written in it.
const CONTAINERS: &[&str] = &[
    "mov", "mp4", "matroska", "webm", "mxf", "mxf_opatom", "mpegts", "mpeg", "avi", "asf", "gxf", "flv", "dv",
    "mpegvideo", "h264", "hevc", "ogg", "lxf", "swf", "wtv", "ivf", "rawvideo", "nut", "y4m", "yuv4mpegpipe",
];

/// The rating of a new asset that has a content type and no compliance mark yet,
/// in the form Aether keeps it: age, TP, content, extras.
pub fn rating_for(content_type: &str) -> Option<String> {
    let known = CONTENT_TYPES.contains(&content_type);
    known.then(|| format!("{0}|{0}|{1}|[]", db::DEFAULT_RATING, content_type.to_ascii_uppercase()))
}

/// What the client announces.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Announcement {
    pub filename: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    /// Of the whole file, in hex. Compared before it is accepted.
    #[serde(default)]
    pub sha256: Option<String>,
}

/// The answer to a refused request: status, code, and what goes with it.
#[derive(Debug)]
pub struct Refusal {
    pub status: u16,
    pub code: &'static str,
    pub more: serde_json::Value,
}

fn refuse(status: u16, code: &'static str) -> Refusal {
    Refusal { status, code, more: serde_json::json!({}) }
}

pub fn not_found() -> Refusal {
    refuse(404, "upload_not_found")
}

pub fn already_accepted() -> Refusal {
    refuse(409, "already_accepted")
}

impl Refusal {
    fn with(mut self, more: serde_json::Value) -> Self {
        self.more = more;
        self
    }
}

impl From<io::Error> for Refusal {
    fn from(e: io::Error) -> Self {
        tracing::error!("Upload: {}", e);
        if e.kind() == io::ErrorKind::StorageFull {
            return refuse(507, "not_enough_space");
        }
        refuse(503, "watch_folder_unavailable")
    }
}

/// What an upload may do, from the settings.
#[derive(Debug, Clone)]
pub struct Rules {
    pub watch: PathBuf,
    pub max_bytes: u64,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Receiving,
    /// Whole, and being looked at.
    Checking,
    /// In the watch folder.
    Accepted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Received {
    pub offset: u64,
    pub size_bytes: u64,
    pub state: State,
}

/// File work, off the runtime: the watch folder can be on a share that does not
/// answer.
pub async fn off_runtime<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Refusal> + Send + 'static,
) -> Result<T, Refusal> {
    let done = tokio::task::spawn_blocking(work).await;
    done.unwrap_or_else(|e| Err(io::Error::other(e).into()))
}

impl Announcement {
    fn check(&self, rules: &Rules) -> Result<(), Refusal> {
        check_filename(&self.filename).map_err(|why| {
            refuse(400, "bad_filename").with(serde_json::json!({ "message": why }))
        })?;
        let ext = Path::new(&self.filename).extension().and_then(|e| e.to_str()).unwrap_or("");
        if !crate::watcher::is_extension_allowed(ext, &rules.include, &rules.exclude) {
            return Err(refuse(415, "extension_not_accepted"));
        }
        if self.content_type.as_deref().is_some_and(|c| rating_for(c).is_none()) {
            return Err(refuse(422, "bad_content_type").with(serde_json::json!({ "accepted": CONTENT_TYPES })));
        }
        if self.folder.as_deref().is_some_and(|f| !db::is_valid_virtual_folder(f)) {
            return Err(refuse(422, "bad_folder"));
        }
        let fine = |s: &str| !s.trim().is_empty() && s.chars().count() <= 64 && !s.chars().any(char::is_control);
        if self.source.as_deref().is_some_and(|s| !fine(s)) {
            return Err(refuse(422, "bad_source"));
        }
        if self.sha256.as_deref().is_some_and(|h| h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err(refuse(422, "bad_sha256"));
        }
        if self.size_bytes == 0 {
            return Err(refuse(400, "empty_file"));
        }
        if self.size_bytes > rules.max_bytes {
            return Err(refuse(413, "too_large").with(serde_json::json!({ "max_bytes": rules.max_bytes })));
        }
        Ok(())
    }
}

/// A plain name of a file, on any Windows: nothing in it can lead elsewhere,
/// open a device or a second stream, or be hidden from the watcher.
fn check_filename(name: &str) -> Result<(), &'static str> {
    // As Windows counts them.
    if name.is_empty() || name.encode_utf16().count() > 180 {
        return Err("The name must have 1 to 180 characters");
    }
    if name.chars().any(|c| c.is_control() || r#"/\:*?"<>|"#.contains(c)) {
        return Err("The name must not have a path or any of / \\ : * ? \" < > |");
    }
    // Windows drops these at the end, and the file would have another name.
    if name.ends_with(['.', ' ']) || name.starts_with(' ') {
        return Err("The name must not begin with a space or end with a space or a dot");
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_uppercase();
    let numbered = |device: &str| {
        stem.strip_prefix(device)
            .is_some_and(|n| n.chars().count() == 1 && n.chars().all(|c| "0123456789¹²³".contains(c)))
    };
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) || numbered("COM") || numbered("LPT") {
        return Err("The name is reserved by Windows");
    }
    if crate::watcher::is_temp_file_name(Path::new(name)) {
        return Err("The name is one of a temporary file, which is never ingested");
    }
    Ok(())
}

#[derive(Default)]
struct Now {
    /// What goes on with which upload.
    busy: parking_lot::Mutex<HashMap<String, State>>,
    /// Each announcement has to see what the one before it reserved.
    announcing: parking_lot::Mutex<()>,
    /// A name that was free has to be still free when the file takes it.
    entering: tokio::sync::Mutex<()>,
}

/// The uploads of this process. The ids are in lower case: a file has one name
/// in either.
#[derive(Clone, Default)]
pub struct Uploads(Arc<Now>);

/// One request at a time has an upload.
struct Held(Uploads, String);

impl Held {
    fn is_now(&self, state: State) {
        self.0 .0.busy.lock().insert(self.1.clone(), state);
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.0 .0.busy.lock().remove(&self.1);
    }
}

impl Uploads {
    fn hold(&self, id: &str, beside: usize) -> Result<Held, Refusal> {
        let mut busy = self.0.busy.lock();
        if let Some(state) = busy.get(id) {
            return Err(refuse(409, "upload_busy").with(serde_json::json!({ "state": state })));
        }
        if busy.len() > beside {
            return Err(refuse(429, "too_many_uploads"));
        }
        busy.insert(id.to_string(), State::Receiving);
        Ok(Held(self.clone(), id.to_string()))
    }

    /// Announce an upload. Blocking.
    pub fn create(&self, rules: &Rules, what: &Announcement) -> Result<(String, Received), Refusal> {
        what.check(rules)?;
        if !rules.watch.is_dir() {
            return Err(refuse(503, "watch_folder_unavailable"));
        }
        let _one = self.0.announcing.lock();
        let dir = rules.watch.join(UPLOAD_DIR);
        std::fs::create_dir_all(&dir)?;
        hide(&dir);
        // Together with what the others still have to send, or two that fit one
        // by one would fill the disk together. Not for one that never sent
        // anything and is quiet: a lost answer would keep its room for a day.
        let (mut moving, mut to_come) = (0, 0u64);
        for (id, touched) in touched(&dir) {
            let Some((other, there)) = found(&dir, &id)? else { continue };
            let quiet = SystemTime::now().duration_since(touched).is_ok_and(|age| age >= STILL_THERE);
            let moves = !quiet || self.0.busy.lock().contains_key(&id);
            moving += usize::from(moves);
            if moves || there > 0 {
                to_come = to_come.saturating_add(other.size_bytes.saturating_sub(there));
            }
        }
        if moving >= MAX_SENDING {
            return Err(refuse(429, "too_many_uploads"));
        }
        let needed = what.size_bytes.saturating_add(to_come).saturating_add(RESERVE_BYTES);
        if let Some(free) = crate::disk::free_bytes(&dir).filter(|free| *free < needed) {
            return Err(refuse(507, "not_enough_space")
                .with(serde_json::json!({ "needed_bytes": needed, "free_bytes": free })));
        }

        let id = uuid::Uuid::new_v4().to_string();
        std::fs::File::create_new(part_of(&dir, &id))?;
        // A NAS can have limits of its own. Better known now than when it is all here.
        let name = dir.join(&what.filename);
        if let Err(e) = std::fs::File::create(&name) {
            discard(&dir, &id);
            if !matches!(e.kind(), io::ErrorKind::InvalidFilename | io::ErrorKind::InvalidInput) {
                return Err(e.into());
            }
            let why = format!("The watch folder does not take this name: {e}");
            return Err(refuse(400, "bad_filename").with(serde_json::json!({ "message": why })));
        }
        let _ = std::fs::remove_file(&name);
        let json = serde_json::to_vec(what).map_err(io::Error::from)?;
        if let Err(e) = write_whole(&note_of(&dir, &id), &json) {
            discard(&dir, &id);
            return Err(e.into());
        }
        Ok((id, Received { offset: 0, size_bytes: what.size_bytes, state: State::Receiving }))
    }

    /// Take the bytes from `offset` on, and the whole file into the watch folder
    /// with the last of them. On a task of its own: a client that goes away
    /// leaves no write half done, and what it sent is still looked at.
    pub async fn put(
        &self,
        rules: Rules,
        id: String,
        offset: u64,
        body: axum::body::Body,
        look: impl FnOnce(&Path) -> Result<(), Look> + Send + 'static,
        pool: sqlx::SqlitePool,
    ) -> Result<Received, Refusal> {
        let held = self.hold(&id, MAX_SENDING - 1);
        let (length, mut rest) = (body.size_hint().exact(), body.into_data_stream());
        let work = tokio::spawn(async move {
            // Its own block: the `?` in it must not skip what comes after.
            let done = async {
                let held = held?;
                let dir = rules.watch.join(UPLOAD_DIR);
                let (d, i) = (dir.clone(), id.clone());
                let known = off_runtime(move || found(&d, &i)).await?;
                let Some((what, there)) = known else {
                    // The answer to the last piece was lost, and it is sent again.
                    return match accepted(&pool, &id).await? {
                        Some(i) if i.size_bytes as u64 == offset => {
                            Ok(Received { offset, size_bytes: offset, state: State::Accepted })
                        }
                        Some(_) => Err(already_accepted()),
                        None => Err(not_found()),
                    };
                };
                if there != offset {
                    return Err(refuse(409, "offset_mismatch").with(serde_json::json!({ "offset": there })));
                }
                let size_bytes = what.size_bytes;
                let offset = receive(&dir, &id, &what, offset, length, &mut rest).await?;
                if offset < size_bytes {
                    return Ok(Received { offset, size_bytes, state: State::Receiving });
                }
                held.is_now(State::Checking);
                held.0.accept(&rules, &id, what, look, &pool).await?;
                Ok(Received { offset, size_bytes, state: State::Accepted })
            }
            .await;
            if done.is_err() {
                tokio::spawn(let_it_finish(rest));
            }
            done
        });
        work.await.unwrap_or_else(|e| Err(io::Error::other(e).into()))
    }

    /// Look at a whole upload and move it into the watch folder. The upload is
    /// gone when it is no media, and stays when nobody could tell.
    async fn accept(
        &self,
        rules: &Rules,
        id: &str,
        what: Announcement,
        look: impl FnOnce(&Path) -> Result<(), Look> + Send + 'static,
        pool: &sqlx::SqlitePool,
    ) -> Result<(), Refusal> {
        let dir = rules.watch.join(UPLOAD_DIR);
        let part = part_of(&dir, id);
        // Of an earlier try that ended before the move.
        db::forget_intake(pool, id).await.map_err(no_answer)?;
        let (d, i, sum, closed) = (dir.clone(), id.to_string(), what.sha256, pool.clone());
        let meta = off_runtime(move || {
            // The hash of a long file must not hold up the end of the service.
            let _scope = crate::child::interrupt_scope(Arc::new(move || closed.is_closed()));
            let part = part_of(&d, &i);
            let same = match &sum {
                None => Ok(()),
                Some(sum) => match crate::fingerprint::compute_full_sha256(&part) {
                    Ok(is) if is.eq_ignore_ascii_case(sum) => Ok(()),
                    Ok(_) => Err(Look::Different),
                    Err(e) => Err(Look::Unknown(e)),
                },
            };
            match same.and_then(|()| look(&part)) {
                Ok(()) => Ok(std::fs::metadata(&part)?),
                Err(Look::NotMedia(why)) => {
                    discard(&d, &i);
                    Err(refuse(422, "not_media").with(serde_json::json!({ "message": why })))
                }
                Err(Look::Different) => {
                    discard(&d, &i);
                    Err(refuse(422, "checksum_mismatch"))
                }
                Err(Look::Unknown(why)) => {
                    tracing::error!("Upload {} could not be checked: {}", i, why);
                    Err(refuse(503, "check_unavailable"))
                }
            }
        })
        .await?;

        let mut intake = db::Intake {
            upload_id: id.to_string(),
            input_path: String::new(),
            size_bytes: meta.len() as i64,
            mtime_secs: mtime_secs(&meta),
            rating: what.content_type.as_deref().and_then(rating_for),
            virtual_folder: what.folder,
            source: what.source,
            asset_uuid: None,
            created_at: chrono::Utc::now().to_rfc3339(),
            moved: false,
        };
        let _one = self.0.entering.lock().await;
        let mut tried = 0;
        loop {
            let (watch, filename) = (rules.watch.clone(), what.filename.clone());
            let free = off_runtime(move || {
                let mut left = names(&filename).enumerate().skip(tried).map(|(n, name)| (n, watch.join(name)));
                Ok(left.find(|(_, dest)| !dest.exists()))
            });
            let Some((n, dest)) = free.await? else { return Err(refuse(409, "name_taken")) };
            tried = n + 1;
            intake.input_path = dest.to_string_lossy().into_owned();
            // First, or the watcher could be faster than this.
            db::save_intake(pool, &intake).await.map_err(no_answer)?;
            let (d, i, from) = (dir.clone(), id.to_string(), part.clone());
            let moved = off_runtime(move || match move_to_new_name(&from, &dest) {
                Ok(()) => {
                    discard(&d, &i);
                    tracing::info!("Upload {} is complete: {}", i, dest.display());
                    Ok(true)
                }
                Err(_) if dest.exists() => Ok(false),
                Err(e) => Err(e.into()),
            });
            if moved.await? {
                // Where this is not written, `accepted` looks for the file.
                if let Err(e) = db::mark_intake_moved(pool, id).await {
                    tracing::warn!("Upload {}: DB error: {}", id, e);
                }
                return Ok(());
            }
        }
    }

    /// Where an upload is. `None` when it is not known. Blocking.
    pub fn progress(&self, rules: &Rules, id: &str) -> Result<Option<Received>, Refusal> {
        let dir = rules.watch.join(UPLOAD_DIR);
        let Some((what, offset)) = found(&dir, id)? else { return Ok(None) };
        let state = self.0.busy.lock().get(id).copied().unwrap_or(State::Receiving);
        Ok(Some(Received { offset, size_bytes: what.size_bytes, state }))
    }

    /// `false` when there is no such upload.
    pub async fn cancel(&self, rules: &Rules, id: &str, pool: &sqlx::SqlitePool) -> Result<bool, Refusal> {
        let _held = self.hold(id, usize::MAX)?;
        let dir = rules.watch.join(UPLOAD_DIR);
        let (d, i) = (dir.clone(), id.to_string());
        if off_runtime(move || note(&d, &i)).await?.is_none() {
            return Ok(false);
        }
        give_up(&dir, id, pool).await?;
        Ok(true)
    }

    /// Remove what was given up.
    pub async fn sweep(&self, watch: &Path, now: SystemTime, pool: &sqlx::SqlitePool) -> usize {
        let dir = watch.join(UPLOAD_DIR);
        let old = |d: PathBuf| async move {
            let all = off_runtime(move || Ok(touched(&d))).await.unwrap_or_default();
            all.into_iter()
                .filter(|(_, at)| now.duration_since(*at).is_ok_and(|age| age >= ABANDONED_AFTER))
                .map(|(id, _)| id)
                .collect::<Vec<_>>()
        };
        let mut removed = 0;
        for id in old(dir.clone()).await {
            let Ok(_held) = self.hold(&id, usize::MAX) else { continue };
            // Once more: it may have moved on before it was held.
            if old(dir.clone()).await.contains(&id) && give_up(&dir, &id, pool).await.is_ok() {
                removed += 1;
            }
        }
        removed
    }
}

/// Remove an upload that did not become a file. What the registry was told in
/// advance goes first: with the bytes gone, that alone would say "accepted".
async fn give_up(dir: &Path, id: &str, pool: &sqlx::SqlitePool) -> Result<(), Refusal> {
    let (part, d, i) = (part_of(dir, id), dir.to_path_buf(), id.to_string());
    if off_runtime(move || Ok(part.try_exists()?)).await? {
        db::forget_intake(pool, id).await.map_err(no_answer)?;
    }
    off_runtime(move || {
        discard(&d, &i);
        Ok(())
    })
    .await
}

/// The answer is on its way while the client may still be sending. Were nobody to
/// read that, the connection would be cut, and the answer lost with it.
async fn let_it_finish(mut rest: BodyDataStream) {
    let _ = tokio::time::timeout(READ_AFTER_REFUSAL, async { while let Some(Ok(_)) = rest.next().await {} }).await;
}

/// Writes the body behind `start`, and returns how much there is now. Whatever
/// ends it, what was written and is on the disk stays.
async fn receive(
    dir: &Path,
    id: &str,
    what: &Announcement,
    start: u64,
    length: Option<u64>,
    stream: &mut BodyDataStream,
) -> Result<u64, Refusal> {
    let size_bytes = what.size_bytes;
    let too_much = || {
        refuse(400, "more_than_announced").with(serde_json::json!({ "offset": start, "size_bytes": size_bytes }))
    };
    if length.is_some_and(|n| start.saturating_add(n) > size_bytes) {
        return Err(too_much());
    }
    let mut file = tokio::fs::OpenOptions::new().write(true).open(part_of(dir, id)).await?;
    // Nobody knows what is behind it, if anything is.
    file.set_len(start).await?;
    file.seek(io::SeekFrom::Start(start)).await?;
    let mut file = tokio::io::BufWriter::with_capacity(1 << 20, file);
    let (mut now, mut safe) = (start, start);
    let stuck = |e: io::Error, safe: u64| Refusal::from(e).with(serde_json::json!({ "offset": safe }));
    let trouble = loop {
        let bytes = match tokio::time::timeout(IDLE_LIMIT, stream.next()).await {
            Ok(Some(Ok(b))) => b,
            Ok(None) => break None,
            // The answer reaches nobody.
            Ok(Some(Err(_))) => break Some(refuse(400, "connection_lost")),
            Err(_) => break Some(refuse(408, "nothing_sent")),
        };
        if now + bytes.len() as u64 > size_bytes {
            // Which of the bytes are wrong is anybody's guess: none of them stay.
            mark(dir, id, start).await?;
            file.flush().await?;
            file.get_ref().set_len(start).await?;
            return Err(too_much());
        }
        file.write_all(&bytes).await.map_err(|e| stuck(e, safe))?;
        now += bytes.len() as u64;
        if now - safe >= SYNC_EVERY {
            keep(&mut file, dir, id, now).await.map_err(|e| stuck(e, safe))?;
            safe = now;
            let d = dir.to_path_buf();
            let free = off_runtime(move || Ok(crate::disk::free_bytes(&d))).await?;
            if free.is_some_and(|free| free < RESERVE_BYTES) {
                break Some(refuse(507, "not_enough_space").with(serde_json::json!({ "free_bytes": free })));
            }
        }
    };
    if now > safe {
        keep(&mut file, dir, id, now).await.map_err(|e| stuck(e, safe))?;
    }
    match trouble {
        None => Ok(now),
        Some(mut t) => {
            t.more["offset"] = now.into();
            Err(t)
        }
    }
}

/// On the disk first, and then said to be there.
async fn keep(
    file: &mut tokio::io::BufWriter<tokio::fs::File>,
    dir: &Path,
    id: &str,
    now: u64,
) -> io::Result<()> {
    file.flush().await?;
    file.get_ref().sync_all().await?;
    mark(dir, id, now).await
}

async fn mark(dir: &Path, id: &str, at: u64) -> io::Result<()> {
    let to = mark_of(dir, id);
    let done = tokio::task::spawn_blocking(move || write_whole(&to, at.to_string().as_bytes())).await;
    done.unwrap_or_else(|e| Err(io::Error::other(e)))
}

/// The old content or the new, whenever the power goes.
fn write_whole(to: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut name = to.as_os_str().to_owned();
    name.push(".tmp");
    let tmp = PathBuf::from(name);
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, to)
}

/// How much of an upload is known to be on the disk.
fn durable(dir: &Path, id: &str) -> Result<u64, Refusal> {
    let said = match std::fs::read_to_string(mark_of(dir, id)) {
        Ok(s) => s.parse().unwrap_or(0),
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        // Not "nothing": the client would send all of it again.
        Err(e) => return Err(e.into()),
    };
    Ok(std::fs::metadata(part_of(dir, id))?.len().min(said))
}

/// Every upload in the folder, and when any of its files was last touched.
fn touched(dir: &Path) -> HashMap<String, SystemTime> {
    let mut last = HashMap::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let id = name.split('.').next().unwrap_or_default();
        // Asked of the file: what the folder says about one that is open is old.
        let Ok(at) = std::fs::metadata(e.path()).and_then(|m| m.modified()) else { continue };
        if uuid::Uuid::parse_str(id).is_ok() {
            let t = last.entry(id.to_string()).or_insert(at);
            *t = at.max(*t);
        }
    }
    last
}

/// The upload, when it became a file in the watch folder.
pub async fn accepted(pool: &sqlx::SqlitePool, id: &str) -> Result<Option<db::Intake>, Refusal> {
    let Some(intake) = db::find_intake(pool, id).await.map_err(no_answer)? else { return Ok(None) };
    if intake.moved || intake.asset_uuid.is_some() {
        return Ok(Some(intake));
    }
    // Written down before the move, and nobody could say how that ended. It is
    // looked up where it was going: the settings can have another folder now.
    off_runtime(move || {
        let watch = Path::new(&intake.input_path).parent().unwrap_or(Path::new(""));
        if part_of(&watch.join(UPLOAD_DIR), &intake.upload_id).try_exists()? {
            return Ok(None);
        }
        if !watch.is_dir() {
            return Err(refuse(503, "watch_folder_unavailable"));
        }
        Ok(Some(intake))
    })
    .await
}

fn no_answer(e: sqlx::Error) -> Refusal {
    tracing::error!("Upload: DB error: {}", e);
    refuse(500, "database_error")
}

fn part_of(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.part"))
}

fn note_of(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}

/// `None` only when it is certain: a watch folder that does not answer now has
/// the upload when it is back.
fn note(dir: &Path, id: &str) -> Result<Option<Announcement>, Refusal> {
    // Both, or it is what a move or a crash left over.
    let read = std::fs::metadata(part_of(dir, id)).and_then(|_| std::fs::read(note_of(dir, id)));
    match read {
        Ok(json) => Ok(serde_json::from_slice(&json).ok()),
        Err(e) if e.kind() == io::ErrorKind::NotFound && dir.parent().is_some_and(Path::is_dir) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// An upload that is on its way, and how much of it is on the disk.
fn found(dir: &Path, id: &str) -> Result<Option<(Announcement, u64)>, Refusal> {
    let Some(what) = note(dir, id)? else { return Ok(None) };
    match durable(dir, id) {
        Ok(there) => Ok(Some((what, there))),
        // It may have moved into the watch folder between the two looks.
        Err(e) => note(dir, id)?.map_or(Ok(None), |_| Err(e)),
    }
}

fn mark_of(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.at"))
}

fn discard(dir: &Path, id: &str) {
    let half_written = ["json", "at"].map(|e| dir.join(format!("{id}.{e}.tmp")));
    for file in [part_of(dir, id), note_of(dir, id), mark_of(dir, id)].into_iter().chain(half_written) {
        if let Err(e) = std::fs::remove_file(&file) {
            if e.kind() != io::ErrorKind::NotFound {
                tracing::warn!("Upload: could not remove {}: {}", file.display(), e);
            }
        }
    }
}

pub fn mtime_secs(meta: &std::fs::Metadata) -> i64 {
    let since = meta.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
    since.map_or(0, |d| d.as_secs() as i64)
}

/// `promo.mov`, `promo (2).mov`, ...
fn names(filename: &str) -> impl Iterator<Item = String> + '_ {
    let (stem, ext) = filename.rsplit_once('.').unwrap_or((filename, ""));
    (1..=999).map(move |n| if n == 1 { filename.to_string() } else { format!("{stem} ({n}).{ext}") })
}

/// With the prefix that lifts the 260 characters, as the standard library does.
#[cfg(windows)]
fn verbatim(p: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let full: Vec<u16> = std::path::absolute(p)?.as_os_str().encode_wide().chain([0]).collect();
    let starts = |with: &str| full.iter().copied().take(with.len()).eq(with.encode_utf16());
    let (prefix, from) = if starts(r"\\?\") || starts(r"\\.\") {
        ("", 0)
    } else if starts(r"\\") {
        (r"\\?\UNC\", 2)
    } else {
        (r"\\?\", 0)
    };
    Ok(prefix.encode_utf16().chain(full[from..].iter().copied()).collect())
}

/// A rename that fails when the name is taken, whoever took it since we looked.
fn move_to_new_name(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        let (from, to) = (verbatim(from)?, verbatim(to)?);
        // SAFETY: both are NUL-terminated and live through the call. No flags:
        // an existing file is an error.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::MoveFileExW(from.as_ptr(), to.as_ptr(), 0)
        };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
    #[cfg(not(windows))]
    {
        std::fs::hard_link(from, to)?;
        std::fs::remove_file(from)
    }
}

/// Nobody needs to see it in the watch folder.
fn hide(_dir: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = _dir.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: NUL-terminated and alive through the call. Only looks, so a
        // failure is of no interest.
        unsafe {
            windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(
                wide.as_ptr(),
                windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN,
            );
        }
    }
}

pub enum Look {
    NotMedia(String),
    /// Not the bytes that were announced.
    Different,
    Unknown(String),
}

/// By what is in the file, not by its name. The list of formats is checked
/// before FFprobe follows anything that is written in the file: a playlist or a
/// manifest could name other files, or a share of somebody else.
pub fn look_inside(file: &Path) -> Result<(), Look> {
    let tools = crate::bootstrap::ensure_toolchain().map_err(Look::Unknown)?;
    let mut cmd = std::process::Command::new(&tools.ffprobe);
    cmd.args(["-v", "error", "-protocol_whitelist", "file", "-format_whitelist", &CONTAINERS.join(","), "-of", "json"])
        .args(["-show_entries", "format=format_name:stream=codec_type,width,height"])
        .arg(file);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000 | 0x0000_4000);
    }
    let out = crate::child::output_with_timeout(&mut cmd, Duration::from_secs(120))
        .map_err(|e| Look::Unknown(e.to_string()))?;
    if !out.status.success() {
        // Only what is about the file itself. A crash or a share that went away
        // must not cost a whole upload.
        let said = String::from_utf8_lossy(&out.stderr);
        let about_the_file = ["Invalid data found", "whitelist", "Invalid argument", "End of file"];
        return Err(if about_the_file.iter().any(|w| said.contains(w)) {
            Look::NotMedia("FFprobe does not recognise it as media".into())
        } else {
            Look::Unknown(format!("FFprobe: {}", said.trim()))
        });
    }
    judge(&out.stdout)
}

fn judge(json: &[u8]) -> Result<(), Look> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|e| Look::Unknown(e.to_string()))?;
    let format = v["format"]["format_name"].as_str().unwrap_or("");
    if !format.split(',').any(|f| CONTAINERS.contains(&f)) {
        return Err(Look::NotMedia(format!("A {format} file is not accepted")));
    }
    let picture = v["streams"].as_array().is_some_and(|streams| {
        streams.iter().any(|s| s["codec_type"] == "video" && s["width"].as_i64().unwrap_or(0) > 0)
    });
    if picture { Ok(()) } else { Err(Look::NotMedia("There is no video in it".into())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> Rules {
        let watch = std::env::temp_dir().join(format!("pt-upload-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&watch).unwrap();
        Rules { watch, max_bytes: 1_000, include: vec![], exclude: vec!["avi".into()] }
    }

    fn announce(filename: &str, size_bytes: u64) -> Announcement {
        Announcement { filename: filename.into(), size_bytes, content_type: None, folder: None, source: None, sha256: None }
    }

    fn media(_: &Path) -> Result<(), Look> {
        Ok(())
    }

    #[test]
    fn a_name_is_never_a_path_a_device_or_a_hidden_file() {
        for good in ["promo.mov", "Δελτίο 25-12 (τελικό).mxf", "a.b.c.mp4", "COMMERCIAL.mov", "COM10.mov", "it's.mp4"] {
            assert_eq!(check_filename(good), Ok(()), "{good}");
        }
        for bad in [
            "", "..", ".", "../a.mov", r"..\a.mov", r"\\nas\x\a.mov", "C:a.mov", r"C:\a.mov", "a.mov:stream",
            "a.mov::$DATA", "CON", "con.mov", "Nul.mov", "COM1.mov", "lpt9.x.mov", "COM¹.mov", "CONIN$.mov", "aux .mov",
            "a.mov.", "a.mov ", " a.mov", ".a.mov", "~a.mov", "a\0.mov", "a\n.mov", "a*.mov", "a?.mov", "a|b.mov",
            "a.part", "a.tmp", "a.json",
        ] {
            assert!(check_filename(bad).is_err(), "{bad:?}");
        }
        assert!(check_filename(&format!("{}.mov", "α".repeat(200))).is_err());
        assert!(check_filename(&format!("{}.mov", "🎬".repeat(100))).is_err(), "two units each");
    }

    #[test]
    fn what_is_announced_is_checked_before_anything_is_written() {
        let r = rules();
        let u = Uploads::default();
        let code = |a: Announcement| u.create(&r, &a).err().map(|e| (e.status, e.code));
        assert_eq!(code(announce("a.txt", 10)), Some((415, "extension_not_accepted")));
        assert_eq!(code(announce("a.avi", 10)), Some((415, "extension_not_accepted")), "excluded in the settings");
        assert_eq!(code(announce("a.mov", 0)), Some((400, "empty_file")));
        assert_eq!(code(announce("a.mov", 1_001)), Some((413, "too_large")));
        let with = |f: &dyn Fn(&mut Announcement)| {
            let mut a = announce("a.mov", 10);
            f(&mut a);
            code(a)
        };
        assert_eq!(with(&|a| a.content_type = Some("PROMO|x".into())), Some((422, "bad_content_type")));
        assert_eq!(with(&|a| a.folder = Some("/a/../b".into())), Some((422, "bad_folder")));
        assert_eq!(with(&|a| a.source = Some("a\nb".into())), Some((422, "bad_source")));
        assert!(!r.watch.join(UPLOAD_DIR).exists());
        assert_eq!(with(&|a| a.content_type = Some("promo".into())), None);

        let gone = Rules { watch: r.watch.join("not-there"), ..r.clone() };
        assert_eq!(u.create(&gone, &announce("a.mov", 10)).unwrap_err().code, "watch_folder_unavailable");
        let huge = Rules { max_bytes: u64::MAX, ..r.clone() };
        // Elsewhere nobody asks the disk.
        #[cfg(windows)]
        assert_eq!(u.create(&huge, &announce("a.mov", u64::MAX / 2)).unwrap_err().code, "not_enough_space");
        assert_eq!(with(&|a| a.sha256 = Some("abc".into())), Some((422, "bad_sha256")));
        // Four that move are enough; four whose client never heard of them are none.
        let small = announce("b.mov", 10);
        let ids: Vec<String> = (0..3).map(|_| u.create(&huge, &small).unwrap().0).collect();
        assert_eq!(u.create(&huge, &small).unwrap_err().code, "too_many_uploads");
        let long_ago = SystemTime::now() - STILL_THERE;
        for id in ids {
            for file in [part_of(&r.watch.join(UPLOAD_DIR), &id), note_of(&r.watch.join(UPLOAD_DIR), &id)] {
                std::fs::File::options().write(true).open(file).unwrap().set_modified(long_ago).unwrap();
            }
        }
        u.create(&huge, &small).unwrap();
        let _ = std::fs::remove_dir_all(&r.watch);
    }

    struct Rig {
        rules: Rules,
        uploads: Uploads,
        pool: sqlx::SqlitePool,
    }

    impl Rig {
        async fn new() -> Rig {
            let rules = rules();
            let pool = db::init_pool(&rules.watch.join("registry.db")).await.unwrap();
            Rig { rules, uploads: Uploads::default(), pool }
        }

        fn create(&self, what: &Announcement) -> String {
            self.uploads.create(&self.rules, what).unwrap().0
        }

        async fn put(&self, id: &str, at: u64, body: impl Into<axum::body::Body>) -> Result<Received, Refusal> {
            self.put_and(id, at, body, media).await
        }

        async fn put_and(
            &self,
            id: &str,
            at: u64,
            body: impl Into<axum::body::Body>,
            look: impl FnOnce(&Path) -> Result<(), Look> + Send + 'static,
        ) -> Result<Received, Refusal> {
            self.uploads.put(self.rules.clone(), id.into(), at, body.into(), look, self.pool.clone()).await
        }

        fn at(&self, id: &str) -> Option<Received> {
            self.uploads.progress(&self.rules, id).unwrap()
        }

        fn dir(&self) -> PathBuf {
            self.rules.watch.join(UPLOAD_DIR)
        }

        async fn end(self) {
            self.pool.close().await;
            let _ = std::fs::remove_dir_all(&self.rules.watch);
        }
    }

    fn pieces(of: Vec<io::Result<&'static str>>) -> axum::body::Body {
        axum::body::Body::from_stream(tokio_stream::iter(of))
    }

    #[tokio::test]
    async fn an_upload_goes_on_where_it_stopped() {
        let mut t = Rig::new().await;
        let id = t.create(&announce("a.mov", 10));
        let part = part_of(&t.dir(), &id);

        assert_eq!(t.put(&id, 0, "0123").await.unwrap(), Received { offset: 4, size_bytes: 10, state: State::Receiving });
        let e = t.put(&id, 0, "0123").await.unwrap_err();
        assert_eq!((e.code, e.more["offset"].as_u64()), ("offset_mismatch", Some(4)));
        // More than was announced, said before or found out: none of it is kept.
        for body in ["456789ABC".into(), pieces(vec![Ok("4567"), Ok("89ABC")])] {
            let e = t.put(&id, 4, body).await.unwrap_err();
            assert_eq!((e.status, e.code), (400, "more_than_announced"));
            assert_eq!((t.at(&id).unwrap().offset, std::fs::metadata(&part).unwrap().len()), (4, 4));
        }

        // The connection breaks after a piece, and the service starts anew.
        let e = t.put(&id, 4, pieces(vec![Ok("45"), Err(io::Error::other("reset"))])).await.unwrap_err();
        assert_eq!((e.code, e.more["offset"].as_u64()), ("connection_lost", Some(6)));
        t.uploads = Uploads::default();
        assert_eq!(t.at(&id).unwrap().offset, 6);

        // After a power cut the file can be longer than what is known to be in it.
        std::fs::OpenOptions::new().append(true).open(&part).unwrap().write_all(&[0; 3]).unwrap();
        assert_eq!(t.at(&id).unwrap().offset, 6);
        assert_eq!(t.put(&id, 6, "67").await.unwrap().offset, 8);
        assert_eq!(std::fs::read(&part).unwrap(), b"01234567");

        // One at a time, and the watcher sees none of it.
        let busy = t.uploads.hold(&id, 9).unwrap();
        assert_eq!(t.put(&id, 8, "89").await.unwrap_err().code, "upload_busy");
        assert_eq!(t.uploads.cancel(&t.rules, &id, &t.pool).await.unwrap_err().code, "upload_busy");
        let later = |h: u64| SystemTime::now() + Duration::from_secs(h * 3600);
        assert_eq!(t.uploads.sweep(&t.rules.watch, later(25), &t.pool).await, 0, "one that sends is not given up");
        drop(busy);
        std::fs::write(t.dir().join("x.mov"), b"x").unwrap();
        assert!(crate::watcher::collect_candidates(&t.rules.watch).iter().all(|c| !c.path.starts_with(t.dir())));
        assert!(crate::watcher::is_temp_file_name(&t.dir().join("x.mov")));

        // Half a day is not a day.
        std::fs::write(t.dir().join(format!("{id}.at.tmp")), b"1").unwrap();
        assert_eq!(t.uploads.sweep(&t.rules.watch, later(12), &t.pool).await, 0);
        assert_eq!(t.uploads.sweep(&t.rules.watch, later(25), &t.pool).await, 1);
        assert_eq!(t.uploads.sweep(&t.rules.watch, later(25), &t.pool).await, 0, "nothing is left of it");
        assert!(t.at(&id).is_none() && !part.exists() && !mark_of(&t.dir(), &id).exists());
        assert!(!t.uploads.cancel(&t.rules, &id, &t.pool).await.unwrap());

        // A share that is away does not say that the upload is unknown.
        let id = t.create(&announce("a.mov", 10));
        t.put(&id, 0, "0123").await.unwrap();
        let away = Rules { watch: t.rules.watch.join("away"), ..t.rules.clone() };
        assert_eq!(t.uploads.progress(&away, &id).unwrap_err().code, "watch_folder_unavailable");
        assert_eq!(t.uploads.cancel(&away, &id, &t.pool).await.unwrap_err().status, 503);
        assert_eq!(t.at(&id).unwrap().offset, 4);
        t.end().await;
    }

    /// The registry is told before the file moves. Where the move did not come,
    /// nobody may take that for a file that is in the watch folder.
    #[tokio::test]
    async fn an_upload_that_never_moved_is_never_called_accepted() {
        let t = Rig::new().await;
        let told = |id: &str| db::Intake {
            upload_id: id.into(),
            input_path: t.rules.watch.join("a.mov").to_string_lossy().into_owned(),
            size_bytes: 10,
            mtime_secs: 1,
            rating: None,
            virtual_folder: None,
            source: None,
            asset_uuid: None,
            created_at: chrono::Utc::now().to_rfc3339(),
            moved: false,
        };
        let mut ids = Vec::new();
        for _ in 0..3 {
            let id = t.create(&announce("a.mov", 10));
            let e = t.put_and(&id, 0, "0123456789", |_| Err(Look::Unknown("no FFprobe".into()))).await.unwrap_err();
            assert_eq!(e.status, 503);
            db::save_intake(&t.pool, &told(&id)).await.unwrap();
            assert_eq!(t.at(&id).unwrap().state, State::Receiving, "to be looked at again");
            // Who asks while the settings have another watch folder comes here.
            assert!(accepted(&t.pool, &id).await.unwrap().is_none());
            ids.push(id);
        }
        assert!(t.uploads.cancel(&t.rules, &ids[0], &t.pool).await.unwrap());
        let e = t.put_and(&ids[1], 10, "", |_| Err(Look::NotMedia("a text".into()))).await.unwrap_err();
        assert_eq!(e.code, "not_media");
        let tomorrow = SystemTime::now() + ABANDONED_AFTER + Duration::from_secs(60);
        assert_eq!(t.uploads.sweep(&t.rules.watch, tomorrow, &t.pool).await, 1);
        for id in &ids {
            assert!(accepted(&t.pool, id).await.unwrap().is_none());
            assert_eq!(t.put(id, 10, "").await.unwrap_err().code, "upload_not_found");
        }

        // Moved, and killed before the rest was removed: that one is accepted.
        let id = t.create(&announce("a.mov", 10));
        db::save_intake(&t.pool, &told(&id)).await.unwrap();
        std::fs::remove_file(part_of(&t.dir(), &id)).unwrap();
        assert_eq!(t.uploads.sweep(&t.rules.watch, tomorrow, &t.pool).await, 1);
        assert_eq!(t.put(&id, 10, "").await.unwrap().state, State::Accepted);

        // With that folder away nobody can tell, unless the end was written down.
        let away = t.rules.watch.join("away").join("a.mov").to_string_lossy().into_owned();
        db::save_intake(&t.pool, &db::Intake { input_path: away, ..told("far") }).await.unwrap();
        assert_eq!(accepted(&t.pool, "far").await.unwrap_err().status, 503);
        db::mark_intake_moved(&t.pool, "far").await.unwrap();
        assert!(accepted(&t.pool, "far").await.unwrap().is_some());
        t.end().await;
    }

    #[tokio::test]
    async fn a_whole_upload_becomes_a_file_with_what_was_said_about_it() {
        let t = Rig::new().await;
        std::fs::write(t.rules.watch.join("a.mov"), b"other").unwrap();
        let sum = "84d89877f0d4041efb6bf91a16f0248f2fd573e6af05c19f96bedb9f882f7882";
        let what = Announcement {
            content_type: Some("promo".into()),
            folder: Some("/Promos".into()),
            source: Some("aether-studio".into()),
            sha256: Some(sum.to_uppercase()),
            ..announce("a.mov", 10)
        };

        // Not known whether it is media: it stays, to be asked again.
        let id = t.create(&what);
        let e = t.put_and(&id, 0, "0123456789", |_| Err(Look::Unknown("no FFprobe".into()))).await.unwrap_err();
        assert_eq!((e.status, t.at(&id).unwrap().offset), (503, 10));

        // The last answer is lost, and the client asks again: while it is looked
        // at, and when it is in the watch folder.
        let seen = Arc::new(tokio::sync::Notify::new());
        let (go_on, wait) = std::sync::mpsc::channel::<()>();
        let looks = {
            let seen = seen.clone();
            move |_: &Path| {
                seen.notify_one();
                let _ = wait.recv();
                Ok(())
            }
        };
        let gone = {
            let (u, rules, pool, id) = (t.uploads.clone(), t.rules.clone(), t.pool.clone(), id.clone());
            tokio::spawn(async move { u.put(rules, id, 10, axum::body::Body::empty(), looks, pool).await })
        };
        seen.notified().await;
        assert_eq!(t.at(&id).unwrap().state, State::Checking);
        let e = t.put(&id, 10, "").await.unwrap_err();
        assert_eq!((e.code, e.more["state"].as_str()), ("upload_busy", Some("checking")));
        gone.abort();
        go_on.send(()).unwrap();
        for _ in 0..500 {
            if t.at(&id).is_none() && t.uploads.0.busy.lock().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(t.put(&id, 10, "").await.unwrap().state, State::Accepted);
        assert_eq!(t.put(&id, 4, "45").await.unwrap_err().code, "already_accepted");
        assert_eq!(std::fs::read_dir(t.dir()).unwrap().count(), 0);

        assert_eq!(std::fs::read(t.rules.watch.join("a.mov")).unwrap(), b"other");
        let file = t.rules.watch.join("a (2).mov");
        assert_eq!(std::fs::read(&file).unwrap(), b"0123456789");
        let known = accepted(&t.pool, &id).await.unwrap().unwrap();
        assert_eq!(known.input_path, file.to_string_lossy());
        assert_eq!((known.rating.as_deref(), known.virtual_folder.as_deref()), (Some("NONE|NONE|PROMO|[]"), Some("/Promos")));
        let meta = std::fs::metadata(&file).unwrap();
        let (size, mtime) = (meta.len() as i64, mtime_secs(&meta));
        assert_eq!(db::intake_of_file(&t.pool, &file, size, mtime).await.unwrap(), Some(known));
        assert!(db::intake_of_file(&t.pool, &file, size + 1, mtime).await.unwrap().is_none(), "another file of that name");
        assert!(db::intake_of_file(&t.pool, &t.rules.watch.join("a.mov"), size, mtime).await.unwrap().is_none());

        // No media, or other bytes: nothing of it is left.
        let id = t.create(&announce("b.mov", 10));
        let e = t.put_and(&id, 0, "0123456789", |_| Err(Look::NotMedia("a text".into()))).await.unwrap_err();
        assert_eq!((e.code, t.at(&id)), ("not_media", None));
        let id = t.create(&Announcement { filename: "b.mov".into(), ..what });
        let e = t.put(&id, 0, "9876543210").await.unwrap_err();
        assert_eq!((e.status, e.code, t.at(&id)), (422, "checksum_mismatch", None));
        assert!(!t.rules.watch.join("b.mov").exists());
        assert_eq!(std::fs::read_dir(t.dir()).unwrap().count(), 0);
        t.end().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn uploads_of_one_name_at_the_same_time_keep_their_own_labels() {
        let t = Rig::new().await;
        let sent = ["movie", "show", "news", "spot"].map(|c| {
            let id = t.create(&Announcement { content_type: Some(c.into()), ..announce("a.mov", 10) });
            (c, id)
        });
        let puts = sent.iter().map(|(_, id)| {
            let (u, rules, pool, id) = (t.uploads.clone(), t.rules.clone(), t.pool.clone(), id.clone());
            tokio::spawn(async move { u.put(rules, id, 0, "0123456789".into(), media, pool).await })
        });
        for put in puts.collect::<Vec<_>>() {
            assert_eq!(put.await.unwrap().unwrap().state, State::Accepted);
        }
        let mut files = std::collections::HashSet::new();
        for (c, id) in &sent {
            let i = accepted(&t.pool, id).await.unwrap().unwrap();
            assert_eq!(i.rating, rating_for(c));
            assert!(Path::new(&i.input_path).is_file() && files.insert(i.input_path));
        }
        t.end().await;
    }

    #[test]
    fn a_file_in_the_watch_folder_is_never_replaced() {
        let r = rules();
        let (a, b) = (r.watch.join("a"), r.watch.join("b"));
        std::fs::write(&a, b"new").unwrap();
        std::fs::write(&b, b"old").unwrap();
        assert!(move_to_new_name(&a, &b).is_err());
        assert_eq!(std::fs::read(&b).unwrap(), b"old");
        assert!(a.exists());
        std::fs::remove_file(&b).unwrap();
        move_to_new_name(&a, &b).unwrap();
        assert_eq!((std::fs::read(&b).unwrap().as_slice(), a.exists()), (b"new".as_slice(), false));
        assert_eq!(names("a.b.mov").take(3).collect::<Vec<_>>(), ["a.b.mov", "a.b (2).mov", "a.b (3).mov"]);
        // Longer than Windows takes without being asked to.
        let deep = r.watch.join("x".repeat(120)).join("y".repeat(120));
        std::fs::create_dir_all(&deep).unwrap();
        let far = deep.join(format!("{}.mov", "ω".repeat(100)));
        move_to_new_name(&b, &far).unwrap();
        assert_eq!(std::fs::read(&far).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&r.watch);
    }

    #[test]
    fn only_a_container_with_a_picture_is_media() {
        let ok = |json: &str| judge(json.as_bytes()).is_ok();
        let video = r#""streams":[{"codec_type":"audio"},{"codec_type":"video","width":1920,"height":1080}]"#;
        assert!(ok(&format!(r#"{{"format":{{"format_name":"mov,mp4,m4a,3gp,3g2,mj2"}},{video}}}"#)));
        assert!(!ok(&format!(r#"{{"format":{{"format_name":"hls"}},{video}}}"#)), "a playlist");
        assert!(!ok(&format!(r#"{{"format":{{"format_name":"concat"}},{video}}}"#)));
        assert!(!ok(&format!(r#"{{"format":{{"format_name":"png_pipe"}},{video}}}"#)));
        assert!(!ok(r#"{"format":{"format_name":"mov,mp4"},"streams":[{"codec_type":"audio"}]}"#));
    }

    #[test]
    fn the_content_type_is_written_the_way_aether_keeps_it() {
        assert_eq!(rating_for("promo").as_deref(), Some("NONE|NONE|PROMO|[]"));
        assert_eq!(rating_for("PROMO"), None);
        for c in CONTENT_TYPES {
            assert!(db::is_valid_rating(&rating_for(c).unwrap()), "{c}");
        }
    }
}
