use crate::air_guard::{AirGuard, Slots};
use crate::bootstrap::{self, ToolPaths};
use crate::config::{self, AppConfig};
use crate::db;
use crate::ingest_start::{Deferred, Refusal};
use crate::jobs::JobQueue;
use parking_lot::Mutex;
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex as StdMutex};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub enum ServiceCmd {
    Stop,
}

/// A manual retry, with the job record it should reuse.
#[derive(Debug, Clone)]
pub struct RetryRequest {
    pub path: std::path::PathBuf,
    /// The existing job to adopt. `None` dispatches as a fresh ingest.
    pub job_id: Option<String>,
}

/// Where the processing loop is in its lifecycle (T2-5).
///
/// This replaced a bare `running: bool`. The boolean could not distinguish
/// "stopped" from "stopping", so a stop immediately followed by a start
/// happily spawned a second watcher thread while the first was still tearing
/// down its FFmpeg children — two watchers on one folder, two dispatchers on
/// one semaphore (F-17).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    Stopped,
    Starting,
    Running,
    Stopping,
}

impl ServiceState {
    /// The value reported over the API. Stable; clients may key on it.
    pub fn as_str(self) -> &'static str {
        match self {
            ServiceState::Stopped => "stopped",
            ServiceState::Starting => "starting",
            ServiceState::Running => "running",
            ServiceState::Stopping => "stopping",
        }
    }
}

/// The lifecycle state together with the run it belongs to.
///
/// `generation` is bumped on every start. Work dispatched under generation N
/// checks it before acquiring a semaphore permit, so a task that was queued
/// before a stop cannot wake up inside the *next* run and process a file the
/// new configuration never offered it.
#[derive(Debug, Clone, Copy)]
pub struct RunState {
    pub state: ServiceState,
    pub generation: u64,
    /// The wait for a folder that is going on, if one is. In here, under the
    /// same lock as `state`, so a stop and the start the wait is about to make
    /// cannot both win.
    wait: Option<u64>,
    last_wait: u64,
    /// Counts the stops. A start remembers the count it was asked at, so one
    /// that spent a minute looking for a folder knows it was called off.
    stops: u64,
}

impl Default for RunState {
    fn default() -> Self {
        Self {
            state: ServiceState::Stopped,
            generation: 0,
            wait: None,
            last_wait: 0,
            stops: 0,
        }
    }
}

/// Signals a worker thread's exit to whoever is reaping it.
///
/// A `std::thread::JoinHandle` cannot be joined with a timeout, and a stop must
/// not block the HTTP handler that asked for it. The worker flips this on the
/// way out; the reaper waits on it, bounded, and only then reports `Stopped`.
#[derive(Default)]
struct WorkerExit {
    done: StdMutex<bool>,
    cv: Condvar,
}

impl WorkerExit {
    fn finish(&self) {
        if let Ok(mut done) = self.done.lock() {
            *done = true;
        }
        self.cv.notify_all();
    }

    /// Returns true if the worker finished within `timeout`.
    fn wait(&self, timeout: std::time::Duration) -> bool {
        let Ok(done) = self.done.lock() else {
            return false;
        };
        match self.cv.wait_timeout_while(done, timeout, |d| !*d) {
            Ok((guard, _)) => *guard,
            Err(_) => false,
        }
    }
}

/// How long a stop waits for the processing thread before it says so out loud.
/// It keeps waiting afterwards — reporting `Stopped` while a watcher is still
/// alive is what would let a second one start alongside it.
const WORKER_JOIN_WARN_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// How many lines the in-memory log ring keeps for the UI.
const LOG_RING_CAPACITY: usize = 500;

/// One line of the UI log ring, with the cursor a viewer keys and polls on.
#[derive(Debug, Clone, serde::Serialize)]
pub struct LogLine {
    pub seq: u64,
    pub text: String,
}

/// The answer to `GET /api/logs?since=<seq>`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct LogPage {
    pub lines: Vec<LogLine>,
    /// The cursor to send next time.
    pub next: u64,
    /// The cursor had already fallen off the back of the ring, so lines were
    /// missed and the viewer should repaint rather than append.
    pub dropped: bool,
}

/// What kept the ingest from starting, so that only what fixes it takes the
/// message away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartBlock {
    /// `validate()` refused the settings. Accepted settings clear it.
    Settings,
    /// The watch or the target folder does not answer. The service keeps
    /// looking, so a start that works clears it, and so does a stop.
    Folder,
    /// FFmpeg is not there. A finished download clears it.
    Toolchain,
    /// Anything else, e.g. a target folder that belongs to another registry.
    /// Only a start that works clears it.
    Other,
}

/// Why a start gave up: a stop came first.
const CALLED_OFF: &str = "The start was called off by a stop";

/// What a caller of [`start_processing_loop`] adds to the start.
pub struct StartHooks<'a> {
    /// [`ServiceHandle::stops`] when the start was asked for.
    pub stops: u64,
    pub prepare: &'a dyn Fn() -> Result<(), String>,
}

#[derive(Clone)]
pub struct ServiceHandle {
    run_state: Arc<Mutex<RunState>>,
    /// The processing thread of the current generation, taken by whoever reaps it.
    worker: Arc<StdMutex<Option<std::thread::JoinHandle<()>>>>,
    /// Flipped by the worker on its way out; awaited by the reaper.
    worker_exit: Arc<Mutex<Arc<WorkerExit>>>,
    pub cmd_tx: Arc<Mutex<Option<mpsc::Sender<ServiceCmd>>>>,
    /// Optional channel for the API to inject manual retries into the processing loop.
    pub retry_tx: Arc<StdMutex<Option<mpsc::Sender<RetryRequest>>>>,
    /// Hash of the config the processing loop was started with (T2-12).
    /// `None` when it has never been started.
    started_config_hash: Arc<Mutex<Option<u64>>>,
    /// Why the ingest is not running although it was asked to. `None` once it
    /// runs, or once what stood in the way has been changed.
    start_error: Arc<Mutex<Option<(StartBlock, String)>>>,
    deferred: Arc<Mutex<Deferred>>,
    pub download_status: Arc<Mutex<Option<String>>>,
    pub log_lines: Arc<Mutex<std::collections::VecDeque<LogLine>>>,
    pub active_pids: ActivePids,
    pub slots: Slots,
    pub air_guard: AirGuard,
    pub previews: Arc<crate::previews::Progress>,
    pub films: crate::film::Films,
    pub notices: crate::notify::Notices,
    pub uploads: crate::upload::Uploads,
    /// Input folders that could not be reached at the last look.
    pub missing_folders: Arc<parking_lot::Mutex<std::collections::BTreeSet<String>>>,
}

impl ServiceHandle {
    pub fn new() -> Self {
        let slots = Slots::default();
        Self {
            air_guard: AirGuard::new(slots.clone(), Box::new(crate::child::limit_children)),
            slots,
            run_state: Arc::new(Mutex::new(RunState::default())),
            worker: Arc::new(StdMutex::new(None)),
            worker_exit: Arc::new(Mutex::new(Arc::new(WorkerExit::default()))),
            cmd_tx: Arc::new(Mutex::new(None)),
            retry_tx: Arc::new(StdMutex::new(None)),
            started_config_hash: Arc::new(Mutex::new(None)),
            start_error: Arc::new(Mutex::new(None)),
            deferred: Arc::new(Mutex::new(Deferred::default())),
            download_status: Arc::new(Mutex::new(None)),
            log_lines: Arc::new(Mutex::new(std::collections::VecDeque::with_capacity(
                LOG_RING_CAPACITY,
            ))),
            active_pids: Arc::new(StdMutex::new(HashMap::new())),
            previews: Arc::default(),
            films: Default::default(),
            notices: Default::default(),
            uploads: Default::default(),
            missing_folders: Default::default(),
        }
    }

    /// Log and keep why the ingest did not start. A start that lost to another
    /// one is not a failure, and leaves nothing behind.
    pub fn record_start_failure(&self, block: StartBlock, reason: &str) {
        if self.state() != ServiceState::Stopped {
            tracing::info!("Start skipped: {}", reason);
            return;
        }
        let text = format!("Ingest did not start: {reason}");
        // ERROR also puts it in the web UI's log panel.
        tracing::error!("{}", text);
        *self.start_error.lock() = Some((block, text));
    }

    /// Take the message away if it is of this kind.
    pub fn clear_start_error(&self, block: StartBlock) {
        let mut slot = self.start_error.lock();
        if slot.as_ref().is_some_and(|(b, _)| *b == block) {
            *slot = None;
        }
    }

    /// Never set while the ingest runs, whatever was refused before.
    pub fn start_error(&self) -> Option<String> {
        if self.is_running() {
            return None;
        }
        self.start_error.lock().as_ref().map(|(_, text)| text.clone())
    }

    /// What [`Self::start_error`] is about.
    pub(crate) fn start_block(&self) -> Option<StartBlock> {
        self.start_error.lock().as_ref().map(|(block, _)| *block)
    }

    /// The processing thread is gone although nobody stopped it.
    pub(crate) fn died(&self) -> bool {
        let rs = self.run_state.lock();
        rs.state == ServiceState::Running
            && self.worker.lock().is_ok_and(|w| w.as_ref().is_some_and(|w| w.is_finished()))
    }

    /// The ingest is off only because a folder does not answer, and the service
    /// is looking for it.
    pub fn is_waiting_for_folder(&self) -> bool {
        let looking = {
            let rs = self.run_state.lock();
            rs.state == ServiceState::Stopped && rs.wait.is_some()
        };
        looking
            && self
                .start_error
                .lock()
                .as_ref()
                .is_some_and(|(b, _)| *b == StartBlock::Folder)
    }

    pub(crate) fn deferred(&self) -> Deferred {
        *self.deferred.lock()
    }

