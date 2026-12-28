//! The service's startup sequence, shared by the interactive `run` command and
//! the Windows service entry point (T2-1).
//!
//! This used to live in `main.rs`, which meant the SCM entry point could not
//! reach it: `win_service` is a library module and `main` is the binary. The
//! only behavioural addition is [`ShutdownToken`] — an explicit, triggerable
//! stop, because the Service Control Manager delivers `Stop` through a callback
//! and not as Ctrl-C.

use crate::ingest_start::{self, Deferred, IngestStarter};
use crate::media_root::ClaimError;
use crate::{
    bootstrap, config, db, instance_lock, jobs, logging, notify, paths, profiles, server,
    service_handle,
};

use anyhow::Result;
use service_handle::ServiceHandle;
use std::sync::Arc;

/// A stop request that can be raised from anywhere, including a non-Tokio
/// thread such as the SCM control handler.
///
/// `tokio::sync::Notify` alone is not enough: the handler can fire before
/// [`ShutdownToken::wait`] is polled, and a `Notify` permit raised with no
/// waiter present is kept but a second `trigger` would be lost. The flag makes
/// the token latching, so a stop delivered during startup is still observed.
#[derive(Clone, Default)]
pub struct ShutdownToken {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    notify: tokio::sync::Notify,
    stopped: std::sync::atomic::AtomicBool,
}

impl ShutdownToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Request shutdown. Safe to call from any thread, any number of times.
    pub fn trigger(&self) {
        self.inner
            .stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.inner.notify.notify_waiters();
    }

    pub fn is_triggered(&self) -> bool {
        self.inner.stopped.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Resolve once shutdown has been requested, now or earlier.
    pub async fn wait(&self) {
        loop {
            if self.is_triggered() {
                return;
            }
            // Register interest before re-checking, so a `trigger` racing this
            // loop cannot slip between the check and the await.
            let notified = self.inner.notify.notified();
            if self.is_triggered() {
                return;
            }
            notified.await;
        }
    }
}

/// How long shutdown waits for the HTTP server to drain. Shorter than the SCM's
/// 30 s wait hint, so a wedged connection cannot make the stop look hung.
const SHUTDOWN_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// How long shutdown waits for the processing thread to unwind, after the HTTP
/// drain. The two together stay under the SCM's 30 s wait hint.
const WORKER_STOP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// How often to re-stat every published mezzanine (T-4).
///
/// PlayOut polls the asset list every 30 s, so anything faster than that buys
/// nothing, and the sweep is a `stat` per asset against a share. Two minutes
/// keeps a vanished file's window under one commercial break without making the
/// service a source of SMB traffic in its own right.
const MISSING_RECONCILE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(120);

