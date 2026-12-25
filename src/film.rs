//! `GET /api/v2/jobs/{id}/film`: ten small pictures of the source of a job that
//! is being processed, for the page to lay the progress over.
//!
//! Made only when a page asks, once for a job, and kept in memory until the job
//! ends. It is an ornament: it takes no place of an ingest, gives way to
//! playout, and whatever goes wrong with it is a 404 and nothing more. FFmpeg
//! hands the picture over through its pipe, so there is no file to clean up.

use crate::bootstrap::ToolPaths;
use crate::child;
use crate::config::{PerformanceProfile, Switch};
use crate::jobs::{JobRecord, JobState};
use crate::previews::{secs, Failure, Maker, NO_COMBING, TILE_H, TILE_W};
use crate::server::{AssetId, ServerState};
use crate::service_handle::ServiceState;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, watch, OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

const TILES: i64 = 10;
const MIN_MS: i64 = 2_000;
const MAX_BYTES: usize = 500 * 1024;
/// For the wait for a turn and FFmpeg together.
const TIME: Duration = Duration::from_secs(20);
/// For a child that was killed to be gone. On a share that hangs it may never be.
const GRACE: Duration = Duration::from_secs(2);
/// No request waits longer than this, whatever happens.
const LONGEST_WAIT: Duration = Duration::from_secs(25);

/// What a film is made from. All of it is from the record of the job.
#[derive(Debug, Clone)]
pub struct Order {
    pub source: String,
    pub duration_ms: i64,
    pub ffmpeg: Option<PathBuf>,
    /// What is left of the time.
    pub timeout: Duration,
}

/// Makes the picture, on a thread of its own and under an
/// [`interrupt_scope`](child::interrupt_scope).
type Make = Arc<dyn Fn(&Order) -> Result<Vec<u8>, String> + Send + Sync>;

/// One stretch of work on a job. A retry, or a start after a stop, is another
/// one, also when the number of the attempt is the same.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Run {
    job: String,
    since: Option<String>,
    stops: u64,
}

#[derive(Debug, Clone)]
enum Film {
    Making,
    Made(Bytes),
    None,
}

struct Held {
    run: Run,
    attempt: u32,
    film: watch::Receiver<Film>,
}

#[derive(Clone)]
pub struct Films {
    make: Arc<Mutex<(Duration, Make)>>,
    /// One at a time over the whole service.
    turn: Arc<Semaphore>,
    /// By job, also what failed, until the job ends.
    held: Arc<Mutex<HashMap<String, Held>>>,
}

impl Default for Films {
    fn default() -> Self {
        Self {
            make: Arc::new(Mutex::new((TIME, Arc::new(make_film)))),
            turn: Arc::new(Semaphore::new(1)),
            held: Arc::default(),
        }
    }
}

/// The run of a job that is being processed now, and nothing else.
fn running(state: &ServerState, id: &str) -> Option<(Run, JobRecord)> {
    let handle = &state.service_handle;
    // First: a stop that comes in between makes this an old run.
    let stops = handle.stops();
    let job = state.jobs.get(id)?;
    let runs = job.state == JobState::Processing && !job.cancel_requested && handle.state() != ServiceState::Stopping;
    runs.then(|| (Run { job: job.id.clone(), since: job.work_started_at.clone(), stops }, job))
}

fn still_runs(state: &ServerState, run: &Run) -> bool {
    running(state, &run.job).is_some_and(|(now, _)| now == *run)
}

/// The rules of the previews of an old file, but not that they give way to the
/// ingest: there always is one here.
fn may_be_made(state: &ServerState) -> bool {
    let wanted = {
        let c = state.config.lock();
        c.performance.profile != PerformanceProfile::Light && c.performance.previews != Switch::Off
    };
    let now = state.service_handle.previews.situation(&state.service_handle);
    wanted && !now.light && !now.on_air
}

impl Films {
    /// Another way to make them, and another limit of time, for a test without
    /// FFmpeg. `make` has to look at [`child::interrupted`].
    pub fn make_with(&self, time: Duration, make: impl Fn(&Order) -> Result<Vec<u8>, String> + Send + Sync + 'static) {
        *self.make.lock() = (time, Arc::new(make));
    }

    /// How many jobs there is a film of, or a failure to remember.
    pub fn held(&self) -> usize {
        self.held.lock().len()
    }

    /// The film of this run, which begins to be made if nobody asked before.
    fn of(&self, state: &ServerState, run: Run, job: JobRecord) -> Option<watch::Receiver<Film>> {
        let mut held = self.held.lock();
        if let Some(h) = held.get(&run.job).filter(|h| h.run == run) {
            // Another attempt may try again, but has no need to where there is
            // a picture of this source.
            let failed = matches!(*h.film.borrow(), Film::None);
            if h.attempt == job.attempt || !failed {
                return Some(h.film.clone());
            }
        }
        if !may_be_made(state) {
            return None;
        }
        let (tx, film) = watch::channel(Film::Making);
        held.insert(run.job.clone(), Held { run: run.clone(), attempt: job.attempt, film: film.clone() });
        // On its own: the caller may leave, and another one may be waiting.
        tokio::spawn(self.clone().look_after(state.clone(), run, job, tx));
        Some(film)
    }