    pub(crate) fn set_deferred(&self, deferred: Deferred) {
        *self.deferred.lock() = deferred;
    }

    /// How many stops there have been, for a start to compare with later.
    pub(crate) fn stops(&self) -> u64 {
        self.run_state.lock().stops
    }

    /// [`Self::record_start_failure`], unless a stop came after the start was
    /// asked for. Says whether it was recorded.
    pub(crate) fn record_unless_stopped(&self, stops: u64, block: StartBlock, why: &str) -> bool {
        let text = format!("Ingest did not start: {why}");
        {
            let rs = self.run_state.lock();
            if rs.stops != stops || rs.state != ServiceState::Stopped {
                return false;
            }
            // Under the lock, or it could land just after a stop cleared it.
            *self.start_error.lock() = Some((block, text.clone()));
        }
        tracing::error!("{}", text);
        true
    }

    /// Claim the wait. `None` when one is already going on, or when a stop came
    /// after the start was asked for.
    pub(crate) fn begin_wait(&self, stops: u64) -> Option<u64> {
        let mut rs = self.run_state.lock();
        if rs.wait.is_some() || rs.stops != stops {
            return None;
        }
        rs.last_wait += 1;
        rs.wait = Some(rs.last_wait);
        rs.wait
    }

    pub(crate) fn is_waiting(&self, token: u64) -> bool {
        self.run_state.lock().wait == Some(token)
    }

    pub(crate) fn end_wait(&self, token: u64) {
        let mut rs = self.run_state.lock();
        if rs.wait == Some(token) {
            rs.wait = None;
        }
    }

    /// Sleep for `delay` and say whether the wait still stands.
    pub(crate) fn wait_continues_after(&self, token: u64, delay: std::time::Duration) -> bool {
        const STEP: std::time::Duration = std::time::Duration::from_millis(500);
        let deadline = std::time::Instant::now() + delay;
        while self.is_waiting(token) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return true;
            }
            std::thread::sleep(left.min(STEP));
        }
        false
    }

    /// Submit a manual retry for an input file. Fails if the service is not running.
    ///
    /// `job_id` names the existing record to reuse. Passing it is what stops a
    /// retry from leaving the old job behind as a permanent ghost: the
    /// dispatcher adopts that record instead of creating a second one for the
    /// same file (F-13). `None` means "treat this as a fresh ingest".
    pub fn submit_retry(
        &self,
        path: std::path::PathBuf,
        job_id: Option<String>,
    ) -> Result<(), String> {
        if !self.is_running() {
            return Err("Service is not running".into());
        }
        let guard = self
            .retry_tx
            .lock()
            .map_err(|e| format!("retry channel lock: {}", e))?;
        match guard.as_ref() {
            Some(tx) => tx
                .try_send(RetryRequest { path, job_id })
                .map_err(|e| format!("retry queue full or closed: {}", e)),
            None => Err("retry channel not established".into()),
        }
    }

    pub fn add_log(&self, level: &str, msg: &str) {
        let ts = chrono::Local::now().format("%H:%M:%S").to_string();
        let mut logs = self.log_lines.lock();
        let seq = logs.back().map(|l| l.seq + 1).unwrap_or(0);
        logs.push_back(LogLine {
            seq,
            text: format!("{} [{}] {}", ts, level.to_uppercase(), msg),
        });
        // `Vec::remove(0)` shifted 500 elements per line; a deque drops the
        // oldest in O(1).
        while logs.len() > LOG_RING_CAPACITY {
            logs.pop_front();
        }
    }

    /// The whole ring, oldest first. Unchanged shape: `GET /api/logs` with no
    /// cursor still answers a bare array of strings.
    pub fn get_logs(&self) -> Vec<String> {
        self.log_lines
            .lock()
            .iter()
            .map(|l| l.text.clone())
            .collect()
    }

    /// Only the lines added after `since`, with the cursor to pass next time.
    ///
    /// The ring shifts, so a viewer that keyed rows by index repainted all 500
    /// nodes on every poll and could not tell "nothing new" from "everything
    /// moved by one". `dropped` says the cursor fell off the back of the ring
    /// and the caller should repaint from scratch.
    pub fn logs_since(&self, since: u64) -> LogPage {
        let logs = self.log_lines.lock();
        let oldest = logs.front().map(|l| l.seq);
        let dropped = match oldest {
            Some(oldest) => since < oldest,
            None => false,
        };
        let lines: Vec<LogLine> = logs
            .iter()
            .filter(|l| l.seq >= since)
            .cloned()
            .collect();
        let next = logs.back().map(|l| l.seq + 1).unwrap_or(since);
        LogPage {
            lines,
            next,
            dropped,
        }
    }

    /// True only in [`ServiceState::Running`].
    ///
    /// Deliberately false while `Starting` and `Stopping`: every caller of this
    /// is asking "may I hand work to the processing loop?", and in both of
    /// those states the answer is no.
    pub fn is_running(&self) -> bool {
        self.run_state.lock().state == ServiceState::Running
    }

    /// The full lifecycle state, for `/api/service/status` and diagnostics.
    pub fn state(&self) -> ServiceState {
        self.run_state.lock().state
    }

    /// Does the running processing loop predate the current configuration?
    ///
    /// `PUT /api/config` writes the file and updates the in-memory config, but
    /// the watcher, the concurrency semaphore and the CPU budget were all
    /// captured by value when the loop started (F-23). An operator who changed
    /// `max_concurrency` or the watch folder and saw the UI accept it had no
    /// way to learn that nothing had actually changed until the next restart.
    ///
    /// False when the service is not running: there is nothing to restart.
    pub fn restart_required(&self, current: &AppConfig) -> bool {
        if !self.is_running() {
            return false;
        }
        match *self.started_config_hash.lock() {
            Some(started) => started != runtime_config_hash(current),
            // Running, but started before this field existed or by a path that
            // did not record it. Claiming a restart is needed would nag; say no.
            None => false,
        }
    }

    /// The current run's generation. Bumped once per successful start.
    pub fn generation(&self) -> u64 {
        self.run_state.lock().generation
    }

    /// A run without a processing loop.
    #[cfg(test)]
    pub(crate) fn run_nothing(&self) -> u64 {
        let mut rs = self.run_state.lock();
        rs.generation += 1;
        rs.state = ServiceState::Running;
        rs.generation
    }

    /// A run whose processing loop ended by itself.
    #[cfg(test)]
    pub(crate) fn run_a_dead_loop(&self) {
        let ended = std::thread::spawn(|| {});
        while !ended.is_finished() {
            std::thread::yield_now();
        }
        *self.worker.lock().unwrap() = Some(ended);
        *self.worker_exit.lock() = Arc::default();
        self.worker_exit.lock().finish();
        self.run_nothing();
    }

    /// True when the service is still serving the run `generation` belongs to.
    /// Used by [`dispatch_one`] to drop work queued under a previous run.
    pub(crate) fn is_current_run(&self, generation: u64) -> bool {
        let rs = self.run_state.lock();
        rs.generation == generation && rs.state == ServiceState::Running
    }

    /// Claim the right to start. On success the state is `Starting` and the
    /// returned generation identifies this run.
    ///
    /// `stops` is the count of stops when the start was asked for; a stop since
    /// then has called it off.
    fn begin_start(&self, stops: u64) -> Result<u64, String> {
        let mut rs = self.run_state.lock();
        if rs.stops != stops {
            return Err(CALLED_OFF.into());
        }
        match rs.state {
            ServiceState::Running => Err("Service already running".into()),
            ServiceState::Starting => Err("Service is starting".into()),
            ServiceState::Stopping => Err("Service is stopping".into()),
            ServiceState::Stopped => {
                rs.generation += 1;
                rs.state = ServiceState::Starting;
                Ok(rs.generation)
            }
        }
    }

    /// Roll a failed `Starting` back, without disturbing a later run. A stop
    /// that came during it left the state at `Stopping` for this to finish.
    fn abandon_start(&self, generation: u64) {
        self.mark_stopped(generation);
    }

    /// Put the stop channel of this run in place, unless a stop has already
    /// come. In one step with the check: a stop finds either no channel and a
    /// start that will give up here, or the channel of this very run.
    fn install_channels(
        &self,
        generation: u64,
        cmd_tx: mpsc::Sender<ServiceCmd>,
        exit: Arc<WorkerExit>,
    ) -> bool {
        let rs = self.run_state.lock();
        if rs.generation != generation || rs.state != ServiceState::Starting {
            return false;
        }
        *self.cmd_tx.lock() = Some(cmd_tx);
        *self.worker_exit.lock() = exit;
        true
    }

    /// Publish the worker thread and move `Starting` to `Running`.
    ///
    /// Both under the same `run_state` lock, because a stop arriving between
    /// the two would otherwise find no worker to reap and report `Stopped`
    /// while the thread was still alive — the exact race this step exists to
    /// remove. When the stop wins, the handle comes back here instead and the
    /// caller reaps it.
    fn install_worker(
        &self,
        generation: u64,
        worker: std::thread::JoinHandle<()>,
    ) -> Option<std::thread::JoinHandle<()>> {
        let mut rs = self.run_state.lock();
        if rs.generation != generation || rs.state != ServiceState::Starting {
            return Some(worker);
        }
        if let Ok(mut slot) = self.worker.lock() {
            *slot = Some(worker);
        }
        rs.state = ServiceState::Running;
        rs.wait = None;
        None
    }

    /// Move to `Stopping` and take the worker to reap, in one step.
    /// `None` means there was nothing to stop.
    #[allow(clippy::type_complexity)]
    fn begin_stop(&self) -> Option<(u64, Option<std::thread::JoinHandle<()>>, Arc<WorkerExit>)> {
        let mut rs = self.run_state.lock();
        match rs.state {
            ServiceState::Stopped | ServiceState::Stopping => None,
            ServiceState::Starting | ServiceState::Running => {
                rs.state = ServiceState::Stopping;
                let worker = self.worker.lock().ok().and_then(|mut slot| slot.take());
                let exit = self.worker_exit.lock().clone();
                Some((rs.generation, worker, exit))
            }
        }
    }

    fn mark_stopped(&self, generation: u64) {
        let mut rs = self.run_state.lock();
        if rs.generation == generation {
            rs.state = ServiceState::Stopped;
        }
    }

    pub fn active_pids_count(&self) -> usize {
        self.active_pids.lock().map(|p| p.len()).unwrap_or(0)
    }

    /// Kill every running FFmpeg. Used on service stop, not on job cancel —
    /// see [`kill_ffmpeg_for_job`] for the per-job path.
    pub fn kill_active_ffmpeg(&self) {
        let pids: Vec<u32> = {
            match self.active_pids.lock() {
                Ok(mut map) => {
                    let snapshot = map.values().copied().collect();
                    map.clear();
                    snapshot
                }
                Err(e) => {
                    tracing::error!("active_pids lock poisoned: {}", e);
                    return;
                }
            }
        };

        for pid in pids {
            kill_process_tree(pid);
        }
    }
}