/// Boot the whole service and run until `shutdown` fires or Ctrl-C arrives.
///
/// Returns once the HTTP server has drained and the processing loop has been
/// asked to stop. The caller owns the Tokio runtime: `main` builds one for the
/// interactive path, `win_service` builds one inside `service_main`.
pub async fn run_service(
    config_path_override: Option<String>,
    shutdown: ShutdownToken,
) -> Result<()> {
    use std::path::PathBuf;

    let began = chrono::Utc::now().to_rfc3339();
    let (app_config, config_path) = config::AppConfig::load(config_path_override.as_deref())
        .map_err(|e| anyhow::anyhow!("Failed to load configuration: {}", e))?;

    // The UI log panel is one of the four sinks, so the handle has to exist
    // before the subscriber is installed (T2-3).
    let service_handle = ServiceHandle::new();
    let _log_guards = logging::init_service_logging(
        &app_config.logging.level,
        logging::FileLogging {
            dir: paths::log_dir(),
            file: app_config.logging.log_file.clone(),
            retain_days: app_config.logging.retain_days,
        },
        service_handle.clone(),
    );

    // Before anything is opened or claimed, so a refused start leaves the
    // installation exactly as it was. The message has to carry the whole fix:
    // a station that already runs this way meets it on its first start after
    // an upgrade.
    let listen_host = config::listen_host(&app_config.server.bind_address).map_err(|reason| {
        let message = bad_address_refusal(&reason, &config_path);
        tracing::error!("{}", message);
        anyhow::anyhow!("{}", message)
    })?;
    if let Err(reason) =
        config::check_exposed_bind(&app_config.server.bind_address, &app_config.server.api_token)
    {
        let message = open_bind_refusal(&reason, &config_path);
        tracing::error!("{}", message);
        return Err(anyhow::anyhow!("{}", message));
    }

    // Before the database is opened and before the watcher can exist: a second
    // instance on the same data directory means two watchers on one folder and
    // two writers on one registry (T2-5). Held for the whole run; released on
    // the way out, including on the error paths below, because the binding
    // lives until `run_service` returns.
    let _instance_lock = instance_lock::acquire(&paths::data_dir())
        .map_err(|e| anyhow::anyhow!("{}", e))?;

    // After the subscriber is installed, so a panic during the rest of startup
    // reaches the log files rather than a stderr nobody is reading (T3-6).
    logging::install_panic_hook();

    profiles::validate_color_constants()
        .map_err(|e| anyhow::anyhow!("Color constant misconfiguration: {}", e))?;

    // Must happen before any `audit_toolchain()` call so configured paths and
    // the download digest pin are honoured (T1-2).
    bootstrap::set_toolchain_policy(app_config.effective_toolchain_policy());

    let port = app_config.server.web_port;
    let url = format!("http://{}:{}", listen_host, port);
    println!("\n  PlayoutTranscode web UI starting at {}\n", url);
    tracing::info!("PlayoutTranscode starting on {}", url);

    let exe_dir = paths::exe_dir();
    tracing::info!("Data directory: {}", paths::data_dir().display());

    let pool = db::init_pool(&paths::database_path())
        .await
        .map_err(|e| anyhow::anyhow!("Database init failed: {}", e))?;
    let pool = Arc::new(pool);
    tracing::info!("Asset database ready");

    // Before anything can spawn FFmpeg: this PC may be on air right now, with
    // the service restarting under it.
    if let Err(e) = crate::child::try_cpu_share() {
        tracing::warn!("The CPU share of FFmpeg cannot be limited here ({}): every encode keeps to the threads of the settings", e);
    }
    crate::card::sweep();
    service_handle.air_guard.configure(&app_config.air_guard);
    match db::meta_get(&pool, db::META_AIR_GUARD).await {
        Ok(Some(saved)) => service_handle.air_guard.restore(&saved),
        Ok(None) => {}
        Err(e) => {
            tracing::error!("Could not read the saved on-air state: {}", e);
            service_handle.air_guard.saved_is_lost();
        }
    }
    match db::meta_get(&pool, db::META_QUEUE_PAUSED).await {
        Ok(Some(since)) if !since.is_empty() => {
            tracing::warn!("The queue is paused since {}: no file starts until it is resumed", since);
            service_handle.slots.pause(Some(since));
        }
        Ok(_) => {}
        Err(e) => tracing::error!("Could not read whether the queue is paused: {}", e),
    }

    let (_, toolchain_status) = bootstrap::audit_toolchain();
    tracing::info!("FFmpeg: {:?}", toolchain_status.ffmpeg_version);

    // 1024, raised from 256 (T2-10). A single busy encode emits a progress
    // event every 250 ms, so with max_concurrency at 8 the old buffer held
    // about eight seconds of traffic -- less than a browser tab spends
    // throttled in the background. Capacity does not prevent a lag, it only
    // makes one rare; the `resync` event is what makes it survivable.
    let (event_tx, _rx) = tokio::sync::broadcast::channel::<std::sync::Arc<crate::jobs::SseFrame>>(1024);
    let job_queue = jobs::JobQueue::new(event_tx, Some(pool.clone()));
    // One writer for the whole service. Every job mutation is queued to it and
    // coalesced by job id, instead of each one spawning its own upsert (T2-4).
    let persister = job_queue.spawn_persister();
    if let Ok(report) = db::recover_stale_jobs(&pool).await {
        if report.requeued > 0 || report.failed_exhausted > 0 {
            tracing::info!(
                "Startup crash recovery: {} job(s) re-queued, {} job(s) marked failed",
                report.requeued,
                report.failed_exhausted
            );
        }
    }

    let registry_id = db::registry_id(&pool)
        .await
        .map_err(|e| anyhow::anyhow!("Could not read this registry's identity: {}", e))?;
    let folders = ingest_start::look_at_folders(&app_config, &registry_id).await;
    let mut deferred = Deferred::default();
    reconcile_pending_jobs(&pool, app_config.input_dirs(), &folders.away).await;
    // In a folder that is away every source looks deleted. Done when it answers.
    deferred.watch = !folders.away.is_empty();
    // Matches the `prune_old(500)` bound the queue keeps while running.
    if let Ok(existing_jobs) = db::load_durable_jobs_for_queue(&pool, 500).await {
        job_queue.populate(existing_jobs);
    }

    let target_root = PathBuf::from(&app_config.paths.target_folder);

    // T-3. Before anything can publish into the media folder, establish that it
    // is ours. Two registries sharing one media root is the accident behind
    // yesterday's on-air failure, and it is only survivable by luck; this is
    // the guard that makes it impossible instead.
    //
    // Refusing to start is the right severity. A service running against
    // somebody else's media folder writes files that the other registry will
    // never know about and PlayOut will resolve through whichever of the two it
    // happens to be polling.
    //
    // A folder that does not answer is not somebody else's: after a power cut
    // the NAS is up later than this PC. The service comes up without ingest,
    // and nothing is published before the claim, which every start makes again.
    if !target_root.to_string_lossy().is_empty() {
        match folders.target {
            Some(Ok(marker)) => tracing::info!(
                "Media folder {} owned by registry {} since {}",
                target_root.display(),
                marker.registry_id,
                marker.claimed_at
            ),
            Some(Err(e @ (ClaimError::Conflict { .. } | ClaimError::Io { .. }))) => {
                tracing::error!("{}", e);
                return Err(anyhow::anyhow!("{}", e));
            }
            Some(Err(ClaimError::Unreachable { .. })) | None => {
                tracing::warn!(
                    "Media folder {} does not answer; starting without it",
                    target_root.display()
                );
                deferred.target = true;
            }
        }
    }

    // Only now, with ownership of the media folder established, is it right to
    // rewrite the operator's rows. A start that gets refused above leaves the
    // registry exactly as it found it.
    if !deferred.target {
        db::run_data_migrations(&pool, &paths::database_path())
            .await
            .map_err(|e| anyhow::anyhow!("Registry data migration failed: {}", e))?;
    }
    service_handle.set_deferred(deferred);

    let config_initialized = app_config.initialized;

    let bind_addr = app_config.server.bind_address.clone();
    let port = app_config.server.web_port;
    let starter = IngestStarter {
        handle: service_handle.clone(),
        config: Arc::new(parking_lot::Mutex::new(app_config)),
        config_path: config_path.clone(),
        jobs: job_queue.clone(),
        pool: pool.clone(),
        runtime: tokio::runtime::Handle::current(),
    };
    // Nothing refuses the start from here on, so from here on it is a run that
    // somebody has to end.
    service_handle
        .notices
        .start(notify::Deps {
            pool: pool.clone(),
            config: starter.config.clone(),
            jobs: job_queue.clone(),
            handle: service_handle.clone(),
            secrets: Arc::new(notify::CredentialManager::new(&paths::data_dir())),
            event_log: write_to_event_log,
            room: notify::real_room,
            times: notify::Times::default(),
            began,
        })
        .await;
    let server_cfg = starter.config.clone();
    let sh = service_handle.clone();
    let jq = job_queue.clone();
    let server_pool = pool.clone();
    let server_shutdown = shutdown.clone();

    let web_ui_dir = resolve_web_ui_dir(&exe_dir);
    let server_config_path = config_path.clone();

    let mut server_task = tokio::spawn(async move {
        server::run_server_with_shutdown(
            port,
            &bind_addr,
            server::ServerDeps {
                jobs: jq,
                config: server_cfg,
                toolchain_status: toolchain_status.clone(),
                service_handle: sh,
                web_ui_dir,
                pool: server_pool,
                config_path: server_config_path,
                data_dir: paths::data_dir(),
            },
            async move { server_shutdown.wait().await },
        )
        .await
    });

    // Everything below this point runs with the listener already accepting, so
    // PlayOut's health light goes green as soon as the socket is up (SB-07)
    // rather than after a filesystem walk and a 25 s hash of the toolchain.

    if !deferred.target {
        ingest_start::spawn_target_backfills(&pool, &starter.runtime, &target_root);
    }

    // T-4. Keep `status` honest about whether the mezzanine is still on disk.
    // The registry could say `ready` about a file that was not there, and the
    // first thing that noticed was PlayOut's pre-flight check at TAKE.
    //
    // Once at startup and then on a slow tick. The `stat`s go to
    // `spawn_blocking` because the target folder is usually an SMB share, where
    // each one is a round trip and a few thousand of them on the runtime would
    // stall every request in flight.
    let reconcile_pool = pool.clone();
    let reconcile_root = target_root.clone();
    let reconcile_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(MISSING_RECONCILE_INTERVAL);
        loop {
            ticker.tick().await;
            let result =
                db::reconcile_missing_paths_off_runtime(&reconcile_pool, reconcile_root.clone())
                    .await;
            match result {
                Ok(Some(r)) if r.went_missing > 0 || r.came_back > 0 => tracing::info!(
                    "Path reconcile: {} asset(s) went missing, {} came back, {} missing in total",
                    r.went_missing,
                    r.came_back,
                    r.missing_total,
                ),
                Ok(Some(_)) => {}
                Ok(None) => tracing::warn!(
                    "Path reconcile skipped: target folder {} is not reachable, so no asset \
                     was marked missing on its account",
                    reconcile_root.display()
                ),
                Err(e) => tracing::error!("Path reconcile failed: {}", e),
            }
        }
    });

    // The real SHA-256 of the toolchain, ~25 s for the shipped pair. Until it
    // lands, `/api/toolchain` reports the cached hash from the last start (or
    // `null` after a cold start or a changed binary), which the UI tolerates.
    std::thread::spawn(|| {
        if bootstrap::refresh_toolchain_hashes() {
            tracing::info!("Toolchain hashes refreshed");
        }
    });

    // Every way out of here that leaves the ingest stopped says so. The listener
    // is up and health is green by now, so silence looks like a working service.
    if !config_initialized {
        tracing::info!("Ingest is not running: the setup in the web UI has not been completed");
    } else {
        service_handle.add_log("info", "Auto-starting service with configured watch folder");
        starter.start_with_service();
    }

    // Daily registry snapshot (T2-13). The asset registry is the playout source
    // of truth and nothing in it can be reconstructed from the media files, so
    // one is taken at startup and then every 24 h. Aborted on shutdown with the
    // rest of the background work.
    let backup_pool = pool.clone();
    let backup_task = tokio::spawn(async move {
        let data_dir = paths::data_dir();
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(24 * 60 * 60));
        loop {
            // Fires immediately on the first tick, which is what gives a fresh
            // install a snapshot before it has run for a day.
            ticker.tick().await;
            match db::backup_now(&backup_pool, &data_dir).await {
                Ok(path) => tracing::info!(
                    "Registry backup written: {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ),
                // Never fatal. A service that will not start because it could
                // not write a backup is worse than one running without today's.
                Err(e) => tracing::error!("Registry backup failed: {}", e),
            }
        }
    });

    // Job history retention: finished records older than five days go, from
    // memory and from `transcode_jobs`. First tick at startup, then hourly.
    let history_pool = pool.clone();
    let history_queue = job_queue.clone();
    let history_uploads = service_handle.uploads.clone();
    let history_config = starter.config.clone();
    let history_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60 * 60));
        // Also those that were the watch folder until somebody changed it.
        let mut watched = std::collections::BTreeSet::new();
        loop {
            ticker.tick().await;
            // Off the runtime, and not waited for: the folder may be on a NAS.
            watched.insert(history_config.lock().paths.watch_folder.clone());
            let (uploads, folders, pool) = (history_uploads.clone(), watched.clone(), history_pool.clone());
            tokio::spawn(async move {
                let (now, mut n) = (std::time::SystemTime::now(), 0);
                for f in &folders {
                    n += uploads.sweep(std::path::Path::new(f), now, &pool).await;
                }
                if n > 0 {
                    tracing::info!("Removed {} upload(s) that were never finished", n);
                }
            });
            if let Err(e) = db::prune_intake(&history_pool).await {
                tracing::error!("Could not forget old uploads: {}", e);
            }
            let cutoff = (chrono::Utc::now()
                - chrono::Duration::days(db::JOB_HISTORY_RETENTION_DAYS))
            .to_rfc3339();
            let ids = history_queue.prune_finished_before(&cutoff);
            if !ids.is_empty() {
                history_queue.broadcast(
                    "job_removed",
                    &serde_json::json!({ "ids": ids }).to_string(),
                );
            }
            match db::prune_job_history(&history_pool, &cutoff).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(
                    "Job history: removed {} record(s) older than {} days",
                    n,
                    db::JOB_HISTORY_RETENTION_DAYS
                ),
                Err(e) => tracing::error!("Job history prune failed: {}", e),
            }
        }
    });

    // `&mut` so the handle survives the select: on the stop paths the server is
    // still draining and has to be awaited below.
    let ended_by_itself = until_the_end(&mut server_task, &shutdown).await;
    match &ended_by_itself {
        Some(Err(e)) => tracing::error!("Server task failed: {}", e),
        Some(Ok(Err(e))) => tracing::error!("Server exited with an error: {}", e),
        Some(Ok(Ok(()))) | None => {}
    }
    let server_already_exited = ended_by_itself.is_some();

    // First of all: Windows gives a service little time when it shuts down. Not
    // when the server ended by itself, which nobody asked for.
    if !server_already_exited {
        service_handle.notices.ends_as_asked().await;
    }

    // Reached on every exit path, including the SCM `Stop` control: stop the
    // watcher, kill in-flight FFmpeg children (T0-4 tracks their PIDs) and let
    // the pool close. Without this a service stop left orphaned encoders
    // holding handles on the target folder.
    service_handle::stop_processing(&service_handle);
    shutdown.trigger();

    // The token is what tells the server to drain, so it has to be triggered
    // first. Wait for the drain rather than closing the pool underneath a
    // request that is still being served; bounded, because a wedged SSE client
    // must not hold a service stop open past the SCM's wait hint.
    if !server_already_exited {
        match tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, server_task).await {
            Ok(Ok(Err(e))) => tracing::error!("Server exited with an error: {}", e),
            Ok(Err(e)) => tracing::error!("Server task failed: {}", e),
            Ok(Ok(Ok(()))) => {}
            Err(_) => tracing::warn!(
                "HTTP server did not drain within {}s; closing the database anyway",
                SHUTDOWN_DRAIN_TIMEOUT.as_secs()
            ),
        }
    }

    // The processing thread unwinds asynchronously (T2-5), and it holds the
    // pool. Wait for it before the pool closes, or a late encode completion
    // lands on a closed database. Bounded: this and the HTTP drain together
    // have to stay inside the SCM's 30 s wait hint, and the FFmpeg children
    // were already killed above, so anything still running here is wedged.
    {
        let sh = service_handle.clone();
        let stopped = tokio::task::spawn_blocking(move || {
            service_handle::wait_until_stopped(&sh, WORKER_STOP_TIMEOUT)
        })
        .await
        .unwrap_or(false);
        if !stopped {
            tracing::warn!(
                "Processing loop did not reach Stopped within {}s; continuing shutdown",
                WORKER_STOP_TIMEOUT.as_secs()
            );
        }
    }

    // Drain the coalescing persister before the pool goes away, so a stop does
    // not discard the final state of the jobs it just stopped (T2-4).
    job_queue.flush_persister().await;
    service_handle.notices.stop().await;
    if let Some(handle) = persister {
        handle.abort();
    }
    backup_task.abort();
    reconcile_task.abort();
    history_task.abort();

    pool.close().await;
    tracing::info!("Shutdown complete");

    Ok(())
}

