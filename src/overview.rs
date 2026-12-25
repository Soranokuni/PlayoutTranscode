//! `GET /api/v2/overview`: the room on the disks, how fast they fill, what the
//! recycle bin holds, and how fast the last day's work went.
//!
//! Worked out only when a page asks, and then for every page that asks within a
//! minute. The folders are asked on one plain thread: a NAS that is off can hold
//! a call for minutes, and there must never be a second thread waiting for it.

use crate::db::JOB_HISTORY_RETENTION_DAYS;
use crate::disk::{self, Space};
use crate::jobs::JobQueue;
use crate::server::{Cached, ServerState};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, DurationRound, TimeDelta, Utc};
use parking_lot::Mutex;
use serde::Serialize;
use sqlx::SqlitePool;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const KEPT_FOR: Duration = Duration::from_secs(60);
/// What did not answer by then is null.
const DISK_LIMIT: Duration = Duration::from_secs(3);
/// How old what an earlier thread found may be, to stand in for that.
const LAST_FOR: Duration = Duration::from_secs(60 * 60);
const HOURS: i64 = 24;

pub struct Overview {
    /// `None` when the registry did not answer.
    kept: Cached<Option<Arc<(Folders, serde_json::Value)>>>,
    asked: Arc<Asked>,
}

/// The target and the watch folder an answer is about.
type Folders = (String, String);

#[derive(Default)]
pub(crate) struct Asked {
    /// The thread that asks the folders has not come back yet.
    asking: AtomicBool,
    /// What the last one that came back had found, also if it was too late for
    /// its own answer. A slow share would never get its sizes shown otherwise.
    last: Mutex<Option<Last>>,
}

struct Last {
    folders: Folders,
    at: Instant,
    found: Found,
}

impl Default for Overview {
    fn default() -> Self {
        Self { kept: Cached::new(KEPT_FOR), asked: Arc::default() }
    }
}

pub(crate) async fn get_overview(State(state): State<ServerState>) -> Response {
    let folders: Folders = {
        let config = state.config.lock();
        (config.paths.target_folder.trim().to_string(), config.paths.watch_folder.trim().to_string())
    };
    // To its end even if this client leaves: others may be waiting for it, and
    // the next one would find the folders still being asked.
    let answer = tokio::spawn(async move {
        let o = &state.overview;
        // The settings were changed since.
        if o.kept.peek().await.flatten().is_some_and(|kept| kept.0 != folders) {
            o.kept.invalidate().await;
        }
        let found = o
            .kept
            .get_or_refresh(|| async {
                match work_out(&state.pool, &state.jobs, &o.asked, &folders).await {
                    Ok(v) => Some(Arc::new((folders, v))),
                    Err(e) => {
                        tracing::error!("DB error on the overview: {}", e);
                        None
                    }
                }
            })
            .await;
        if found.is_none() {
            o.kept.invalidate().await;
        }
        found
    });
    match answer.await {
        Ok(Some(v)) => Json(&v.1).into_response(),
        _ => {
            let error = serde_json::json!({ "error": "database error" });
            (StatusCode::INTERNAL_SERVER_ERROR, Json(error)).into_response()
        }
    }
}

#[derive(sqlx::FromRow)]
struct Done {
    id: String,
    output_path: Option<String>,
    duration_ms: i64,
    began: Option<String>,
    finished_at: String,
}