    /// From the first request to the end of the job.
    async fn look_after(self, state: ServerState, run: Run, job: JobRecord, tx: watch::Sender<Film>) {
        let mine = tx.subscribe();
        let Some(film) = self.make(&state, &run, &job).await else {
            // First, so that who asks again after this answer gets a new try.
            self.forget(&run.job, &mine);
            tx.send_replace(Film::None);
            return;
        };
        tx.send_replace(film);
        while still_runs(&state, &run) {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        self.forget(&run.job, &mine);
    }

    /// Unless the job has a newer one by now.
    fn forget(&self, job: &str, mine: &watch::Receiver<Film>) {
        let mut held = self.held.lock();
        if held.get(job).is_some_and(|h| h.film.same_channel(mine)) {
            held.remove(job);
        }
    }

    /// `None` when it was called off, or never had its turn: not a try.
    async fn make(&self, state: &ServerState, run: &Run, job: &JobRecord) -> Option<Film> {
        let (time, make) = self.make.lock().clone();
        let deadline = Instant::now() + time;
        let wanted = {
            let (state, run) = (state.clone(), run.clone());
            move || still_runs(&state, &run) && may_be_made(&state)
        };
        let (permit, had_to_wait) = match self.turn.clone().try_acquire_owned() {
            Ok(permit) => (permit, false),
            Err(_) => (self.wait_for_turn(deadline, &wanted).await?, true),
        };
        // The cached one, or a look at the programs on the local disk.
        let ffmpeg = tokio::time::timeout_at(deadline, state.toolchain()).await.ok()?.ffmpeg_path.map(PathBuf::from);
        let order = Order {
            source: job.input_path.clone(),
            duration_ms: job.duration_ms,
            ffmpeg,
            timeout: deadline.saturating_duration_since(Instant::now()),
        };

        let called_off = Arc::new(AtomicBool::new(false));
        let check: child::InterruptCheck = {
            let called_off = called_off.clone();
            Arc::new(move || {
                if !wanted() {
                    called_off.store(true, Ordering::SeqCst);
                }
                // The clock itself, and not only the patience of `child.rs`,
                // which counts slower under a CPU share.
                called_off.load(Ordering::SeqCst) || Instant::now() >= deadline
            })
        };
        let (tx, rx) = oneshot::channel();
        // A plain thread: one that hangs on a share must not hold up the end of
        // the runtime. It keeps the turn until its child is really gone, so that
        // no more of them pile up on that share.
        let work = move || {
            let _permit = permit;
            let _scope = child::interrupt_scope(check);
            if !child::interrupted() {
                let _ = tx.send(make(&order));
            }
        };
        if let Err(e) = std::thread::Builder::new().name("job-film".into()).spawn(work) {
            tracing::warn!("No film of a job: no thread: {}", e);
            return None;
        }
        let answer = tokio::time::timeout_at(deadline + GRACE, rx).await;
        let why = match answer {
            Ok(Ok(Ok(film))) if film.len() <= MAX_BYTES => return Some(Film::Made(film.into())),
            Ok(Ok(Ok(film))) => format!("{} bytes are too many", film.len()),
            Ok(Ok(Err(why))) => why,
            Ok(Err(_)) => "it was not begun, or panicked".into(),
            Err(_) => "it hangs".into(),
        };
        // Short of time only because of another film.
        let cut_short = had_to_wait && Instant::now() >= deadline;
        if called_off.load(Ordering::SeqCst) || cut_short {
            return None;
        }
        // What FFmpeg says has the path of the file in it.
        tracing::info!(job = %run.job, "No film of this job");
        tracing::debug!(job = %run.job, "No film: {}", why);
        Some(Film::None)
    }

    async fn wait_for_turn(&self, deadline: Instant, wanted: &impl Fn() -> bool) -> Option<OwnedSemaphorePermit> {
        let turn = self.turn.clone().acquire_owned();
        tokio::pin!(turn);
        loop {
            tokio::select! {
                permit = &mut turn => return permit.ok(),
                _ = tokio::time::sleep(Duration::from_millis(100)) => {
                    if !wanted() || Instant::now() >= deadline {
                        return None;
                    }
                }
            }
        }
    }
}

/// The picture `i`: the keyframe before the middle of that tenth. One seek, and
/// nothing in between is read.
fn tile_args(source: &str, duration_ms: i64, i: i64) -> Vec<String> {
    let at = secs((2 * i + 1) * duration_ms / (2 * TILES));
    // By the shape it is shown in: the pixels of a source need not be square, as
    // those of a published file are. The rows of a bitmap begin at the bottom.
    let shape = format!(
        "{NO_COMBING},\
         scale=w='max(2,2*round(min({TILE_W},{TILE_H}*dar)/2))':h='max(2,2*round(min({TILE_H},{TILE_W}/dar)/2))',\
         pad={TILE_W}:{TILE_H}:-1:-1,setsar=1,vflip,setpts=0"
    );
    // Before that moment, and not the next one after it: there may be none. Its
    // time is then below 0, and FFmpeg would drop it.
    ["-threads", "1", "-skip_frame", "nokey", "-an", "-sn", "-dn", "-noaccurate_seek", "-ss", &at, "-i", source,
     "-filter_threads", "1", "-map", "0:v:0", "-vf", &shape, "-fps_mode", "passthrough", "-frames:v", "1", "-pix_fmt", "bgr24", "-f", "rawvideo", "pipe:1"]
        .map(String::from)
        .to_vec()
}

const TILE_ROW: usize = TILE_W * 3;

/// The tiles side by side, as a bitmap: no encoder is needed for that, and its
/// size is always the same.
fn strip(tiles: &[Vec<u8>]) -> Vec<u8> {
    const HEAD: usize = 54;
    let size = HEAD + tiles.len() * TILE_ROW * TILE_H;
    let mut out = Vec::with_capacity(size);
    out.extend(b"BM");
    for n in [size, 0, HEAD, 40, tiles.len() * TILE_W, TILE_H] {
        out.extend((n as u32).to_le_bytes());
    }
    // One plane, 24 bits, not compressed.
    out.extend([1, 0, 24, 0]);
    out.resize(HEAD, 0);
    for row in 0..TILE_H {
        for tile in tiles {
            out.extend(&tile[row * TILE_ROW..(row + 1) * TILE_ROW]);
        }
    }
    out
}

/// One FFmpeg after the other. Ten decoders in one would be faster by little, and
/// take 2 GB for a moment with a source in UHD.
fn make_film(order: &Order) -> Result<Vec<u8>, String> {
    let ffmpeg = order.ffmpeg.clone().ok_or("there is no FFmpeg")?;
    let tools = ToolPaths { ffmpeg, ffprobe: PathBuf::new() };
    // The priority of the encode. At the lowest one, beside an encode that takes
    // every core, it would not be done in time.
    let maker = Maker { tools: &tools, dir: Path::new(""), gently: false };
    let end = std::time::Instant::now() + order.timeout;
    let mut tiles = Vec::new();
    for i in 0..TILES {
        let left = end.saturating_duration_since(std::time::Instant::now());
        let (tile, _) = maker
            .ffmpeg_and_log(&tile_args(&order.source, order.duration_ms, i), left, |pipe| {
                let mut tile = Vec::new();
                let _ = pipe.take((TILE_ROW * TILE_H) as u64 + 1).read_to_end(&mut tile);
                tile
            })
            .map_err(|e| match e {
                Failure::Bad(why) | Failure::NotNow(why) => why,
                other => format!("{other:?}"),
            })?;
        if tile.len() != TILE_ROW * TILE_H {
            return Err(format!("no picture {} of {TILES}", i + 1));
        }
        tiles.push(tile);
    }
    Ok(strip(&tiles))
}

async fn film_of(state: &ServerState, id: &str) -> Option<Bytes> {
    let (run, job) = running(state, id)?;
    // Not known before the probe, which is no failure to remember.
    if job.duration_ms < MIN_MS {
        return None;
    }
    let mut film = state.service_handle.films.of(state, run, job)?;
    let made = film.wait_for(|f| !matches!(f, Film::Making));
    let made = tokio::time::timeout(LONGEST_WAIT, made).await.ok()?.ok()?;
    match &*made {
        Film::Made(film) => Some(film.clone()),
        _ => None,
    }
}

/// Whatever the reason, the answer is the same: there is no film to show.
pub(crate) async fn get_job_film(State(state): State<ServerState>, id: Result<AssetId, Response>) -> Response {
    let film = match id {
        Ok(AssetId(id)) => film_of(&state, &id).await,
        Err(_) => None,
    };
    let headers = [(header::CACHE_CONTROL, "private, no-store"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff")];
    match film {
        Some(film) => (headers, [(header::CONTENT_TYPE, "image/bmp")], film).into_response(),
        None => (StatusCode::NOT_FOUND, headers, Json(serde_json::json!({ "error": "no_film" }))).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_film_looks_at_the_middle_of_each_tenth_and_only_at_keyframes() {
        for (i, at) in [(0, "3.000"), (9, "57.000")] {
            let args = tile_args("D:/w/a.mxf", 60_000, i);
            let after = |flag: &str| args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone()).unwrap();
            assert_eq!((after("-ss").as_str(), after("-skip_frame").as_str()), (at, "nokey"));
        }
    }

    #[test]
    fn the_tiles_stand_side_by_side() {
        let tiles: Vec<Vec<u8>> = (0..TILES as u8).map(|i| vec![i; TILE_ROW * TILE_H]).collect();
        let film = strip(&tiles);
        assert!(film.len() <= MAX_BYTES);
        let number = |at: usize| u32::from_le_bytes(film[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!((number(2), number(10), number(18), number(22)), (film.len(), 54, 1600, 90));
        let last_row = &film[film.len() - 10 * TILE_ROW..];
        assert_eq!((last_row[0], last_row[TILE_ROW - 1], last_row[TILE_ROW], last_row[9 * TILE_ROW]), (0, 0, 1, 9));
    }
}