/// Until somebody asks for the stop, or the server ends although nobody did: then
/// its result. A stop also ends the server, at once if no page is open, so what
/// was asked is looked at first.
async fn until_the_end<T>(
    server: &mut tokio::task::JoinHandle<T>,
    shutdown: &ShutdownToken,
) -> Option<Result<T, tokio::task::JoinError>> {
    tokio::select! {
        biased;
        _ = shutdown.wait() => tracing::info!("Stop requested; shutting down"),
        _ = tokio::signal::ctrl_c() => tracing::info!("Shutting down..."),
        result = server => return Some(result),
    }
    None
}

/// Only on Windows, and best effort there.
fn write_to_event_log(text: &str) {
    #[cfg(windows)]
    crate::win_service::report_to_event_log(text, crate::win_service::EventLevel::Warning);
    #[cfg(not(windows))]
    let _ = text;
}

/// What the operator reads when the start is refused, in the log, on the console
/// and in the Windows Event Log. Nobody is at the web UI to explain it: there is
/// none until this is fixed.
fn open_bind_refusal(reason: &str, config_path: &std::path::Path) -> String {
    let path = config_path.display();
    // The installer does not put the program on PATH.
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "PlayoutTranscode".into());
    format!(
        "Refusing to start: {reason}. Nothing was changed. To fix it, do one of these and start \
         the service again. (1) If Aether or a browser on another computer uses this service, \
         open Command Prompt as administrator, run: \"{exe}\" gen-token --config \"{path}\" and \
         enter the token it prints in Aether and in the web UI. (2) If only this computer uses it, open {path} and set \
         bind_address = \"127.0.0.1\" under [server]."
    )
}

