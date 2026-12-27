//! Starting the ingest, and waiting for the folders it needs.
//!
//! After a power cut the playout PC is up before the NAS. The watch folder is
//! then "missing" for a minute or two, and a start that gives up at that moment
//! leaves the station without ingest until somebody notices. So a folder that
//! does not answer is not a refusal: the service says what it is waiting for,
//! keeps looking, and starts by itself.
//!
//! The start with the service, `POST /service/start` and the wait all go
//! through [`IngestStarter::try_start`], so none of them can check less than
//! the others.
//!
//! Everything here blocks (SMB, process spawns): call it from a thread or from
//! `spawn_blocking`.

use crate::config::AppConfig;
use crate::jobs::{JobPhase, JobQueue};
use crate::media_root::{self, ClaimError};
use crate::service_handle::{self, ServiceHandle, StartBlock, StartHooks};
use crate::{bootstrap, db, identity, processor};
use parking_lot::Mutex;
use sqlx::SqlitePool;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How soon the folders are looked at again, growing up to [`WAIT_MAX`].
const WAIT_FIRST: Duration = Duration::from_secs(5);
const WAIT_MAX: Duration = Duration::from_secs(30);

/// How long the service start waits for the folders before it carries on
/// without them. An SMB server that is off holds a single call for 20 s and
/// more, and the API must not be missing for that long.
const PROBE_LIMIT: Duration = Duration::from_secs(10);

/// Why a start did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub block: StartBlock,
    pub reason: String,
}

impl From<ClaimError> for Refusal {
    fn from(e: ClaimError) -> Self {
        let block = match e {
            ClaimError::Unreachable { .. } => StartBlock::Folder,
            ClaimError::Conflict { .. } | ClaimError::Io { .. } => StartBlock::Other,
        };
        Self::new(block, e.to_string())
    }
}

impl Refusal {
    pub fn new(block: StartBlock, reason: impl Into<String>) -> Self {
        Self {
            block,
            reason: reason.into(),
        }
    }
}

/// Startup work that was left for later because its folder did not answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Deferred {
    /// Row migrations and backfills, which wait for the target folder's claim.
    pub target: bool,
    /// Failing the recovered jobs whose source is gone. In a folder that is
    /// away, every source looks gone.
    pub watch: bool,
}

/// What the folders looked like when the service started.
pub struct StartupFolders {
    /// The input folders that did not answer in time.
    pub away: Vec<PathBuf>,
    /// `None`: the target folder did not answer in time.
    pub target: Option<Result<media_root::RegistryMarker, ClaimError>>,
}

/// Look at the folders, each on its own thread so that one that hangs hides
/// nothing about the others.
///
/// Plain threads and not `spawn_blocking`: a Tokio runtime waits for its
/// blocking tasks when it goes away, and a stop would then wait for the network.
pub async fn look_at_folders(config: &AppConfig, registry_id: &str) -> StartupFolders {
    let (target_tx, target_rx) = tokio::sync::oneshot::channel();
    let target = PathBuf::from(config.paths.target_folder.trim());
    let id = registry_id.to_string();
    let inputs = config.input_dirs().into_iter().map(|dir| {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let d = dir.clone();
        std::thread::spawn(move || {
            let _ = tx.send(d.is_dir());
        });
        (dir, rx)
    });
    let inputs: Vec<_> = inputs.collect();
    // An empty path is the working directory, which nobody asked us to claim.
    if !target.as_os_str().is_empty() {
        std::thread::spawn(move || {
            let _ = target_tx.send(media_root::claim(&target, &id));
        });
    } else {
        // On a new PC there is none yet, and nobody to wait for.
        drop(target_tx);
    }
    let deadline = tokio::time::Instant::now() + PROBE_LIMIT;
    let mut away = Vec::new();
    for (dir, there) in inputs {
        if !matches!(tokio::time::timeout_at(deadline, there).await, Ok(Ok(true))) {
            away.push(dir);
        }
    }
    StartupFolders {
        away,
        target: tokio::time::timeout_at(deadline, target_rx)
            .await
            .ok()
            .and_then(|r| r.ok()),
    }
}