/// FFmpeg process ids keyed by the job that owns them.
///
/// This used to be a flat `Vec<u32>` shared by the whole service, so a cancel
/// on one job killed every concurrent encode (F-12).
pub type ActivePids = Arc<StdMutex<HashMap<String, u32>>>;

/// Kill the FFmpeg belonging to `job_id` and nothing else.
///
/// `killer` is injected so the selection logic is unit-testable without
/// spawning processes.
pub fn kill_ffmpeg_for_job(pids: &ActivePids, job_id: &str, mut killer: impl FnMut(u32)) -> bool {
    let pid = match pids.lock() {
        Ok(mut map) => map.remove(job_id),
        Err(e) => {
            tracing::error!("active_pids lock poisoned: {}", e);
            return false;
        }
    };
    match pid {
        Some(pid) => {
            killer(pid);
            true
        }
        None => false,
    }
}

pub fn kill_process_tree(pid: u32) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let pid_str = pid.to_string();
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid_str, "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .output();
    }
}

/// Hash of the configuration fields the processing loop captures at start.
///
/// Deliberately not the whole `AppConfig`: most of it is read per request or
/// per job and takes effect immediately, and hashing those would report a
/// restart as needed for a change that has already applied. These are the ones
/// the loop copies by value and then never re-reads.
pub fn runtime_config_hash(config: &AppConfig) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = fnv::FnvHasher::default();

    config.paths.watch_folder.hash(&mut h);
    config.paths.target_folder.hash(&mut h);
    config.input_folders.hash(&mut h);
    config.ingestion.max_concurrency.hash(&mut h);
    config.ingestion.settle_secs.hash(&mut h);
    config.ingestion.poll_secs.hash(&mut h);
    config.ingestion.stable_polls_min.hash(&mut h);
    config.ingestion.include_extensions.hash(&mut h);
    config.ingestion.exclude_extensions.hash(&mut h);
    config.ingestion.auto_retry_on_start.hash(&mut h);
    config.performance.hash(&mut h);
    config.encoding.cpu_cores.hash(&mut h);
    config.encoding.ffmpeg_threads.hash(&mut h);

    h.finish()
}

///
/// `hooks.prepare` runs once the start is ours alone and the target folder is
/// claimed, before anything reads the watch folder.
pub fn start_processing_loop(
    handle: &ServiceHandle,
    config: &AppConfig,
    job_queue: &JobQueue,
    tools: &ToolPaths,
    pool: Arc<SqlitePool>,
    registry_id: &str,
    hooks: StartHooks<'_>,
) -> Result<(), Refusal> {
    let other = |reason: String| Refusal::new(StartBlock::Other, reason);
    // Claims the state machine before anything else, so two concurrent
    // `POST /api/service/start` calls cannot both get past this point.
    let generation = handle.begin_start(hooks.stops).map_err(other)?;
    *handle.started_config_hash.lock() = Some(runtime_config_hash(config));

    // Refused outright: `create_dir_all("")` succeeds, and the claim would
    // then stamp the working directory.
    if config.paths.target_folder.trim().is_empty() {
        handle.abandon_start(generation);
        return Err(other("Target folder is not configured".to_string()));
    }

    // Creating the target folder used to be a side effect of
    // `AppConfig::validate()`, which meant an unauthenticated `PUT /api/config`
    // could create arbitrary directories (F-03). It belongs here, where the
    // operator has actually asked the service to run.
    if let Err(e) = std::fs::create_dir_all(&config.paths.target_folder) {
        handle.abandon_start(generation);
        return Err(Refusal::new(
            StartBlock::Folder,
            format!(
                "Cannot create target folder '{}': {}",
                config.paths.target_folder, e
            ),
        ));
    }

    // W-4. The T-3 ownership claim used to run only in `run_service`, against
    // the folder configured at process start. `PUT /api/config` with a new
    // `target_folder` followed by `POST /api/service/start` then published into
    // a folder nobody had claimed -- or one another registry already owns.
    // Every start comes through here, so this is where it is enforced.
    if let Err(e) = crate::media_root::claim(Path::new(&config.paths.target_folder), registry_id) {
        tracing::error!("{}", e);
        handle.abandon_start(generation);
        return Err(Refusal::from(e));
    }

    if let Err(e) = (hooks.prepare)() {
        handle.abandon_start(generation);
        return Err(other(e));
    }

    let (cmd_tx, cmd_rx) = mpsc::channel::<ServiceCmd>(1);

    // A fresh exit signal per run; the previous one has already been consumed
    // by the reaper that let this start happen.
    let exit = Arc::new(WorkerExit::default());
    let exit_for_reaper = exit.clone();
    if !handle.install_channels(generation, cmd_tx, exit.clone()) {
        handle.abandon_start(generation);
        return Err(other(CALLED_OFF.to_string()));
    }

    let target = PathBuf::from(&config.paths.target_folder);
    let tools = tools.clone();
    let jobs = job_queue.clone();
    let cfg = config.clone();
    let active_pids = handle.active_pids.clone();
    // Clone for the worker thread; the closure below captures this clone by move.
    let handle_for_thread = handle.clone();
    // The retry_tx cleanup slot is also held by this handle. Once handle_for_thread moves
    // into the closure, only the closure can clear it on stop.
    let cleanup_retry_tx = handle_for_thread.retry_tx.clone();

    *handle.start_error.lock() = None;
    handle.add_log("info", "Transcoding service started");

    let per_encode_threads = config
        .encoding
        .effective_threads_per_encode(config.ingestion.max_concurrency);
    let total_threads = config
        .encoding
        .effective_total_threads(config.ingestion.max_concurrency);
    handle.add_log(
        "info",
        &format!(
            "CPU budget: {} cores / max_concurrency={} -> {} threads/encode ({} total)",
            if config.encoding.cpu_cores > 0 {
                config.encoding.cpu_cores.to_string()
            } else {
                "auto".to_string()
            },
            config.ingestion.max_concurrency,
            per_encode_threads,
            total_threads,
        ),
    );

    let worker = std::thread::spawn(move || {
        // `Runtime::new().unwrap()` here was a panic on a worker thread with no
        // one to catch it: the service reported Running and then silently did
        // nothing forever (F-30). A runtime that will not build is a start
        // failure, reported as one.
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                if let Ok(mut slot) = cleanup_retry_tx.lock() {
                    *slot = None;
                }
                handle_for_thread.mark_stopped(generation);
                handle_for_thread.record_start_failure(
                    StartBlock::Other,
                    &format!("the processing runtime could not be built: {e}"),
                );
                exit.finish();
                return;
            }
        };

        rt.block_on(async move {
            let _ = std::fs::create_dir_all(&target);

            // Recovery sweep: purge DB rows whose source is still in the watch folder so the
            // watcher re-queues them; also purge rows whose source is gone. This is the
            // "auto-purge + retry on start" behaviour.
            let cfg = cfg.for_a_run();
            let roots = cfg.watch_roots();
            let folders = cfg.input_dirs();
            match db::recover_failed_assets(
                &pool,
                &folders,
                cfg.ingestion.auto_retry_on_start,
                |sha| crate::processor::qc_verdict_key(sha, &cfg),
            )
            .await
            {
                Ok(o) => {
                    if o.purged_for_retry > 0 || o.purged_dead > 0 || o.kept_dead > 0 {
                        handle_for_thread.add_log(
                            "info",
                            &format!(
                                "Recovery: purged {} retryable / {} dead, kept {} dead rows for inspection",
                                o.purged_for_retry, o.purged_dead, o.kept_dead
                            ),
                        );
                    }
                    // Said separately, and said whenever it is non-zero. An
                    // operator who leaves a file in the watch folder and sees
                    // nothing happen is owed the reason, or they will conclude
                    // the watcher is broken.
                    if o.kept_permanent > 0 {
                        handle_for_thread.add_log(
                            "info",
                            &format!(
                                "Recovery: {} asset(s) already failed permanently on this exact                                  media and these exact settings, so they were not queued again.                                  Replace the file, change the encoding or validation settings,                                  or delete the asset to have it re-examined.",
                                o.kept_permanent
                            ),
                        );
                    }
                }
                Err(e) => {
                    handle_for_thread.add_log("error", &format!("Recovery sweep DB error: {}", e));
                }
            }

            let orphan_cleaned = crate::processor::cleanup_orphan_staging_files(&target.join("videos"), 1800)
                + crate::subtitles::sweep(&target.join("sidecars"), 1800);
            if orphan_cleaned > 0 {
                handle_for_thread.add_log(
                    "info",
                    &format!("Startup sweep: removed {} orphaned staging temp file(s)", orphan_cleaned),
                );
            }

            let (file_tx, mut file_rx) = mpsc::channel::<PathBuf>(256);
            let (retry_tx, mut retry_rx) = mpsc::channel::<RetryRequest>(256);
            if let Ok(mut slot) = handle_for_thread.retry_tx.lock() {
                *slot = Some(retry_tx);
            }
            handle_for_thread
                .slots
                .set_max(cfg.performance.jobs_at_once(cfg.ingestion.max_concurrency));

            let excl_ext = cfg.ingestion.exclude_extensions.clone();
            let incl_ext = cfg.ingestion.include_extensions.clone();
            let settle_secs = cfg.ingestion.settle_secs;
            let poll_secs = cfg.ingestion.poll_secs;
            let stable_polls_min = cfg.ingestion.stable_polls_min;
            // Each on its own, so that one that does not answer holds up nobody.
            for root in roots {
                tokio::spawn(crate::watcher::watch_loop(
                    root, settle_secs, poll_secs, stable_polls_min,
                    incl_ext.clone(), excl_ext.clone(), file_tx.clone(),
                ));
            }
            drop(file_tx);
            let (c, jq) = (cfg.clone(), jobs.clone());
            tokio::spawn(watch_for_missing_folders(
                handle_for_thread.clone(), folders, std::time::Duration::from_secs(30),
                move |back| {
                    // What could not be known while it was away.
                    c.find_other_names();
                    jq.folder_is_there(back);
                    crate::ingest_start::fail_jobs_without_source(&jq, &c.input_dirs(), Some(back));
                },
            ));

            let gate = handle_for_thread.clone();

            let (previews, findings) =
                (cfg.performance.makes_previews(), cfg.performance.finds_black_silence_freeze());
            // In the light profile it waits, without a timer, to be asked for one.
            let on_request = cfg.performance.previews != config::Switch::Off;
            if on_request || findings {
                let worker = crate::previews::Worker {
                    handle: gate.clone(),
                    generation,
                    jobs: jobs.clone(),
                    pool: pool.clone(),
                    tools: tools.clone(),
                    light: cfg.performance.profile == config::PerformanceProfile::Light,
                    previews,
                    on_request,
                    findings,
                };
                tokio::spawn(worker.run());
            }

            let mut cmd_rx = cmd_rx;
            loop {
                tokio::select! {
                    Some(path) = file_rx.recv() => {
                        // A file the watcher offered may already have a pending
                        // record -- one recovered at startup, or one a retry
                        // re-queued. Adopt it rather than creating a duplicate.
                        let existing = jobs.find_pending_by_input_path(&path.to_string_lossy());
                        // Already waiting for a slot, with a task behind it: a
                        // second dispatch would process it twice.
                        if existing.as_ref().is_some_and(|j| has_a_task(j, &gate.slots, &jobs)) {
                            continue;
                        }
                        let existing = existing.map(|j| j.id);
                        dispatch_one(&tools, &cfg, &jobs, &target, &pool, &active_pids, path, existing, &gate, generation);
                    }
                    Some(retry) = retry_rx.recv() => {
                        handle_for_thread.add_log(
                            "info",
                            &format!("Manual retry submitted for {}", retry.path.display()),
                        );
                        dispatch_one(&tools, &cfg, &jobs, &target, &pool, &active_pids, retry.path, retry.job_id, &gate, generation);
                    }
                    cmd = cmd_rx.recv() => {
                        if let Some(ServiceCmd::Stop) = cmd {
                            break;
                        }
                    }
                }
            }
        });

        // Service stopped: clear retry channel so API retries fail fast until the service restarts.
        if let Ok(mut slot) = cleanup_retry_tx.lock() {
            *slot = None;
        }
        // The reaper, not the worker, publishes `Stopped` — see
        // `stop_processing`. Announcing it here would let a start race a
        // thread that has not yet unwound.
        exit.finish();
    });

    if let Some(orphan) = handle.install_worker(generation, worker) {
        // A stop landed between the spawn and here. The thread has already been
        // told to stop (`cmd_tx` was installed before the spawn), so all that is
        // left is to wait for it before anyone reports `Stopped`.
        spawn_reaper(handle.clone(), generation, orphan, exit_for_reaper);
    }

    Ok(())
}