/// The same for an address nothing can listen on. A token does not help here.
fn bad_address_refusal(reason: &str, config_path: &std::path::Path) -> String {
    format!(
        "Refusing to start: {reason}. Nothing was changed. To fix it, open {}, set bind_address under [server], \
         and start the service again. For this computer only, it is bind_address = \"127.0.0.1\".",
        config_path.display()
    )
}

/// Fail recovered jobs whose source file has since disappeared.
///
/// `recover_stale_jobs` re-queues interrupted work to `Pending`, but only the
/// filesystem watcher feeds the dispatcher, so a row whose source was moved or
/// deleted while the service was down stayed `Pending` forever and showed up in
/// `/api/jobs` and `/api/stats` as outstanding work that would never run
/// (F-13). Rows whose source still exists are deliberately left `Pending`: the
/// watcher re-offers the file and the dispatcher now adopts the existing record
/// rather than creating a second one for it.
async fn reconcile_pending_jobs(pool: &sqlx::SqlitePool, inputs: Vec<std::path::PathBuf>, away: &[std::path::PathBuf]) {
    let pending = match db::load_pending_jobs(pool).await {
        Ok(mut p) => {
            p.retain(|j| !crate::config::is_in_any(std::path::Path::new(&j.input_path), away));
            p
        }
        Err(e) => {
            tracing::error!("Could not read pending jobs for reconciliation: {}", e);
            return;
        }
    };
    if pending.is_empty() {
        return;
    }

    let paths: Vec<(String, String)> = pending
        .iter()
        .map(|j| (j.id.clone(), j.input_path.clone()))
        .collect();
    let missing = match tokio::task::spawn_blocking(move || {
        paths
            .into_iter()
            .filter(|(_, path)| {
                let file = std::path::Path::new(path);
                matches!(file.try_exists(), Ok(false))
                    // The folder may have gone away just now.
                    && inputs.iter().all(|d| !crate::config::is_in_any(file, std::slice::from_ref(d)) || d.is_dir())
            })
            .map(|(id, _)| id)
            .collect::<Vec<String>>()
    })
    .await
    {
        Ok(m) => m,
        Err(e) => {
            tracing::error!("Pending-job reconciliation task failed: {}", e);
            return;
        }
    };

    if missing.is_empty() {
        return;
    }
    match db::fail_jobs_with_missing_source(pool, &missing).await {
        Ok(n) if n > 0 => tracing::warn!(
            "Startup reconciliation: {} pending job(s) failed, source file no longer exists",
            n
        ),
        Ok(_) => {}
        Err(e) => tracing::error!("Could not fail pending jobs with a missing source: {}", e),
    }
}