async fn work_out(
    pool: &SqlitePool,
    jobs: &JobQueue,
    asked: &Arc<Asked>,
    folders: &Folders,
) -> Result<serde_json::Value, sqlx::Error> {
    let now = Utc::now();
    // Before the finished ones, so that a job which ends in between is in one
    // of the two, and not in neither.
    let running = jobs.active();
    let since = now - TimeDelta::days(JOB_HISTORY_RETENTION_DAYS);
    let done: Vec<Done> = sqlx::query_as(
        "SELECT id, output_path, duration_ms, COALESCE(work_started_at, started_at) AS began, finished_at
         FROM transcode_jobs WHERE phase = 'completed' AND finished_at >= ?1",
    )
    .bind(since.to_rfc3339())
    .fetch_all(pool)
    .await?;
    let oldest: Option<String> = sqlx::query_scalar(
        "SELECT MIN(finished_at) FROM transcode_jobs WHERE state NOT IN ('Pending', 'Processing')",
    )
    .fetch_one(pool)
    .await?;
    let in_bin: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_assets WHERE deleted_at IS NOT NULL")
        .fetch_one(pool)
        .await?;
    // Purging counts the rows of a path in the same way.
    let only_in_bin: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT current_path FROM media_assets AS a
         WHERE deleted_at IS NOT NULL AND current_path != ''
           AND NOT EXISTS (SELECT 1 FROM media_assets AS b
                           WHERE b.current_path = a.current_path AND b.deleted_at IS NULL)",
    )
    .fetch_all(pool)
    .await?;

    let mut work: Vec<Work> = done
        .iter()
        .filter_map(|j| Work::new(time(j.began.as_deref())?, time(Some(&j.finished_at))?, j.duration_ms as f64))
        .collect();
    let finished: HashSet<&str> = done.iter().map(|j| j.id.as_str()).collect();
    work.extend(running.iter().filter(|j| !j.cancel_requested && !finished.contains(j.id.as_str())).filter_map(|j| {
        let media = j.duration_ms as f64 * f64::from(j.progress.clamp(0.0, 100.0)) / 100.0;
        Work::new(time(j.work_started_at.as_deref().or(j.started_at.as_deref()))?, now, media)
    }));

    let q = Questions {
        target: PathBuf::from(&folders.0),
        watch: PathBuf::from(&folders.1),
        published: done.iter().filter_map(|j| j.output_path.clone()).collect(),
        only_in_bin,
    };
    let found = ask(asked, folders, DISK_LIMIT, move |found| q.ask(found)).await;

    let history = time(oldest.as_deref()).map_or(TimeDelta::zero(), |t| now - t);
    Ok(serde_json::json!({
        "at": now.to_rfc3339(),
        "target": found.target,
        "watch": found.watch.map(|(s, same)| serde_json::json!({
            "free_bytes": s.free_bytes, "total_bytes": s.total_bytes, "same_volume": same,
        })),
        "fill": fill(found.published, history, found.target.map(|s| s.free_bytes)),
        "bin": { "assets": in_bin, "bytes": found.bin },
        "hours": hours(now, &work),
    }))
}

fn time(text: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text?).ok().map(|t| t.to_utc())
}

// ---------------------------------------------------------------------------
// The folders
// ---------------------------------------------------------------------------

/// What the folders said so far. `None`: not yet, or nobody can say.
#[derive(Debug, Clone, Default)]
struct Found {
    target: Option<Space>,
    /// The target folder answers. Only for [`room`].
    there: bool,
    /// And whether it is the volume of the target folder.
    watch: Option<(Space, bool)>,
    published: Option<u64>,
    bin: Option<u64>,
}

impl Found {
    /// This, and what is missing of it from an earlier one.
    /// Not the free space: old numbers there would hide that a disk is gone.
    fn or(self, last: Found) -> Found {
        Found {
            published: self.published.or(last.published),
            bin: self.bin.or(last.bin),
            ..self
        }
    }
}

struct Questions {
    target: PathBuf,
    watch: PathBuf,
    published: Vec<String>,
    only_in_bin: Vec<String>,
}