/// Wait for a processing thread to unwind, then publish `Stopped`.
///
/// Runs on its own thread: a stop must not block the HTTP handler that asked
/// for it, and `JoinHandle` cannot be joined with a timeout.
fn spawn_reaper(
    handle: ServiceHandle,
    generation: u64,
    worker: std::thread::JoinHandle<()>,
    exit: Arc<WorkerExit>,
) {
    std::thread::spawn(move || {
        if !exit.wait(WORKER_JOIN_WARN_AFTER) {
            tracing::warn!(
                "Processing thread has not exited {}s after the stop request; still waiting",
                WORKER_JOIN_WARN_AFTER.as_secs()
            );
        }
        if worker.join().is_err() {
            tracing::error!("Processing thread panicked during shutdown");
        }
        handle.mark_stopped(generation);
        handle.add_log("info", "Service stopped");
    });
}

impl ServiceHandle {
    /// Whether CasparCG is known not to need the graphics card: Aether says so,
    /// and is still there. With `hardware_without_aether` also where none ever
    /// reported and no CasparCG runs.
    pub fn card_is_free(&self, encoding: &crate::config::EncodingConfig) -> Arc<dyn Fn() -> bool + Send + Sync> {
        self.card_is_free_beside(encoding, crate::card::no_casparcg(crate::card::casparcg_runs, std::time::Duration::from_secs(1)))
    }

    pub(crate) fn card_is_free_beside(
        &self,
        encoding: &crate::config::EncodingConfig,
        no_casparcg: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let guard = self.air_guard.clone();
        let without_aether = encoding.hardware_without_aether && !encoding.hardware_encoder.is_off();
        Arc::new(move || guard.aether_is_off_air() || (without_aether && guard.is_without_aether() && no_casparcg()))
    }
}

/// Whether a job that is alone may take every core. If Aether goes on air
/// meanwhile, the CPU share holds for the running encode too.
fn may_take_every_core(
    profile: config::PerformanceProfile,
    guard: &crate::air_guard::AirGuard,
) -> bool {
    match profile {
        config::PerformanceProfile::Light => false,
        config::PerformanceProfile::Normal => guard.aether_is_off_air(),
        config::PerformanceProfile::Full => guard.aether_is_not_known_on_air(),
    }
}

/// Whether a task takes care of this job already. A file that waited for its
/// first ingest is known by its record until the processor starts to probe,
/// which can be minutes after its slot came, with a long file to hash. A retried
/// or recovered one is known only while it waits.
fn has_a_task(job: &crate::jobs::JobRecord, slots: &Slots, jobs: &JobQueue) -> bool {
    job.waiting_for_slot || slots.waits(&job.id) || jobs.is_parked(&job.id)
}