/// The bundled SPA: next to the exe for an installed build, under the working
/// directory for `cargo run`.
fn resolve_web_ui_dir(exe_dir: &std::path::Path) -> std::path::PathBuf {
    let installed = exe_dir.join("web-ui").join("dist");
    if installed.join("index.html").exists() {
        return installed;
    }
    if let Ok(cwd) = std::env::current_dir() {
        let local = cwd.join("web-ui").join("dist");
        if local.join("index.html").exists() {
            return local;
        }
    }
    installed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_stop_that_was_asked_for_is_never_taken_for_a_server_that_ended() {
        for asked in [true, false].repeat(50) {
            let shutdown = ShutdownToken::new();
            let mut server = tokio::spawn(async {});
            while !server.is_finished() {
                tokio::task::yield_now().await;
            }
            if asked {
                shutdown.trigger();
            }
            assert_eq!(until_the_end(&mut server, &shutdown).await.is_none(), asked);
        }
    }

    #[tokio::test]
    async fn a_job_of_a_folder_that_is_away_is_not_failed_at_startup() {
        let dir = std::env::temp_dir().join(format!("pt-pending-{}", uuid::Uuid::new_v4()));
        let (here, away) = (dir.join("here"), dir.join("away"));
        std::fs::create_dir_all(&here).unwrap();
        let pool = db::init_pool(&dir.join("t.db")).await.unwrap();
        let job = |folder: &std::path::Path| crate::jobs::JobRecord::new(&folder.join("a.mov").to_string_lossy(), "pending");
        db::persist_jobs(&pool, &[job(&here), job(&away)]).await.unwrap();
        let waiting = || async { db::load_pending_jobs(&pool).await.unwrap().into_iter().map(|j| j.input_path).collect::<Vec<_>>() };
        assert_eq!(waiting().await.len(), 2);
        reconcile_pending_jobs(&pool, vec![here.clone(), away.clone()], std::slice::from_ref(&away)).await;
        assert_eq!(waiting().await, [away.join("a.mov").to_string_lossy()]);
        reconcile_pending_jobs(&pool, vec![away.clone()], &[]).await;
        assert_eq!(waiting().await.len(), 1, "it went away just now");
        reconcile_pending_jobs(&pool, vec![], &[]).await;
        assert!(waiting().await.is_empty());
        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wait_returns_immediately_when_already_triggered() {
        let token = ShutdownToken::new();
        token.trigger();
        // Would hang if the token were not latching.
        tokio::time::timeout(std::time::Duration::from_secs(5), token.wait())
            .await
            .expect("wait resolved");
    }

    #[tokio::test]
    async fn wait_resolves_when_triggered_from_another_thread() {
        let token = ShutdownToken::new();
        let t = token.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            t.trigger();
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), token.wait())
            .await
            .expect("wait resolved");
        assert!(token.is_triggered());
    }

    #[tokio::test]
    async fn trigger_is_idempotent_and_every_clone_observes_it() {
        let token = ShutdownToken::new();
        let other = token.clone();
        token.trigger();
        token.trigger();
        assert!(other.is_triggered());
        tokio::time::timeout(std::time::Duration::from_secs(5), other.wait())
            .await
            .expect("wait resolved");
    }
}