/// Fail the waiting jobs whose file is gone: of all of them, or of those in the
/// folder that is back. A file in a folder that does not answer is not gone.
/// Blocking.
pub fn fail_jobs_without_source(jobs: &JobQueue, inputs: &[PathBuf], back: Option<&Path>) {
    // One question for each: it can take long where nobody answers.
    let mut answers = std::collections::HashMap::new();
    let mut gone = Vec::new();
    for job in jobs.pending() {
        let file = Path::new(&job.input_path);
        let around: Vec<_> = inputs.iter().filter(|d| crate::config::is_in_any(file, std::slice::from_ref(d))).collect();
        if back.is_some_and(|b| around.iter().all(|d| *d != b)) {
            continue;
        }
        if !around.iter().all(|d| *answers.entry(*d).or_insert_with(|| d.is_dir())) || !matches!(file.try_exists(), Ok(false)) {
            continue;
        }
        // Again: it may have gone away just now.
        if let Some(away) = around.into_iter().find(|d| !d.is_dir()) {
            answers.insert(away, false);
            continue;
        }
        gone.push(job.id);
    }
    for id in &gone {
        let _ = jobs.transition(id, JobPhase::Failed, Some("Failed".into()), |j| {
            j.error = Some("Source file no longer exists".into());
            j.error_category = Some("source_missing_on_recovery".into());
        });
    }
    if !gone.is_empty() {
        tracing::warn!("{} pending job(s) failed, source file no longer exists", gone.len());
    }
}

#[derive(Clone)]
pub struct IngestStarter {
    pub handle: ServiceHandle,
    /// The configuration the API edits, so a folder corrected while the service
    /// waits is the one it looks at next.
    pub config: Arc<Mutex<AppConfig>>,
    pub config_path: PathBuf,
    pub jobs: JobQueue,
    pub pool: Arc<SqlitePool>,
    pub runtime: tokio::runtime::Handle,
}

impl IngestStarter {
    /// Start with the service. Returns at once; the outcome is in the service
    /// handle.
    pub fn start_with_service(&self) {
        self.keep_trying(self.handle.stops(), Duration::ZERO);
    }

    /// Start because the operator asked. A folder that does not answer is
    /// reported as the reason, and the service keeps looking for it.
    pub fn start_now(&self) -> Result<(), Refusal> {
        let stops = self.handle.stops();
        let outcome = self.try_start(stops);
        if let Err(refusal) = &outcome {
            let stands = self
                .handle
                .record_unless_stopped(stops, refusal.block, &refusal.reason);
            if stands && refusal.block == StartBlock::Folder {
                self.keep_trying(stops, WAIT_FIRST);
            }
        }
        outcome
    }

    /// Try until it starts, until something other than a folder refuses it, or
    /// until a stop ends the wait. One such thread at a time.
    fn keep_trying(&self, stops: u64, first_delay: Duration) {
        let Some(token) = self.handle.begin_wait(stops) else {
            return;
        };
        let this = self.clone();
        std::thread::spawn(move || {
            let mut delay = first_delay;
            let mut said: Option<String> = None;
            while this.handle.wait_continues_after(token, delay) {
                match this.try_start(stops) {
                    Ok(()) => {
                        if said.is_some() || !first_delay.is_zero() {
                            tracing::info!("The folders answer again; the ingest started by itself");
                        }
                        return;
                    }
                    Err(refusal) => {
                        let waiting = refusal.block == StartBlock::Folder;
                        // Once per reason, not once per try.
                        if said.as_ref() != Some(&refusal.reason) {
                            this.handle
                                .record_unless_stopped(stops, refusal.block, &refusal.reason);
                            said = Some(refusal.reason);
                        }
                        if !waiting {
                            this.handle.end_wait(token);
                            return;
                        }
                    }
                }
                delay = if delay.is_zero() {
                    WAIT_FIRST
                } else {
                    (delay * 2).min(WAIT_MAX)
                };
            }
        });
    }