/// Dispatches one input file through the concurrency semaphore into the processor.
/// The semaphore permit is acquired asynchronously and held inside the blocking task
/// until processing completes, strictly enforcing max_concurrency.
fn dispatch_one(
    tools: &bootstrap::ToolPaths,
    cfg: &config::AppConfig,
    jobs: &JobQueue,
    target: &std::path::Path,
    pool: &SqlitePool,
    active_pids: &ActivePids,
    path: std::path::PathBuf,
    // The existing job record to reuse, if this file already has one.
    existing_job_id: Option<String>,
    // The handle and the generation this dispatch belongs to. A task that was
    // queued behind a full semaphore before a stop must not wake up inside the
    // next run (T2-5).
    gate: &ServiceHandle,
    generation: u64,
) {
    // Has its place already: the watcher offered the file between the request
    // for a retry and here.
    if existing_job_id.as_deref().is_some_and(|id| gate.slots.waits(id) || jobs.is_parked(id)) {
        return;
    }
    let t = tools.clone();
    let c = cfg.clone();
    let jq = jobs.clone();
    let tg = target.to_path_buf();
    let p = pool.clone();
    let apids = active_pids.clone();
    let gate = gate.clone();
    let mut existing = existing_job_id.and_then(|id| jobs.get(&id));

    // Handoff #5. A fresh file only got a job record once its task held a
    // slot, so everything queued behind a running encode was invisible and
    // could not be cancelled. It is shown now, as soon as it has to wait; the
    // processor adopts the record like any other.
    let ready_permit = gate.slots.try_acquire();
    let mut forget_on_exit = None;
    if ready_permit.is_none() && existing.is_none() {
        let waiting = show_waiting(jobs, cfg, &path);
        existing = jobs.get(&waiting.id);
        forget_on_exit = Some(waiting);
    }

    // The queue knows a waiting job by its record, which every one of them has.
    // One that waited in an earlier run keeps the priority it had.
    let (job_id, priority) = existing
        .as_ref()
        .map(|j| (j.id.clone(), j.priority))
        .unwrap_or_default();
    // Here and not in the task, so that a second offer of the file sees it.
    let turn = ready_permit.is_none().then(|| gate.slots.acquire(&job_id, priority));
    // Cancelled a moment ago, before it had a place to be taken out of.
    if jobs.get(&job_id).is_some_and(|j| j.phase == crate::jobs::JobPhase::Cancelled) {
        gate.slots.forget(&job_id);
    }

    tokio::spawn(async move {
        // Dropped on every way out of this task, including the runtime
        // dropping it mid-wait at a stop: a record still only waiting then
        // goes, instead of sitting Queued until the process restarts.
        let mut _forget_on_exit = forget_on_exit;
        let (mut existing, mut job_id) = (existing, job_id);
        // Wait for an available concurrency slot without blocking the main event loop
        let mut permit = match turn {
            Some(turn) => turn.await,
            None => ready_permit,
        };

        // More threads than the settings give, only where no other job needs
        // them.
        let (alone_gate, card_gate) = (gate.clone(), gate.clone());
        let profile = c.performance.profile;
        let runner = crate::processor::RealTranscodeRunner {
            alone: Arc::new(move || {
                alone_gate.slots.quiet() && may_take_every_core(profile, &alone_gate.air_guard)
            }),
            card_is_free: card_gate.card_is_free(&c.encoding),
        };
        // PL-02. The processor used to have no idea the service was stopping:
        // a stop killed ffmpeg, the processor read that as a retryable
        // "ffmpeg exited with code 1", and relaunched an ffmpeg nobody would
        // ever kill -- which is also why a stop sat in `Stopping` for the
        // whole re-encode.
        let run_gate = gate.clone();
        let still_running: crate::processor::StillRunning =
            Arc::new(move || run_gate.is_current_run(generation));

        // Once, except for a file that another job is ingesting already.
        loop {
            let Some(held) = permit else {
                return;
            };

            // If the service stopped -- or stopped and started again -- while this
            // task waited for a permit, exit cleanly.
            if !gate.is_current_run(generation) {
                return;
            }
            let priority = jq.get(&job_id).map(|j| j.priority);
            jq.stops_waiting(&job_id);

            let (jobs, t, tg, path, c, p) = (jq.clone(), t.clone(), tg.clone(), path.clone(), c.clone(), p.clone());
            let (apids, runner, running) = (apids.clone(), runner.clone(), still_running.clone());
            let input = path.clone();
            let cfg = c.clone();
            let processed = tokio::task::spawn_blocking(move || {
                // Permit is moved here and kept alive for the full duration of processing
                let _held_permit = held;
                crate::processor::process_file_sync_with_runner(
                    &jobs, &t, &tg, &path, &c, &p, apids, existing, &runner, running,
                )
            })
            .await;
            let Ok(crate::processor::Processed::SameSourceRuns(source)) = processed else {
                return;
            };

            // Its slot is free again. The first may need it: a wait with it, and one
            // slot in all, would never end.
            if jq.get(&job_id).is_none() {
                let waiting = show_waiting(&jq, &cfg, &input);
                job_id = waiting.id.clone();
                _forget_on_exit = Some(waiting);
            }
            let wanted = priority.or_else(|| jq.get(&job_id).map(|j| j.priority)).unwrap_or_default();
            let parked = jq.park(&job_id, wanted);
            // Not when it was cancelled, nor when the file that is being ingested
            // is this one: a retry the watcher offered once more while it was
            // hashed has two tasks and one record.
            let waits =
                || jq.get(&job_id).is_some_and(|j| j.phase == crate::jobs::JobPhase::Queued && !j.cancel_requested);
            if !jq.source_is_free(source, || gate.is_current_run(generation) && waits()).await {
                return;
            }
            jq.show_waiting_for_slot(&job_id);
            let priority = jq.get(&job_id).map(|j| j.priority).unwrap_or_default();
            let turn = gate.slots.acquire(&job_id, priority);
            // Changed just before it was in the queue.
            if let Some(now) = jq.get(&job_id).map(|j| j.priority).filter(|now| *now != priority) {
                gate.slots.set_priority(&job_id, now);
            }
            drop(parked);
            if !waits() {
                gate.slots.forget(&job_id);
            }
            permit = turn.await;
            existing = jq.get(&job_id);
        }
    });
}

/// A record for a file that has none and has to wait.
fn show_waiting(jobs: &JobQueue, cfg: &config::AppConfig, path: &Path) -> ForgetWaiting {
    let mut job = crate::jobs::JobRecord::new(&path.to_string_lossy(), "pending");
    job.priority = cfg.rule_by_name(path).and_then(|r| r.priority).unwrap_or_default();
    let id = job.id.clone();
    jobs.push_waiting(job);
    ForgetWaiting { queue: jobs.clone(), id }
}

/// Keeps [`ServiceHandle::missing_folders`], and says when a folder goes away
/// or comes back. Ends with the runtime of its run.
/// `is_there` is told of each one that answers, the first time too: it may have
/// been away until a moment ago.
async fn watch_for_missing_folders(
    handle: ServiceHandle,
    folders: Vec<PathBuf>,
    every: std::time::Duration,
    is_there: impl Fn(&Path) + Clone + Send + 'static,
) {
    // What an earlier run found says nothing about these.
    handle.missing_folders.lock().clear();
    let looks = folders.into_iter().map(|folder| {
        let (handle, is_there) = (handle.clone(), is_there.clone());
        async move {
            let name = folder.to_string_lossy().into_owned();
            let mut was_there = None;
            loop {
                let f = folder.clone();
                let there = tokio::task::spawn_blocking(move || f.is_dir()).await.unwrap_or(false);
                if was_there != Some(there) {
                    if there {
                        handle.missing_folders.lock().remove(&name);
                        if was_there.is_some() {
                            handle.add_log("info", &format!("Input folder {name} is there again"));
                        }
                        let (is_there, f) = (is_there.clone(), folder.clone());
                        let _ = tokio::task::spawn_blocking(move || is_there(&f)).await;
                    } else {
                        handle.missing_folders.lock().insert(name.clone());
                        handle.add_log("warn", &format!("Input folder {name} cannot be reached"));
                    }
                    was_there = Some(there);
                }
                tokio::time::sleep(every).await;
            }
        }
    });
    let mut all: tokio::task::JoinSet<()> = looks.collect();
    all.join_next().await;
}