impl Questions {
    /// Blocking. Each answer is there as soon as it is known.
    fn ask(self, found: &Mutex<Found>) {
        // An empty path would be the folder the service runs in.
        let set = |p: &Path| !p.as_os_str().is_empty();
        if set(&self.target) {
            let space = disk::space(&self.target);
            found.lock().target = space;
        }
        if set(&self.watch) {
            let space = disk::space(&self.watch).map(|s| (s, disk::same_volume(&self.watch, &self.target)));
            found.lock().watch = space;
        }
        // Without the folder every file looks gone, which is not zero bytes.
        let Some(target) = self.target.canonicalize().ok().filter(|_| set(&self.target)) else { return };
        let watch = self.watch.canonicalize().ok().filter(|_| set(&self.watch));
        let bytes = |files: &[String]| {
            let ours: HashSet<PathBuf> = files
                .iter()
                .filter_map(|f| Path::new(f).canonicalize().ok())
                // A row that was never published has the source as its path, and
                // purging leaves that alone.
                .filter(|f| f.starts_with(&target) && !watch.as_ref().is_some_and(|w| f.starts_with(w)))
                .collect();
            ours.iter().filter_map(|f| f.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum()
        };
        let published = bytes(&self.published);
        found.lock().published = Some(published);
        let bin = bytes(&self.only_in_bin);
        found.lock().bin = Some(bin);
    }
}

/// Whether the target folder answers, and the room on its disk, for
/// `notify.rs`, which has an `asked` of its own: the page may be counting files.
pub(crate) async fn room(
    asked: &Arc<Asked>,
    target: &str,
    look: fn(&Path) -> (bool, Option<Space>),
) -> (bool, Option<Space>) {
    let folder = PathBuf::from(target);
    let question = move |found: &Mutex<Found>| {
        let (there, space) = look(&folder);
        let mut found = found.lock();
        (found.there, found.target) = (there, space);
    };
    let found = ask(asked, &(target.to_string(), String::new()), DISK_LIMIT, question).await;
    (found.there, found.target)
}

/// What `question` finds about `folders` within `limit`, on a thread of its own.
/// There is none while an earlier one still waits for a folder. What is not
/// known by then is taken from the last thread that came back.
///
/// Not `spawn_blocking`: a runtime that goes away waits for those.
async fn ask(
    asked: &Arc<Asked>,
    folders: &Folders,
    limit: Duration,
    question: impl FnOnce(&Mutex<Found>) + Send + 'static,
) -> Found {
    struct Asking(Arc<Asked>);
    impl Drop for Asking {
        fn drop(&mut self) {
            self.0.asking.store(false, Ordering::SeqCst);
        }
    }
    let last = {
        let last = asked.last.lock();
        let ours = last.as_ref().filter(|l| l.folders == *folders && l.at.elapsed() < LAST_FOR);
        ours.map(|l| l.found.clone()).unwrap_or_default()
    };
    if asked.asking.swap(true, Ordering::SeqCst) {
        return Found::default().or(last);
    }
    let until_back = Asking(asked.clone());
    let found = Arc::new(Mutex::new(Found::default()));
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let (out, folders) = (found.clone(), folders.clone());
    let thread = std::thread::Builder::new().name("overview".into()).spawn(move || {
        question(&out);
        let found = out.lock().clone();
        *until_back.0.last.lock() = Some(Last { folders, at: Instant::now(), found });
        drop(until_back);
        let _ = tx.send(());
    });
    if let Err(e) = thread {
        tracing::warn!("The folders could not be asked for their room: {}", e);
    }
    let came_back = matches!(tokio::time::timeout(limit, rx).await, Ok(Ok(())));
    let so_far = found.lock().clone();
    // One that came back says null where nobody can know, and that holds.
    if came_back { so_far } else { so_far.or(last) }
}

// ---------------------------------------------------------------------------
// The numbers
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Serialize)]
struct Fill {
    /// Null when the target folder did not answer.
    bytes: Option<u64>,
    /// Whole days of history behind it.
    days: i64,
    per_day: Option<u64>,
    days_left: Option<u64>,
}

fn fill(bytes: Option<u64>, history: TimeDelta, free: Option<u64>) -> Fill {
    let history = history.clamp(TimeDelta::zero(), TimeDelta::days(JOB_HISTORY_RETENTION_DAYS));
    let days = history.num_seconds() as f64 / 86_400.0;
    let per_day = bytes.filter(|_| days >= 1.0).map(|b| (b as f64 / days).round() as u64);
    Fill {
        bytes,
        days: history.num_days(),
        per_day,
        days_left: free.zip(per_day.filter(|p| *p > 0)).map(|(free, p)| free / p),
    }
}

/// The time one job worked, and how much media it got through in it.
#[derive(Debug, Clone, Copy)]
struct Work {
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    media_ms: f64,
}

impl Work {
    /// `None` when the clock was set back in between: nobody knows how long it took.
    fn new(from: DateTime<Utc>, to: DateTime<Utc>, media_ms: f64) -> Option<Self> {
        (to > from).then_some(Self { from, to, media_ms })
    }
}