    /// Check everything a start needs, in order, and start.
    ///
    /// `stops` is [`ServiceHandle::stops`] when the start was asked for.
    fn try_start(&self, stops: u64) -> Result<(), Refusal> {
        let config = self.config.lock().clone();
        config
            .check_settings()
            .map_err(|e| Refusal::new(StartBlock::Settings, self.how_to_change(&e)))?;
        config
            .check_watch_folder()
            .map_err(|e| Refusal::new(StartBlock::Folder, self.how_it_goes_on(&e)))?;

        let registry_id = self
            .runtime
            .block_on(db::registry_id(&self.pool))
            .map_err(|e| {
                Refusal::new(
                    StartBlock::Other,
                    format!("Could not read this registry's identity: {e}"),
                )
            })?;
        // Again in the start itself. Here so that a folder that is somebody
        // else's is named before FFmpeg is looked at.
        media_root::claim(Path::new(config.paths.target_folder.trim()), &registry_id)
            .map_err(|e| self.about_the_target(e.into()))?;

        let tools = bootstrap::ensure_toolchain()
            .map_err(|e| Refusal::new(StartBlock::Toolchain, e))?;
        service_handle::start_processing_loop(
            &self.handle,
            &config,
            &self.jobs,
            &tools,
            self.pool.clone(),
            &registry_id,
            StartHooks {
                stops,
                prepare: &|| self.do_deferred(&config),
            },
        )
        .map_err(|e| self.about_the_target(e))
    }

    fn about_the_target(&self, refusal: Refusal) -> Refusal {
        if refusal.block != StartBlock::Folder {
            return refusal;
        }
        let reason = refusal.reason.trim_end_matches('.');
        Refusal::new(
            StartBlock::Folder,
            self.how_it_goes_on(&format!("Target folder cannot be used: {reason}")),
        )
    }

    /// The part of the service start that had to wait for a folder. Runs once
    /// the folder is ours and before the first file is looked at.
    fn do_deferred(&self, config: &AppConfig) -> Result<(), String> {
        let deferred = self.handle.deferred();
        if deferred.target {
            self.runtime
                .block_on(db::run_data_migrations(
                    &self.pool,
                    &crate::paths::database_path(),
                ))
                .map_err(|e| format!("Registry data migration failed: {e}"))?;
            spawn_target_backfills(
                &self.pool,
                &self.runtime,
                Path::new(config.paths.target_folder.trim()),
            );
        }
        if deferred.watch {
            // Those still away have their turn when they are back.
            fail_jobs_without_source(&self.jobs, &config.input_dirs(), None);
        }
        self.handle.set_deferred(Deferred::default());
        Ok(())
    }

    fn how_to_change(&self, reason: &str) -> String {
        format!(
            "{reason}. Change it in the web UI, Configuration, and press Start, \
             or in {} and restart the service.",
            self.config_path.display()
        )
    }

    fn how_it_goes_on(&self, reason: &str) -> String {
        format!(
            "{reason}. The service keeps looking and starts the ingest by itself as soon as the \
             folder answers. If the folder has changed, correct it in the web UI, Configuration, \
             or in {} and restart the service.",
            self.config_path.display()
        )
    }
}