#[cfg(test)]
mod input_folder_tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn a_folder_that_is_away_is_named_until_it_is_back() {
        let dir = std::env::temp_dir().join(format!("pt-away-{}", uuid::Uuid::new_v4()));
        let (here, away) = (dir.join("here"), dir.join("away"));
        std::fs::create_dir_all(&here).unwrap();
        let handle = ServiceHandle::new();
        handle.missing_folders.lock().insert("from an earlier run".into());
        let folders = vec![here.clone(), away.clone()];
        let told = Arc::new(Mutex::new(Vec::new()));
        let t = told.clone();
        let is_there = move |dir: &Path| t.lock().push(dir.to_path_buf());
        let task = tokio::spawn(watch_for_missing_folders(handle.clone(), folders, Duration::from_millis(20), is_there));
        let becomes = |want: Vec<PathBuf>| {
            let handle = handle.clone();
            async move {
                let want: std::collections::BTreeSet<String> =
                    want.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                for _ in 0..500 {
                    if *handle.missing_folders.lock() == want {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                panic!("{:?} and not {want:?}", handle.missing_folders.lock());
            }
        };
        becomes(vec![away.clone()]).await;
        std::fs::create_dir(&away).unwrap();
        becomes(vec![]).await;
        std::fs::remove_dir(&here).unwrap();
        becomes(vec![here.clone()]).await;
        while told.lock().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(*told.lock(), [here, away], "at the start, and when it came back");
        task.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Takes a waiting-for-a-slot record off the queue when its dispatch task
/// ends without the processor having adopted it.
struct ForgetWaiting {
    queue: JobQueue,
    id: String,
}

impl Drop for ForgetWaiting {
    fn drop(&mut self) {
        self.queue.forget_waiting(&self.id);
    }
}

/// Ask the processing loop to stop, and reap it.
///
/// Returns immediately. The state goes to `Stopping` here and only reaches
/// `Stopped` once the worker thread has actually unwound, which is what stops a
/// restart from racing a teardown (F-17). Calling it while already stopped or
/// stopping is a no-op.
pub fn stop_processing(handle: &ServiceHandle) {
    // Also when nothing runs yet: a stop means "do not start by yourself".
    {
        let mut rs = handle.run_state.lock();
        rs.stops += 1;
        rs.wait = None;
        handle.clear_start_error(StartBlock::Folder);
    }
    let Some((generation, worker, exit)) = handle.begin_stop() else {
        return;
    };

    if let Some(ref tx) = *handle.cmd_tx.lock() {
        let _ = tx.try_send(ServiceCmd::Stop);
    }
    if let Ok(mut slot) = handle.retry_tx.lock() {
        *slot = None;
    }
    handle.kill_active_ffmpeg();
    handle.add_log("info", "Service stop requested");

    // Without a worker the start is still going on. It finds out by itself, at
    // `install_channels` or `install_worker`, and says `Stopped` when it has
    // unwound; before that a second start could overlap it.
    if let Some(worker) = worker {
        spawn_reaper(handle.clone(), generation, worker, exit);
    }
}

/// Block until the service reaches `Stopped`, up to `timeout`.
///
/// Used by the shutdown path and by tests; a plain `stop_processing` is
/// asynchronous by design so an HTTP handler is not held open by a teardown.
pub fn wait_until_stopped(handle: &ServiceHandle, timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if handle.state() == ServiceState::Stopped {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

pub fn trigger_download(handle: &ServiceHandle) -> bool {
    let mut status = handle.download_status.lock();
    if status.is_some() {
        return false;
    }
    *status = Some("downloading".to_string());
    drop(status);
    handle.add_log("info", "Starting FFmpeg download (pinned 9.0.2 essentials build)");

    let h = handle.clone();
    std::thread::spawn(move || {
        // A panic in here used to leave `download_status` stuck at
        // "downloading" forever, disabling the button until a process restart
        // (F-24). Always land on a terminal status.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            crate::bootstrap::download_ffmpeg,
        ));
        let status = match outcome {
            Ok(Ok(_)) => "ok".to_string(),
            Ok(Err(e)) => format!("error: {}", e),
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".to_string());
                tracing::error!("PANIC in FFmpeg download worker: {}", msg);
                format!("error: download worker panicked: {}", msg)
            }
        };
        *h.download_status.lock() = Some(status);
    });
    true
}

pub fn poll_download_status(handle: &ServiceHandle) -> Option<String> {
    let mut s = handle.download_status.lock();
    if let Some(ref msg) = *s {
        if msg == "ok" {
            *s = None;
            drop(s);
            handle.clear_start_error(StartBlock::Toolchain);
            let (_, status) = crate::bootstrap::audit_toolchain();
            let ver = status.ffmpeg_version.unwrap_or_default();
            handle.add_log("info", &format!("FFmpeg {} downloaded and ready", ver));
            return Some("ok".into());
        } else if msg.starts_with("error:") {
            let err = msg.clone();
            *s = None;
            drop(s);
            handle.add_log("error", &err);
            return Some(err);
        }
    }
    s.clone()
}

#[cfg(test)]
mod pid_tests {
    use super::*;

    fn map_with(entries: &[(&str, u32)]) -> ActivePids {
        let mut m = HashMap::new();
        for (k, v) in entries {
            m.insert((*k).to_string(), *v);
        }
        Arc::new(StdMutex::new(m))
    }

    #[test]
    fn cancel_kills_only_the_requesting_job() {
        let pids = map_with(&[("job-a", 1111), ("job-b", 2222), ("job-c", 3333)]);
        let killed = Arc::new(StdMutex::new(Vec::new()));

        let sink = killed.clone();
        let found = kill_ffmpeg_for_job(&pids, "job-a", move |pid| {
            sink.lock().unwrap().push(pid);
        });

        assert!(found);
        assert_eq!(*killed.lock().unwrap(), vec![1111]);

        // B and C keep running and stay registered.
        let remaining = pids.lock().unwrap();
        assert_eq!(remaining.len(), 2);
        assert_eq!(remaining.get("job-b"), Some(&2222));
        assert_eq!(remaining.get("job-c"), Some(&3333));
        assert!(remaining.get("job-a").is_none());
    }

    #[test]
    fn cancel_of_unregistered_job_kills_nothing() {
        let pids = map_with(&[("job-a", 1111)]);
        let killed = Arc::new(StdMutex::new(Vec::new()));

        let sink = killed.clone();
        let found = kill_ffmpeg_for_job(&pids, "job-z", move |pid| {
            sink.lock().unwrap().push(pid);
        });

        assert!(!found);
        assert!(killed.lock().unwrap().is_empty());
        assert_eq!(pids.lock().unwrap().len(), 1);
    }

    #[test]
    fn service_stop_still_clears_every_pid() {
        // The kill is a real one, so only of what this test has started: a number
        // that is made up can be the process of somebody else.
        let mut children = ["job-a", "job-b"].map(|job| (job, a_minute().spawn().unwrap()));
        let handle = ServiceHandle::new();
        for (job, child) in &children {
            handle.active_pids.lock().unwrap().insert(job.to_string(), child.id());
        }
        assert_eq!(handle.active_pids_count(), 2);
        let began = std::time::Instant::now();
        handle.kill_active_ffmpeg();
        assert_eq!(handle.active_pids_count(), 0);
        for (job, child) in &mut children {
            assert!(!child.wait().unwrap().success(), "{job} ended by itself");
        }
        assert!(began.elapsed().as_secs() < 30, "they were not killed");
    }

    /// Something that runs for a minute and does nothing.
    fn a_minute() -> std::process::Command {
        let (program, args): (_, &[&str]) =
            if cfg!(windows) { ("ping", &["-n", "60", "127.0.0.1"]) } else { ("sleep", &["60"]) };
        let mut command = std::process::Command::new(program);
        command.args(args).stdout(std::process::Stdio::null());
        command
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use std::time::Duration;

    /// The waiting jobs as the loop makes them, during a pause, where nothing
    /// runs: each under its own record, once, and gone when it is cancelled.
    #[tokio::test]
    async fn a_waiting_job_has_one_place_in_the_queue() {
        use crate::air_guard::Priority;
        let handle = ServiceHandle::new();
        handle.slots.set_max(2);
        handle.slots.pause(Some("now".into()));
        let generation = handle.begin_start(0).unwrap();
        handle.run_state.lock().state = ServiceState::Running;
        let jobs = JobQueue::new(tokio::sync::broadcast::channel(16).0, None);
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        let tools = bootstrap::ToolPaths { ffmpeg: "none".into(), ffprobe: "none".into() };
        let pids: ActivePids = Default::default();
        let mut cfg = config::AppConfig::default();
        cfg.input_folders.push(config::InputFolder {
            path: "D:/news".into(),
            priority: Some(Priority::High),
            ..Default::default()
        });
        let offer = |path: &str, id: Option<String>| {
            dispatch_one(
                &tools, &cfg, &jobs, "target".as_ref(), &pool, &pids,
                path.into(), id, &handle, generation,
            )
        };

        offer("new.mxf", None);
        let new = jobs.pending()[0].id.clone();
        // A retry, or one recovered at startup: its record was there before,
        // with the priority of an earlier run.
        let retried = crate::jobs::JobRecord::new("retried.mxf", "ProfileA");
        let id = retried.id.clone();
        jobs.push(retried);
        assert!(jobs.set_priority(&id, Priority::High));
        offer("retried.mxf", Some(id.clone()));
        assert_eq!(handle.slots.order(), [id.clone(), new.clone()]);
        offer("retried.mxf", Some(id.clone()));
        assert_eq!(handle.slots.order(), [id.clone(), new.clone()], "a retry of what waits already");
        // What the loop asks before it dispatches an offered file.
        let has_task = |id: &str| has_a_task(&jobs.get(id).unwrap(), &handle.slots, &jobs);
        assert!(has_task(&id) && has_task(&new));
        // The slot is there and the file is being hashed.
        handle.slots.forget(&new);
        assert!(has_task(&new), "not a second time while it is still Queued");

        // Its slot takes the priority away, so a later retry starts without.
        handle.slots.set_priority(&id, Priority::Now);
        for _ in 0..200 {
            if jobs.get(&id).is_some_and(|j| j.priority.is_normal()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(jobs.get(&id).unwrap().priority.is_normal());
        assert!(!has_task(&id), "a later offer is a new ingest");

        // A new file of a folder with a rule waits before the others.
        offer("D:/news/a.mxf", None);
        let of_the_rule = jobs.pending().into_iter().find(|j| j.input_path.ends_with("a.mxf")).unwrap();
        assert!(jobs.get(&of_the_rule.id).unwrap().priority == Priority::High);
        offer("D:/newsroom/b.mxf", None);
        let order = handle.slots.order();
        assert!(order.len() == 2 && order[0] == of_the_rule.id, "{order:?}");
        order.iter().for_each(|id| handle.slots.forget(id));

        // A cancel that came just before the dispatch.
        let gone = crate::jobs::JobRecord::new("gone.mxf", "ProfileA");
        let gone_id = gone.id.clone();
        jobs.push(gone);
        jobs.request_cancel(&gone_id).unwrap();
        offer("gone.mxf", Some(gone_id));
        assert!(handle.slots.order().is_empty());
    }

    /// A file whose twin is being ingested waits for the end of that, with one
    /// place, which can be cancelled and stopped, and without a slot: there may
    /// be only one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_twin_of_a_running_file_waits_without_a_slot() {
        use crate::air_guard::Priority;
        use crate::jobs::JobPhase;
        let root = std::env::temp_dir().join(format!("pt-twin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("watch")).unwrap();
        let pool = crate::db::init_pool(&root.join("jobs.db")).await.unwrap();
        let mut cfg = config::AppConfig::default();
        cfg.paths.watch_folder = root.join("watch").to_string_lossy().into_owned();
        cfg.paths.target_folder = root.join("target").to_string_lossy().into_owned();
        let tools = bootstrap::ToolPaths { ffmpeg: "none".into(), ffprobe: "none".into() };
        let (target, pids): (PathBuf, ActivePids) = (root.join("target"), Default::default());
        let file = |name: &str| {
            let path = root.join("watch").join(name);
            std::fs::write(&path, vec![7u8; 4096]).unwrap();
            path
        };
        let handle = ServiceHandle::new();
        handle.slots.set_max(1);
        let generation = handle.begin_start(0).unwrap();
        handle.run_state.lock().state = ServiceState::Running;
        let jobs = JobQueue::new(tokio::sync::broadcast::channel(64).0, None);
        let offer = |path: &Path, id: Option<String>| {
            dispatch_one(&tools, &cfg, &jobs, &target, &pool, &pids, path.into(), id, &handle, generation)
        };
        let until = async |what: &str, is: &dyn Fn() -> bool| {
            for _ in 0..800 {
                if is() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("{what}: {:?}", jobs.all());
        };
        let of = |path: &Path| jobs.all().into_iter().find(|j| j.input_path == path.to_string_lossy());
        let parked = |path: &Path| of(path).is_some_and(|j| jobs.is_parked(&j.id));

        // The first one, at work.
        let first = file("a.mxf");
        let source = crate::fingerprint::compute_sampled_fingerprint(&first).unwrap();
        let at_work = jobs.claim_source(source).unwrap();
        assert!(jobs.claim_source(source).is_none());

        // One nobody has seen, and a retry, which has its record.
        let (new, old) = (file("b.mxf"), file("c.mxf"));
        offer(&new, None);
        until("the new one waits", &|| parked(&new)).await;
        let record = crate::jobs::JobRecord::new(&old.to_string_lossy(), "ProfileA");
        let old_id = record.id.clone();
        jobs.push(record);
        offer(&old, Some(old_id.clone()));
        until("the retry waits", &|| parked(&old)).await;
        assert!(handle.slots.idle() && handle.slots.try_acquire().is_some(), "neither holds the only slot");
        let shown = of(&new).unwrap();
        assert_eq!((shown.phase, shown.current_stage.as_str()), (JobPhase::Queued, "Waiting: the same file is being ingested"));
        // Not a second time, whoever asks.
        assert!([&new, &old].iter().all(|p| has_a_task(&of(p).unwrap(), &handle.slots, &jobs)));
        offer(&old, Some(old_id.clone()));
        assert!(jobs.set_priority(&shown.id, Priority::High));

        // Both go on when the first ends, by their priority, and one by one:
        // each is the twin of the other.
        handle.slots.pause(Some("now".into()));
        drop(at_work);
        until("they wait for a slot", &|| handle.slots.order().len() == 2).await;
        assert_eq!(handle.slots.order(), [shown.id.clone(), old_id.clone()]);
        assert_eq!(of(&new).unwrap().current_stage, "Waiting for a free slot");
        assert!(!parked(&new) && !parked(&old));
        handle.slots.pause(None);
        until("they end", &|| jobs.pending().is_empty() && jobs.all().iter().all(|j| j.phase.is_terminal())).await;
        assert_eq!(jobs.all().len(), 2);
        until("nothing is held", &|| handle.slots.idle()).await;
        let at_work = jobs.claim_source(source).expect("the claims are gone too");

        // The file at work is this very job, which the watcher offered again.
        let same = file("same.mxf");
        let mut record = crate::jobs::JobRecord::new(&same.to_string_lossy(), "ProfileA");
        record.transition_to(JobPhase::Probing, None).unwrap();
        let (same_id, as_it_was) = (record.id.clone(), record.clone());
        jobs.push(record);
        offer(&same, Some(same_id.clone()));
        until("it has let go", &|| handle.slots.idle() && !jobs.is_parked(&same_id)).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let now = jobs.get(&same_id).unwrap();
        assert_eq!((now.phase, &now.current_stage, now.error), (JobPhase::Probing, &as_it_was.current_stage, None));

        // Cancelled while it waits: it never starts.
        let unwanted = file("d.mxf");
        offer(&unwanted, None);
        until("it waits", &|| parked(&unwanted)).await;
        jobs.request_cancel(&of(&unwanted).unwrap().id).unwrap();
        until("it is let go", &|| !parked(&unwanted)).await;
        assert_eq!(of(&unwanted).unwrap().phase, JobPhase::Cancelled);

        // Stopped while it waits: it leaves nothing, so the next start offers it.
        let later = file("e.mxf");
        offer(&later, None);
        until("it waits", &|| parked(&later)).await;
        handle.run_state.lock().generation += 1;
        until("it is gone", &|| of(&later).is_none()).await;
        drop(at_work);
        assert!(handle.slots.idle() && handle.slots.order().is_empty());
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A file whose processing thread panics before it shows a phase -- while it
    /// is hashed, say -- must not stay in the queue as waiting: every later offer
    /// of it would then be refused until a restart.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_file_is_taken_again_after_a_panic_while_it_is_still_queued() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        let root = std::env::temp_dir().join(format!("pt-panic-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("watch")).unwrap();
        let input = root.join("watch").join("new.mxf");
        std::fs::write(&input, vec![7u8; 4096]).unwrap();
        let db = root.join("jobs.db");
        crate::db::init_pool(&db).await.unwrap().close().await;

        // The first thing the processor asks the registry panics.
        static ARMED: AtomicBool = AtomicBool::new(true);
        static PANICS: AtomicUsize = AtomicUsize::new(0);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .before_acquire(|_, _| {
                Box::pin(async {
                    if ARMED.load(SeqCst) {
                        PANICS.fetch_add(1, SeqCst);
                        panic!("made up by the test");
                    }
                    Ok(true)
                })
            })
            .connect(&format!("sqlite:{}", db.display()))
            .await
            .unwrap();

        let handle = ServiceHandle::new();
        handle.slots.set_max(1);
        handle.slots.pause(Some("now".into()));
        let generation = handle.begin_start(0).unwrap();
        handle.run_state.lock().state = ServiceState::Running;
        let jobs = JobQueue::new(tokio::sync::broadcast::channel(16).0, None);
        let tools = bootstrap::ToolPaths { ffmpeg: "none".into(), ffprobe: "none".into() };
        let pids: ActivePids = Default::default();
        let mut cfg = config::AppConfig::default();
        cfg.paths.watch_folder = root.join("watch").to_string_lossy().into_owned();
        cfg.paths.target_folder = root.join("target").to_string_lossy().into_owned();
        let target = root.join("target");
        let offer = || {
            dispatch_one(
                &tools, &cfg, &jobs, &target, &pool, &pids, input.clone(), None, &handle, generation,
            )
        };
        let pending = || jobs.find_pending_by_input_path(&input.to_string_lossy());

        offer();
        let id = pending().expect("it waits").id;
        assert!(has_a_task(&jobs.get(&id).unwrap(), &handle.slots, &jobs));
        // Its turn, also during the pause.
        handle.slots.set_priority(&id, crate::air_guard::Priority::Now);
        for _ in 0..500 {
            if jobs.get(&id).is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(PANICS.load(SeqCst), 1, "the panic came where the test wants it");
        assert!(pending().is_none(), "nothing left that refuses the next offer");

        ARMED.store(false, SeqCst);
        offer();
        assert_ne!(pending().expect("taken again").id, id);
        drop(handle);
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn who_may_take_every_core() {
        use config::PerformanceProfile::{Full, Light, Normal};
        // Not the guard of a handle: that one limits the whole test process.
        let guard = &AirGuard::new(Slots::default(), Box::new(|_| Ok(())));
        let may = || [Light, Normal, Full].map(|p| may_take_every_core(p, guard));
        assert_eq!(may(), [false, false, true], "an Aether that does not report");
        let say = |on_air| guard.hint(crate::air_guard::HostHint { on_air, headroom: None }, true);
        say(false);
        assert_eq!(may(), [false, true, true]);
        say(true);
        assert_eq!(may(), [false; 3]);
    }

    #[test]
    fn only_what_fixes_a_start_error_takes_it_away() {
        let handle = ServiceHandle::new();
        let finish_download = || {
            *handle.download_status.lock() = Some("ok".into());
            poll_download_status(&handle);
        };

        handle.record_start_failure(StartBlock::Settings, "target_folder is refused");
        finish_download();
        let text = handle.start_error().expect("FFmpeg does not fix a folder");
        assert!(text.contains("target_folder"), "{text}");
        handle.clear_start_error(StartBlock::Settings);
        assert_eq!(handle.start_error(), None);

        handle.record_start_failure(StartBlock::Toolchain, "FFmpeg not found");
        handle.clear_start_error(StartBlock::Settings);
        assert!(handle.start_error().is_some(), "settings do not bring FFmpeg");
        finish_download();
        assert_eq!(handle.start_error(), None);
    }

    /// Start pressed while the service is still coming up: auto-start loses the
    /// race, and must not leave a message for after the next stop.
    #[test]
    fn a_start_that_lost_to_another_is_not_an_error() {
        let handle = ServiceHandle::new();
        let generation = handle.begin_start(handle.stops()).unwrap();
        let refused = handle.begin_start(handle.stops()).unwrap_err();
        handle.record_start_failure(StartBlock::Other, &refused);
        handle.abandon_start(generation);
        assert_eq!(handle.start_error(), None);
    }

    /// SB-03 / UX-05: the ring is a deque with a monotonic cursor, so a viewer
    /// can append what is new instead of repainting 500 rows, and can tell
    /// that it fell behind.
    #[test]
    fn the_log_ring_drops_from_the_front_and_hands_out_a_usable_cursor() {
        let handle = ServiceHandle::new();

        for i in 0..5 {
            handle.add_log("info", &format!("line {}", i));
        }

        // No cursor: the whole ring, as a bare array of strings, as before.
        let all = handle.get_logs();
        assert_eq!(all.len(), 5);
        assert!(all[0].contains("[INFO] line 0"));

        let page = handle.logs_since(0);
        assert_eq!(page.lines.len(), 5);
        assert_eq!(page.lines[0].seq, 0);
        assert_eq!(page.next, 5);
        assert!(!page.dropped);

        // Nothing new since the cursor.
        let page = handle.logs_since(page.next);
        assert!(page.lines.is_empty());
        assert_eq!(page.next, 5);
        assert!(!page.dropped);

        handle.add_log("warn", "line 5");
        let page = handle.logs_since(5);
        assert_eq!(page.lines.len(), 1);
        assert!(page.lines[0].text.contains("[WARN] line 5"));
        assert_eq!(page.next, 6);

        // Overflow the ring: the cap holds, the oldest lines go, and a stale
        // cursor is reported as dropped rather than silently returning a gap.
        for i in 6..700 {
            handle.add_log("info", &format!("line {}", i));
        }
        assert_eq!(handle.get_logs().len(), 500);
        let stale = handle.logs_since(0);
        assert!(stale.dropped, "a cursor off the back of the ring is dropped");
        assert_eq!(stale.lines.len(), 500);
        assert_eq!(stale.next, 700);

        let fresh = handle.logs_since(699);
        assert!(!fresh.dropped);
        assert_eq!(fresh.lines.len(), 1);
        assert!(fresh.lines[0].text.contains("line 699"));
    }

    /// Stand-in for `start_processing_loop`'s bookkeeping, without the Tokio
    /// runtime, database pool and FFmpeg toolchain a real start needs. The
    /// worker is a thread that parks until told to finish, which is exactly the
    /// shape of the real one: a loop that exits on `ServiceCmd::Stop`.
    fn fake_start(handle: &ServiceHandle) -> (u64, Arc<WorkerExit>, Arc<StdMutex<bool>>) {
        let generation = handle.begin_start(handle.stops()).expect("start must be allowed");
        let exit = Arc::new(WorkerExit::default());
        *handle.worker_exit.lock() = exit.clone();

        let (cmd_tx, mut cmd_rx) = mpsc::channel::<ServiceCmd>(1);
        *handle.cmd_tx.lock() = Some(cmd_tx);

        let release = Arc::new(StdMutex::new(false));
        let release_for_thread = release.clone();
        let exit_for_thread = exit.clone();
        let worker = std::thread::spawn(move || {
            // Drain the stop command so the channel behaves like the real loop.
            while cmd_rx.try_recv().is_err() && !*release_for_thread.lock().unwrap() {
                std::thread::sleep(Duration::from_millis(5));
            }
            while !*release_for_thread.lock().unwrap() {
                std::thread::sleep(Duration::from_millis(5));
            }
            exit_for_thread.finish();
        });

        assert!(
            handle.install_worker(generation, worker).is_none(),
            "nothing has asked for a stop, so the handle must be accepted"
        );
        (generation, exit, release)
    }

    #[test]
    fn a_start_while_running_is_refused() {
        let handle = ServiceHandle::new();
        let (_gen, _exit, release) = fake_start(&handle);
        assert_eq!(handle.state(), ServiceState::Running);

        assert_eq!(
            handle.begin_start(handle.stops()).unwrap_err(),
            "Service already running".to_string()
        );

        *release.lock().unwrap() = true;
        stop_processing(&handle);
        assert!(wait_until_stopped(&handle, Duration::from_secs(5)));
    }

    #[test]
    fn a_start_immediately_after_a_stop_is_refused_until_the_worker_exits() {
        let handle = ServiceHandle::new();
        let (_gen, _exit, release) = fake_start(&handle);

        // The worker is still parked, so the stop cannot complete yet.
        stop_processing(&handle);
        assert_eq!(handle.state(), ServiceState::Stopping);
        assert_eq!(
            handle.begin_start(handle.stops()).unwrap_err(),
            "Service is stopping".to_string()
        );

        // Let the worker unwind; the reaper then publishes Stopped.
        *release.lock().unwrap() = true;
        assert!(
            wait_until_stopped(&handle, Duration::from_secs(5)),
            "the reaper must report Stopped once the worker thread has exited"
        );

        // And only now may the service start again.
        let next = handle.begin_start(handle.stops()).expect("start must succeed once stopped");
        assert_eq!(next, 2, "each start gets its own generation");
        handle.abandon_start(next);
    }

    #[test]
    fn a_repeated_stop_is_a_no_op() {
        let handle = ServiceHandle::new();
        let (_gen, _exit, release) = fake_start(&handle);

        stop_processing(&handle);
        // A second stop must not spawn a second reaper for a worker handle that
        // has already been taken, nor reset the generation.
        stop_processing(&handle);
        assert_eq!(handle.state(), ServiceState::Stopping);

        *release.lock().unwrap() = true;
        assert!(wait_until_stopped(&handle, Duration::from_secs(5)));
        assert_eq!(handle.generation(), 1);
    }

    #[test]
    fn a_stop_from_stopped_does_nothing() {
        let handle = ServiceHandle::new();
        assert_eq!(handle.state(), ServiceState::Stopped);
        stop_processing(&handle);
        assert_eq!(handle.state(), ServiceState::Stopped);
    }

    #[test]
    fn work_queued_under_an_old_generation_is_dropped() {
        let handle = ServiceHandle::new();
        let (first, _exit, release) = fake_start(&handle);
        assert!(handle.is_current_run(first));

        *release.lock().unwrap() = true;
        stop_processing(&handle);
        assert!(wait_until_stopped(&handle, Duration::from_secs(5)));

        // A second run. A task that was waiting for a semaphore permit under
        // the first one must not process a file inside this one.
        let (second, _exit2, release2) = fake_start(&handle);
        assert!(handle.is_current_run(second));
        assert!(
            !handle.is_current_run(first),
            "a dispatch from the previous run must not survive a restart"
        );

        *release2.lock().unwrap() = true;
        stop_processing(&handle);
        assert!(wait_until_stopped(&handle, Duration::from_secs(5)));
    }

    #[test]
    fn a_retry_is_refused_unless_the_service_is_running() {
        let handle = ServiceHandle::new();
        assert_eq!(
            handle
                .submit_retry(PathBuf::from("x.mxf"), None)
                .unwrap_err(),
            "Service is not running".to_string()
        );

        let (_gen, _exit, release) = fake_start(&handle);
        // Running, but `start_processing_loop` is what installs the retry
        // channel, so the fake start has none: the failure moves on from
        // "not running" to "no channel", which is the distinction that matters.
        assert_eq!(
            handle
                .submit_retry(PathBuf::from("x.mxf"), None)
                .unwrap_err(),
            "retry channel not established".to_string()
        );

        *release.lock().unwrap() = true;
        stop_processing(&handle);
        assert!(wait_until_stopped(&handle, Duration::from_secs(5)));
    }

    fn no_hooks() -> StartHooks<'static> {
        StartHooks {
            stops: 0,
            prepare: &|| Ok(()),
        }
    }

    /// A stop in the middle of a start: the start gives up, `Stopped` is not
    /// said before it has, and no loop is left behind for nobody to stop.
    #[tokio::test]
    async fn a_stop_during_a_start_wins_and_leaves_no_loop() {
        let root = std::env::temp_dir().join(format!("pt_test_midstart_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("watch")).unwrap();
        let pool = Arc::new(crate::db::init_pool(&root.join("test.db")).await.unwrap());
        let (tx, _rx) = tokio::sync::broadcast::channel(16);
        let jobs = JobQueue::new_in_memory(tx);
        let tools = ToolPaths {
            ffmpeg: PathBuf::from("ffmpeg"),
            ffprobe: PathBuf::from("ffprobe"),
        };
        let mut cfg = AppConfig::default();
        cfg.paths.watch_folder = root.join("watch").to_string_lossy().to_string();
        cfg.paths.target_folder = root.join("target").to_string_lossy().to_string();

        let handle = ServiceHandle::new();
        let stop_in_the_middle = || {
            stop_processing(&handle);
            assert_eq!(handle.state(), ServiceState::Stopping, "the start is still at it");
            assert_eq!(
                handle.begin_start(handle.stops()).unwrap_err(),
                "Service is stopping",
                "a second start waits for the first to give up"
            );
            Ok(())
        };
        let hooks = StartHooks {
            stops: handle.stops(),
            prepare: &stop_in_the_middle,
        };
        let err = start_processing_loop(&handle, &cfg, &jobs, &tools, pool.clone(), "ours", hooks)
            .unwrap_err();
        assert_eq!(err.reason, CALLED_OFF);
        assert_eq!(handle.state(), ServiceState::Stopped);
        assert!(handle.cmd_tx.lock().is_none() && handle.worker.lock().unwrap().is_none());

        // The next start is an ordinary one, and its stop reaches it.
        let hooks = StartHooks {
            stops: handle.stops(),
            prepare: &|| Ok(()),
        };
        start_processing_loop(&handle, &cfg, &jobs, &tools, pool.clone(), "ours", hooks).unwrap();
        assert_eq!(handle.state(), ServiceState::Running);
        stop_processing(&handle);
        assert!(wait_until_stopped(&handle, Duration::from_secs(20)));
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A start that was asked for before a stop, and only now gets its turn.
    #[test]
    fn a_stop_calls_off_the_starts_asked_for_before_it() {
        let handle = ServiceHandle::new();
        let asked = handle.stops();
        stop_processing(&handle);
        assert_eq!(handle.begin_start(asked).unwrap_err(), CALLED_OFF);
        assert_eq!(handle.begin_wait(asked), None, "nor does it start waiting");
        assert!(!handle.record_unless_stopped(asked, StartBlock::Folder, "x"));
        assert_eq!(handle.start_error(), None);
        assert!(handle.begin_wait(handle.stops()).is_some());
    }

    /// W-4. `PUT /api/config` can point the service at a new `target_folder`
    /// while it is stopped; the next start must claim that folder, and refuse
    /// one another registry owns, exactly as `run_service` does at boot.
    #[tokio::test]
    async fn a_start_refuses_a_target_folder_owned_by_another_registry() {
        let root = std::env::temp_dir().join(format!("pt_test_w4_{}", uuid::Uuid::new_v4()));
        let watch = root.join("watch");
        let target = root.join("target");
        std::fs::create_dir_all(&watch).unwrap();
        crate::media_root::claim(&target, "someone-else").unwrap();
        let marker = target.join(crate::media_root::MARKER_FILE_NAME);
        let before = std::fs::read_to_string(&marker).unwrap();

        let pool = Arc::new(crate::db::init_pool(&root.join("test.db")).await.unwrap());
        let (tx, _rx) = tokio::sync::broadcast::channel(16);
        let jobs = JobQueue::new_in_memory(tx);
        let tools = ToolPaths {
            ffmpeg: PathBuf::from("ffmpeg"),
            ffprobe: PathBuf::from("ffprobe"),
        };
        let mut cfg = AppConfig::default();
        cfg.paths.watch_folder = watch.to_string_lossy().to_string();
        cfg.paths.target_folder = target.to_string_lossy().to_string();

        let handle = ServiceHandle::new();
        let hooks = StartHooks {
            stops: 0,
            prepare: &|| panic!("rows are rewritten only for a folder that is ours"),
        };
        let err = start_processing_loop(&handle, &cfg, &jobs, &tools, pool.clone(), "ours", hooks)
            .unwrap_err();
        assert!(err.reason.contains("already owned"), "{err:?}");
        assert_eq!(handle.state(), ServiceState::Stopped, "a refused start leaves nothing running");
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            before,
            "the other registry's claim is untouched"
        );

        // No target at all is refused too, rather than claiming the cwd.
        cfg.paths.target_folder = String::new();
        let err = start_processing_loop(&handle, &cfg, &jobs, &tools, pool, "ours", no_hooks()).unwrap_err();
        assert!(err.reason.contains("not configured"), "{err:?}");
        assert_eq!(handle.state(), ServiceState::Stopped);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_reported_state_string_is_stable() {
        assert_eq!(ServiceState::Stopped.as_str(), "stopped");
        assert_eq!(ServiceState::Starting.as_str(), "starting");
        assert_eq!(ServiceState::Running.as_str(), "running");
        assert_eq!(ServiceState::Stopping.as_str(), "stopping");
    }
}