#[derive(Debug, Serialize)]
struct Hour {
    start: String,
    media_ms: i64,
    work_ms: i64,
    speed: Option<f64>,
}

/// The last 24 hours by the clock, the oldest first and the current one last.
/// The media of a job is spread evenly over the time it worked.
fn hours(now: DateTime<Utc>, work: &[Work]) -> Vec<Hour> {
    let current = now.duration_trunc(TimeDelta::hours(1)).unwrap_or(now);
    (0..HOURS)
        .map(|i| {
            let start = current - TimeDelta::hours(HOURS - 1 - i);
            let end = start + TimeDelta::hours(1);
            let (mut media, mut worked) = (0.0, 0.0);
            for w in work {
                let part = (w.to.min(end) - w.from.max(start)).num_milliseconds().max(0) as f64;
                let whole = (w.to - w.from).num_milliseconds().max(1) as f64;
                worked += part;
                media += w.media_ms * part / whole;
            }
            Hour {
                start: start.to_rfc3339(),
                media_ms: media.round() as i64,
                work_ms: worked as i64,
                speed: (worked > 0.0).then(|| (media / worked * 10.0).round() / 10.0),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use std::sync::atomic::AtomicUsize;

    fn at(text: &str) -> DateTime<Utc> {
        time(Some(text)).unwrap()
    }

    #[test]
    fn a_job_counts_in_every_hour_it_worked_in() {
        let now = at("2026-12-25T10:30:00+00:00");
        // Two hours and a half, five hours of media: twice as fast as it plays.
        let long = Work::new(at("2026-12-25T06:30:00+00:00"), at("2026-12-25T09:00:00+00:00"), 18_000_000.0).unwrap();
        // At the same time as a part of it, and with the clock of another zone.
        let short = Work::new(at("2026-12-25T10:50:00+02:00"), at("2026-12-25T11:00:00+02:00"), 4_800_000.0).unwrap();
        let h = hours(now, &[long, short]);
        assert_eq!(h.len(), 24);
        assert_eq!((h[0].start.as_str(), h[23].start.as_str()), ("2026-12-24T11:00:00+00:00", "2026-12-25T10:00:00+00:00"));
        let of = |i: usize| (h[i].media_ms, h[i].work_ms, h[i].speed);
        assert_eq!(of(18), (0, 0, None));
        assert_eq!(of(19), (3_600_000, 1_800_000, Some(2.0)));
        assert_eq!(of(20), (7_200_000, 3_600_000, Some(2.0)));
        assert_eq!(of(21), (12_000_000, 4_200_000, Some(2.9)));
        assert_eq!(of(22), (0, 0, None));
    }

    #[test]
    fn what_began_before_the_window_counts_only_inside_it() {
        let now = at("2026-12-25T10:30:00+00:00");
        // 25 hours up to 11:30 of yesterday, half an hour of them in the window.
        let w = Work::new(at("2026-12-23T10:30:00+00:00"), at("2026-12-24T11:30:00+00:00"), 90_000_000.0).unwrap();
        let h = hours(now, &[w]);
        assert_eq!((h[0].media_ms, h[0].work_ms), (1_800_000, 1_800_000));
        assert!(h[1..].iter().all(|h| h.work_ms == 0));
    }

    #[test]
    fn a_running_job_counts_up_to_now_and_one_without_progress_is_slow_not_absent() {
        let now = at("2026-12-25T10:30:00+00:00");
        let h = hours(now, &[Work::new(at("2026-12-25T10:20:00+00:00"), now, 0.0).unwrap()]);
        assert_eq!((h[23].work_ms, h[23].speed), (600_000, Some(0.0)));
    }

    #[test]
    fn a_clock_that_went_back_is_no_work() {
        let (a, b) = (at("2026-12-25T10:00:00+00:00"), at("2026-12-25T09:00:00+00:00"));
        assert!(Work::new(a, b, 1.0).is_none() && Work::new(a, a, 1.0).is_none());
        assert!(hours(a, &[]).iter().all(|h| h.speed.is_none()));
    }

    #[test]
    fn how_fast_it_fills_needs_a_day_of_history() {
        let days = |d: f64| TimeDelta::seconds((d * 86_400.0) as i64);
        let of = |bytes, history, free| {
            let f = fill(bytes, history, free);
            (f.days, f.per_day, f.days_left)
        };
        assert_eq!(of(Some(1_000), days(2.5), Some(4_000)), (2, Some(400), Some(10)));
        assert_eq!(of(Some(1_000), days(9.0), Some(4_000)), (5, Some(200), Some(20)), "no more than is kept");
        assert_eq!(of(Some(1_000), days(0.9), Some(4_000)), (0, None, None));
        assert_eq!(of(Some(1_000), days(-3.0), Some(4_000)), (0, None, None), "the clock went back");
        assert_eq!(of(Some(0), days(3.0), Some(4_000)), (3, Some(0), None), "nothing came in");
        assert_eq!(of(Some(1_000), days(5.0), None), (5, Some(200), None));
        assert_eq!(of(None, days(5.0), Some(4_000)), (5, None, None), "the folder is away");
    }

    #[tokio::test]
    async fn a_folder_that_hangs_costs_one_thread_and_hides_no_answer_before_it() {
        static THREADS: AtomicUsize = AtomicUsize::new(0);
        let (asked, limit) = (Arc::new(Asked::default()), Duration::from_millis(100));
        let media = Folders::default();
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let some = Space { free_bytes: 1, total_bytes: 2 };
        let found = ask(&asked, &media, limit, move |found| {
            THREADS.fetch_add(1, Ordering::SeqCst);
            found.lock().target = Some(some);
            let _ = gate.recv();
            found.lock().bin = Some(1);
        })
        .await;
        assert_eq!((found.target, found.bin), (Some(some), None));
        for _ in 0..3 {
            let next = ask(&asked, &media, limit, |_| {
                THREADS.fetch_add(1, Ordering::SeqCst);
            })
            .await;
            assert!(next.target.is_none());
        }
        assert_eq!(THREADS.load(Ordering::SeqCst), 1);
        // Back again, and so is the next answer.
        drop(go);
        came_back(&asked).await;
        let next = ask(&asked, &media, Duration::from_secs(10), |found| found.lock().bin = Some(7)).await;
        assert_eq!(next.bin, Some(7));
        // One that panics does not count as hanging for ever.
        ask(&asked, &media, Duration::from_secs(10), |_| panic!("expected by this test")).await;
        assert!(!asked.asking.load(Ordering::SeqCst));
    }

    async fn came_back(asked: &Asked) {
        for _ in 0..200 {
            if !asked.asking.load(Ordering::SeqCst) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// A share that takes longer than the limit for the sizes, every time.
    #[tokio::test]
    async fn what_a_late_thread_finds_is_in_the_next_answer_about_the_same_folders() {
        let (asked, limit) = (Arc::new(Asked::default()), Duration::from_millis(100));
        let [old, new] = ["D:/old", "D:/new"].map(|target| (target.to_string(), "D:/watch".to_string()));
        let slow = |folders: &Folders, bytes: u64| {
            let (go, gate) = std::sync::mpsc::channel::<()>();
            let (asked, folders) = (asked.clone(), folders.clone());
            async move {
                let question = move |found: &Mutex<Found>| {
                    let _ = gate.recv();
                    found.lock().published = Some(bytes);
                    found.lock().bin = Some(bytes);
                };
                let found = ask(&asked, &folders, limit, question).await;
                drop(go);
                came_back(&asked).await;
                (found.published, found.bin)
            }
        };
        assert_eq!(slow(&old, 1).await, (None, None), "nothing is known yet");
        assert_eq!(slow(&old, 2).await, (Some(1), Some(1)));
        assert_eq!(slow(&new, 3).await, (None, None), "that was the other folder");
        assert_eq!(slow(&new, 4).await, (Some(3), Some(3)));
        // One that is back in time and knows nothing is right.
        let found = ask(&asked, &new, Duration::from_secs(10), |_| {}).await;
        assert_eq!((found.published, found.bin), (None, None));
    }

    /// A registry as it was before `work_started_at`.
    #[tokio::test]
    async fn jobs_from_before_the_time_of_work_was_kept_still_count() {
        use crate::jobs::{JobPhase, JobQueue, JobRecord};
        let root = std::env::temp_dir().join(format!("pt-overview-{}", uuid::Uuid::new_v4()));
        let file = root.join("jobs.db");
        let pool = db::init_pool(&file).await.unwrap();
        let ago = |minutes: i64| Some((Utc::now() - TimeDelta::minutes(minutes)).to_rfc3339());
        let mut job = JobRecord::new("D:/w/old.mxf", "ProfileA");
        (job.phase, job.state) = (JobPhase::Completed, JobPhase::Completed.as_v1_state());
        (job.started_at, job.finished_at) = (ago(90), ago(60));
        job.duration_ms = 3_600_000;
        db::insert_durable_job(&pool, &job).await.unwrap();
        sqlx::query("ALTER TABLE transcode_jobs DROP COLUMN work_started_at").execute(&pool).await.unwrap();
        assert!(db::insert_durable_job(&pool, &job).await.is_err(), "the column is gone");
        pool.close().await;

        let pool = db::init_pool(&file).await.unwrap();
        let old = db::load_all_durable_jobs(&pool).await.unwrap();
        assert_eq!(old.len(), 1);
        assert_eq!((&old[0].started_at, &old[0].work_started_at), (&job.started_at, &None));
        let jobs = JobQueue::new(tokio::sync::broadcast::channel(1).0, None);
        let v = work_out(&pool, &jobs, &Arc::default(), &Folders::default()).await.unwrap();
        let work: i64 = v["hours"].as_array().unwrap().iter().map(|h| h["work_ms"].as_i64().unwrap()).sum();
        assert!((work - 1_800_000).abs() < 1_000, "from its start: {work}");
        // And it can be written again.
        job.work_started_at = ago(80);
        db::insert_durable_job(&pool, &job).await.unwrap();
        assert_eq!(db::load_all_durable_jobs(&pool).await.unwrap()[0].work_started_at, job.work_started_at);
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A retry keeps `started_at`, and the day it lay there failed is no work.
    #[tokio::test]
    async fn waiting_is_no_work() {
        use crate::jobs::{JobPhase, JobRecord};
        let root = std::env::temp_dir().join(format!("pt-overview-{}", uuid::Uuid::new_v4()));
        let pool = db::init_pool(&root.join("jobs.db")).await.unwrap();
        let hour_ago = |h: i64| (Utc::now() - TimeDelta::hours(h)).to_rfc3339();
        let mut job = JobRecord::new("D:/w/a.mxf", "ProfileA");
        assert_eq!(job.work_started_at, None, "it waits");
        for phase in [JobPhase::Probing, JobPhase::Failed] {
            job.transition_to(phase, None).unwrap();
        }
        let first = job.started_at.clone();
        job.started_at = Some(hour_ago(20));
        job.work_started_at = Some(hour_ago(20));
        for phase in [JobPhase::Queued, JobPhase::Probing] {
            job.transition_to(phase, None).unwrap();
        }
        assert!(job.work_started_at >= first, "{job:?}");
        job.phase = JobPhase::Completed;
        job.state = JobPhase::Completed.as_v1_state();
        job.finished_at = Some((Utc::now() + TimeDelta::seconds(1)).to_rfc3339());
        job.duration_ms = 60_000;
        db::insert_durable_job(&pool, &job).await.unwrap();
        assert!(!serde_json::to_string(&job).unwrap().contains("work_started_at"), "the job JSON is as it was");

        let (events, _) = tokio::sync::broadcast::channel(1);
        let jobs = JobQueue::new(events, None);
        let v = work_out(&pool, &jobs, &Arc::default(), &Folders::default()).await.unwrap();
        let work: i64 = v["hours"].as_array().unwrap().iter().map(|h| h["work_ms"].as_i64().unwrap()).sum();
        assert!((0..10_000).contains(&work), "{work}");
        assert!(v["target"].is_null() && v["watch"].is_null() && v["fill"]["bytes"].is_null(), "{v}");
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }
}