/// Catch-up work on what is already published, off the runtime. Only once the
/// target folder is known to be ours and reachable.
///
/// Detached OS threads rather than `spawn_blocking`, because dropping the Tokio
/// runtime waits for blocking tasks to finish. All of it is idempotent and
/// writes atomically, so being cut short by a shutdown only means the next
/// start redoes it.
pub fn spawn_target_backfills(
    pool: &Arc<SqlitePool>,
    runtime: &tokio::runtime::Handle,
    target_root: &Path,
) {
    // Sidecars that do not say yet whose file it is: the service ended between a
    // replacement and them, or the share was away.
    {
        let pool = pool.clone();
        runtime.spawn(async move {
            let mut said = 0;
            loop {
                let open = crate::replace::settle_the_rest(&pool).await;
                if open != said {
                    tracing::warn!("{open} replacement(s) wait to be written into their sidecars");
                    said = open;
                }
                tokio::time::sleep(std::time::Duration::from_secs(120)).await;
            }
        });
    }

    // One-time move of sidecars written beside their media by earlier versions
    // into the canonical `<target>/sidecars/` directory (T3-5). Idempotent, so
    // it costs one directory listing per start after the first -- but that
    // listing is a `WalkDir` over `<target>/videos`, which on an SMB target is
    // not free, and it is blocking work that has no business on the runtime.
    let sidecar_root = target_root.join("videos");
    std::thread::spawn(move || {
        let report = identity::migrate_legacy_sidecars(&sidecar_root);
        if report.moved > 0 || report.failed > 0 {
            tracing::info!(
                "Sidecar migration: {} moved, {} already current, {} failed",
                report.moved,
                report.already_current,
                report.failed
            );
        }
    });

    // T-1c. Correct the keyframes on every asset ingested before the parser
    // was fixed. Every one of them is wrong: the keyframe at pts 0 was dropped,
    // so `keyframe_safe_start_ms` is one GOP too late, and PlayOut used it as a
    // floor on the IN point and cut the head off every clip.
    //
    // Each file is an ffprobe, and on the packet scan that is ~0.1 s apiece, so
    // 35 assets is a few seconds -- but it is blocking work with no business on
    // the runtime, and a large library must not hold up the listener.
    {
        let pool = pool.clone();
        let runtime = runtime.clone();
        std::thread::spawn(move || match bootstrap::ensure_toolchain() {
            Ok(tools) => {
                processor::backfill_keyframe_offsets(&pool, &runtime, &tools.ffprobe);
            }
            Err(e) => tracing::warn!(
                "Keyframe backfill deferred to the next start: no ffprobe yet ({})",
                e
            ),
        });
    }

    // C-13. Rows published before the asset payload carried the QC report and
    // loudness get them from their sidecars.
    {
        let pool = pool.clone();
        let runtime = runtime.clone();
        std::thread::spawn(move || {
            processor::backfill_qc_from_sidecars(&pool, &runtime);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{JobRecord, JobState};
    use crate::service_handle::{stop_processing, ServiceState};

    struct Fixture {
        starter: IngestStarter,
        root: PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            stop_processing(&self.starter.handle);
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    async fn fixture() -> Fixture {
        let root = std::env::temp_dir().join(format!("pt_start_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let (tx, _rx) = tokio::sync::broadcast::channel(16);
        let mut config = AppConfig::default();
        config.paths.watch_folder = root.join("watch").to_string_lossy().to_string();
        config.paths.target_folder = root.join("target").to_string_lossy().to_string();
        let starter = IngestStarter {
            handle: ServiceHandle::new(),
            config: Arc::new(Mutex::new(config)),
            config_path: root.join("config.toml"),
            jobs: JobQueue::new_in_memory(tx),
            pool: Arc::new(db::init_pool(&root.join("t.db")).await.unwrap()),
            runtime: tokio::runtime::Handle::current(),
        };
        Fixture { starter, root }
    }

    #[tokio::test]
    async fn a_new_pc_without_folders_waits_for_nobody() {
        let mut config = AppConfig::default();
        (config.paths.watch_folder, config.paths.target_folder) = (String::new(), String::new());
        let start = std::time::Instant::now();
        let folders = look_at_folders(&config, "registry").await;
        assert!(start.elapsed() < PROBE_LIMIT / 2, "{:?}", start.elapsed());
        assert!(folders.target.is_none());
        assert_eq!(folders.away, [PathBuf::new()], "as before");
    }

    async fn start_now(f: &Fixture) -> Result<(), Refusal> {
        let starter = f.starter.clone();
        tokio::task::spawn_blocking(move || starter.start_now())
            .await
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_missing_folder_is_waited_for_and_a_stop_ends_the_wait() {
        let f = fixture().await;
        let handle = &f.starter.handle;

        let refusal = start_now(&f).await.unwrap_err();
        assert_eq!(refusal.block, StartBlock::Folder);
        assert!(refusal.reason.contains("by itself"), "{}", refusal.reason);
        assert!(handle.is_waiting_for_folder());
        assert!(handle.begin_wait(handle.stops()).is_none(), "one wait at a time");
        let asked = handle.stops();
        assert!(!f.root.join("target").exists(), "nothing is claimed meanwhile");

        stop_processing(handle);
        assert!(!handle.is_waiting_for_folder());
        assert_eq!(handle.start_error(), None, "no promise is left behind");
        // The start the wait was about to make loses to the stop.
        std::fs::create_dir_all(f.root.join("watch")).unwrap();
        let starter = f.starter.clone();
        let late = tokio::task::spawn_blocking(move || starter.try_start(asked))
            .await
            .unwrap();
        assert!(late.is_err());
        assert_eq!(handle.state(), ServiceState::Stopped);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_target_that_does_not_answer_is_waited_for_and_a_foreign_one_is_not() {
        let f = fixture().await;
        std::fs::create_dir_all(f.root.join("watch")).unwrap();
        // A file where the folder should be: it cannot be created or read.
        std::fs::write(f.root.join("target"), b"x").unwrap();
        assert_eq!(start_now(&f).await.unwrap_err().block, StartBlock::Folder);
        assert!(f.starter.handle.is_waiting_for_folder());
        stop_processing(&f.starter.handle);

        std::fs::remove_file(f.root.join("target")).unwrap();
        media_root::claim(&f.root.join("target"), "someone-else").unwrap();
        let refusal = start_now(&f).await.unwrap_err();
        assert_eq!(refusal.block, StartBlock::Other);
        assert!(refusal.reason.contains("already owned"), "{}", refusal.reason);
        assert!(!f.starter.handle.is_waiting_for_folder());
        let handle = &f.starter.handle;
        assert!(handle.begin_wait(handle.stops()).is_some(), "no wait is going on");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn wrong_settings_are_refused_and_not_waited_for() {
        let f = fixture().await;
        f.starter.config.lock().encoding.preset = "warp".into();
        let refusal = start_now(&f).await.unwrap_err();
        assert_eq!(refusal.block, StartBlock::Settings);
        assert!(!f.starter.handle.is_waiting_for_folder());
    }

    /// With the watch folder away every source looks deleted, so the recovered
    /// jobs are judged only when it is back.
    #[tokio::test(flavor = "multi_thread")]
    async fn recovered_jobs_are_judged_when_the_folder_is_back() {
        let f = fixture().await;
        std::fs::create_dir_all(f.root.join("watch")).unwrap();
        let here = f.root.join("watch").join("here.mov");
        std::fs::write(&here, b"x").unwrap();
        let gone = f.root.join("watch").join("gone.mov");
        // On a NAS that is still starting: nobody can say that it is gone.
        let away = f.root.join("nas");
        let far = away.join("far.mov");
        for p in [&here, &gone, &far] {
            f.starter
                .jobs
                .push(JobRecord::new(&p.to_string_lossy(), "pending"));
        }
        f.starter.handle.set_deferred(Deferred {
            target: true,
            watch: true,
        });
        // What the row migrations correct: no OUT point on a published clip.
        let trim_out = || async {
            sqlx::query_scalar::<_, i64>("SELECT trim_out_ms FROM media_assets WHERE uuid = 'old'")
                .fetch_one(f.starter.pool.as_ref())
                .await
                .unwrap()
        };
        sqlx::query(
            "INSERT INTO media_assets (uuid, fingerprint, current_path, status, duration_ms)
             VALUES ('old', 1, 'a', 'error', 5000)",
        )
        .execute(f.starter.pool.as_ref())
        .await
        .unwrap();
        assert_eq!(trim_out().await, 0);
        let starter = f.starter.clone();
        let mut config = f.starter.config.lock().clone();
        config.input_folders = vec![crate::config::InputFolder {
            path: away.to_string_lossy().into_owned(),
            ..Default::default()
        }];
        let folders = look_at_folders(&config, "nobody").await;
        assert_eq!(folders.away, std::slice::from_ref(&away), "and the other one is there");
        tokio::task::spawn_blocking(move || starter.do_deferred(&config))
            .await
            .unwrap()
            .unwrap();

        let state = |p: &Path| {
            let path = p.to_string_lossy();
            let all = f.starter.jobs.all();
            all.iter().find(|j| j.input_path == path).unwrap().clone()
        };
        assert_eq!(state(&here).state, JobState::Pending);
        assert_eq!(state(&gone).state, JobState::Failed);
        assert_eq!(state(&far).state, JobState::Pending);
        // The other folder is back: that says nothing about this one.
        let inputs = [f.root.join("watch"), away.clone()];
        fail_jobs_without_source(&f.starter.jobs, &inputs, Some(&inputs[0]));
        fail_jobs_without_source(&f.starter.jobs, &inputs, Some(&away));
        assert_eq!(state(&far).state, JobState::Pending, "it does not answer");
        std::fs::create_dir(&away).unwrap();
        fail_jobs_without_source(&f.starter.jobs, &inputs, Some(&inputs[0]));
        assert_eq!(state(&far).state, JobState::Pending, "not asked about");
        fail_jobs_without_source(&f.starter.jobs, &inputs, Some(&away));
        assert_eq!(state(&far).state, JobState::Failed, "its folder is back, and it is not in it");
        assert_eq!(state(&here).state, JobState::Pending);
        assert_eq!(trim_out().await, 5000, "the migrations ran");
        assert_eq!(f.starter.handle.deferred(), Deferred::default(), "once is enough");
    }
}
