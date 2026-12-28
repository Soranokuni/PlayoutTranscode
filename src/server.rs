use crate::bootstrap::ToolchainStatus;
use crate::config::{listen_ip, AppConfig};
use crate::db::{self, AssetResponse};
use crate::jobs::{JobQueue, JobState};
use crate::ingest_start::IngestStarter;
use crate::service_handle::{ServiceHandle, StartBlock};
use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode, Uri},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{delete, get, post, put},
    Json, Router,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::collections::HashSet;
use std::sync::Arc;
use tokio_stream::{wrappers::BroadcastStream, StreamExt};
use tower_http::cors::CorsLayer;

#[derive(Clone)]
pub struct ServerState {
    pub jobs: JobQueue,
    pub config: Arc<Mutex<AppConfig>>,
    /// Where the config is saved, guarded so that one change at a time reads,
    /// edits and writes it. Taken before `config`, which readers need meanwhile.
    pub(crate) config_file: Arc<tokio::sync::Mutex<std::path::PathBuf>>,
    pub(crate) running: Arc<Running>,
    pub toolchain_status: Arc<ToolchainStatus>,
    pub service_handle: ServiceHandle,
    ingest: IngestStarter,
    pub web_ui_dir: Arc<std::path::PathBuf>,
    pub pool: Arc<SqlitePool>,
    pub started_at: std::time::Instant,
    /// Expensive, rarely-changing values recomputed on a timer rather than per
    /// request (F-06, F-07).
    toolchain_cache: Arc<Cached<ToolchainStatus>>,
    db_check_cache: Arc<Cached<String>>,
    /// One save of the on-air state at a time, so the newest is written last.
    air_guard_save: Arc<tokio::sync::Mutex<()>>,
    /// One change of the queue at a time, so that what is saved and shown is
    /// what holds.
    queue_save: Arc<tokio::sync::Mutex<()>>,
    pub(crate) overview: Arc<crate::overview::Overview>,
    pub(crate) in_use: Arc<crate::in_use::InUse>,
    pub(crate) players: Arc<crate::play::Players>,
    pub(crate) keys: crate::keys::Keys,
    auth: Arc<Auth>,
    pub(crate) tls: Arc<crate::tls::Door>,
    pub(crate) pairing: Arc<crate::pairing::Pairing>,
    pub(crate) folder_checks: Arc<crate::folder_check::FolderChecks>,
    pub(crate) data_dir: Arc<std::path::PathBuf>,
}

/// Everything `build_router` and `run_server` need, so the argument list stays
/// one value instead of nine and the test harness can construct it directly.
pub struct ServerDeps {
    pub jobs: JobQueue,
    /// Shared with whoever starts the ingest, so that a folder corrected
    /// through the API is the one it looks at next.
    pub config: Arc<Mutex<AppConfig>>,
    pub toolchain_status: ToolchainStatus,
    pub service_handle: ServiceHandle,
    pub web_ui_dir: std::path::PathBuf,
    pub pool: Arc<SqlitePool>,
    /// The file the config was loaded from, which `--config` may have put
    /// anywhere. Changes made through the API are saved back to it.
    pub config_path: std::path::PathBuf,
    /// Where the certificate of the encrypted port is.
    pub data_dir: std::path::PathBuf,
}

pub async fn run_server(port: u16, bind_address: &str, deps: ServerDeps) -> Result<(), String> {
    run_server_with_shutdown(port, bind_address, deps, std::future::pending()).await
}

/// `run_server`, but draining when `shutdown` resolves as well as on Ctrl-C.
///
/// The Service Control Manager delivers `Stop` through a callback on its own
/// thread, not as a console signal, so the Windows service path (T2-1) needs a
/// second way to ask the server to drain.
pub async fn run_server_with_shutdown(
    port: u16,
    bind_address: &str,
    deps: ServerDeps,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    // `run_service` has already refused this. Checked again where the socket is
    // opened, so no other caller can put an unauthenticated API on the network.
    crate::config::check_exposed_bind(bind_address, &deps.config.lock().server.api_token)
        .map_err(|e| format!("Refusing to listen: {}", e))?;

    let addr = format!("{}:{}", crate::config::listen_host(bind_address)?, port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|e| format!("Failed to bind to {}: {}", addr, e))?;

    tracing::info!("PlayoutTranscode web UI listening on http://{}", addr);

    let tls = deps.config.lock().tls.clone();
    let (state, app) = build(port, bind_address, deps);
    if tls.enabled {
        let state = state.clone();
        // Not waited for: this port must not open later because of the other.
        tokio::spawn(async move { state.tls.clone().set(&state, tls).await });
    }
    let door = state.tls;
    // `into_make_service_with_connect_info` so the peer address reaches the
    // handlers. Without it the `ConnectInfo` extractor the T1-5 audit
    // middleware uses is never populated and every destructive operation was
    // recorded with `remote_addr=unknown` (T2-3).
    let service = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    // Ctrl-C used to drop the process with in-flight DB writes and the SQLite
    // pool mid-write (F-30). Stop accepting, let open requests finish.
    axum::serve(listener, service)
        .with_graceful_shutdown({
            let door = door.clone();
            async move {
                shutdown_signal(shutdown).await;
                door.close();
            }
        })
        .await
        .map_err(|e| format!("Server error: {}", e))?;
    door.closed().await;
    Ok(())
}

async fn shutdown_signal(external: impl std::future::Future<Output = ()> + Send + 'static) {
    tokio::select! {
        r = tokio::signal::ctrl_c() => match r {
            Ok(()) => tracing::info!("Shutdown signal received; draining HTTP requests"),
            Err(e) => tracing::error!("Failed to install Ctrl-C handler: {}", e),
        },
        _ = external => tracing::info!("Stop requested; draining HTTP requests"),
    }
}

/// Requests may not run longer than this, except SSE which streams forever.
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Maximum requests in flight. The service shares a host with playout, so an
/// unbounded queue of expensive reads is a real availability risk (F-10).
const MAX_CONCURRENT_REQUESTS: usize = 64;

/// Explicit JSON body cap, rather than relying on axum's implicit 2 MiB.
const MAX_BODY_BYTES: usize = 1024 * 1024;

/// Build the whole application router.
///
/// Split out of `run_server` so tests can drive the real handlers, real
/// middleware and real state instead of a hand-built stub router (F-31). `port`
/// is the port the service is reachable on — it is what the CORS allow-list and
/// the `Host` guard compare against, so a test serving on an ephemeral port
/// must pass that same port here.
pub fn build_router(port: u16, bind_address: &str, deps: ServerDeps) -> Router {
    build(port, bind_address, deps).1
}

fn build(port: u16, bind_address: &str, deps: ServerDeps) -> (ServerState, Router) {
    let ServerDeps {
        jobs,
        config,
        toolchain_status,
        service_handle,
        web_ui_dir,
        pool,
        config_path,
        data_dir,
    } = deps;
    let state_toolchain = Arc::new(toolchain_status);
    let running = {
        let cfg = config.lock();
        Arc::new(Running {
            port,
            bind_address: bind_address.to_string(),
            server: cfg.server.clone(),
            logging: cfg.logging.clone(),
        })
    };
    let keys = crate::keys::Keys::default();
    let auth = Arc::new(Auth {
        token: running.server.api_token.clone(),
        failed: FailedAttempts::default(),
        keys: keys.clone(),
        pool: pool.clone(),
    });
    let state = ServerState {
        jobs: jobs.clone(),
        ingest: IngestStarter {
            handle: service_handle.clone(),
            config: config.clone(),
            config_path: config_path.clone(),
            jobs: jobs.clone(),
            pool: pool.clone(),
            runtime: tokio::runtime::Handle::current(),
        },
        config,
        config_file: Arc::new(tokio::sync::Mutex::new(config_path)),
        running: running.clone(),
        toolchain_status: state_toolchain.clone(),
        service_handle,
        web_ui_dir: Arc::new(web_ui_dir),
        pool,
        started_at: std::time::Instant::now(),
        toolchain_cache: Arc::new(Cached::seeded(
            TOOLCHAIN_CACHE_TTL,
            (*state_toolchain).clone(),
        )),
        db_check_cache: Arc::new(Cached::new(DB_CHECK_TTL)),
        air_guard_save: Arc::default(),
        queue_save: Arc::default(),
        overview: Arc::default(),
        in_use: Arc::default(),
        players: Arc::default(),
        keys,
        auth,
        tls: Arc::default(),
        pairing: Arc::default(),
        folder_checks: Arc::default(),
        data_dir: Arc::new(data_dir),
    };
    if state.auth.token.is_empty() {
        tracing::info!("API token not set; loopback-only mode");
    } else {
        tracing::info!("API token required on /api/** (health endpoints exempt)");
    }
    let app = router_for(&state, port, bind_address);
    (state, app)
}

/// The application behind one port. All of them have the same state, and each
/// its own idea of what a request may call this computer.
pub(crate) fn router_for(state: &ServerState, port: u16, bind_address: &str) -> Router {
    let state = state.clone();
    let (running, auth) = (state.running.clone(), state.auth.clone());

    let api = Router::new()
        .route("/health", get(health))
        .route("/jobs", get(list_jobs))
        .route("/jobs/active", get(list_active_jobs))
        .route("/jobs/completed", get(list_completed_jobs))
        .route("/jobs/failed", get(list_failed_jobs))
        .route("/jobs/pending", get(list_pending_jobs))
        .route("/jobs/{id}/retry", post(post_retry_job))
        .route("/jobs/{id}/cancel", post(post_cancel_job))
        .route("/jobs/{id}/priority", put(put_job_priority))
        .route("/jobs/{id}/place", put(put_job_place))
        .route("/queue", get(get_queue))
        .route("/queue/pause", post(post_pause_queue))
        .route("/queue/resume", post(post_resume_queue))
        .route("/jobs/retry-failed", post(post_retry_all_failed))
        .route("/jobs/finished", delete(delete_finished_jobs))
        .route("/jobs/{id}", delete(delete_job))
        .route("/config", get(get_config).put(put_config))
        .route("/toolchain", get(get_toolchain_status))
        .route("/stats", get(get_stats))
        .route("/watchfolder", get(get_watchfolder))
        .route("/service/status", get(get_service_status))
        .route("/service/start", post(post_start_service))
        .route("/service/stop", post(post_stop_service))
        .route("/host-hint/release", post(post_release_host_hint))
        .route("/previews/start", post(post_start_previews))
        .route("/previews/stop", post(post_stop_previews))
        .route("/download/start", post(post_download_ffmpeg))
        .route("/download/status", get(get_download_status))
        .route("/logs", get(get_logs))
        .route("/diagnostics", get(get_diagnostics))
        // Removed in T0-5; 410 for one release (see removed_service_endpoint).
        .route("/service/install", post(removed_service_endpoint))
        .route("/service/uninstall", post(removed_service_endpoint))
        .route("/assets", get(list_assets))
        .route("/assets/{uuid}", get(get_asset))
        .route("/assets/{uuid}/trim", put(put_trim))
        .route("/assets/{uuid}/rating", put(put_rating))
        .route("/assets/{uuid}/tp", put(put_tp))
        .route("/assets/{uuid}/rename", put(put_rename))
        .route("/assets/{uuid}/move", put(put_move))
        .route("/assets/{uuid}/subclip", post(post_subclip))
        .route("/assets/{uuid}/purge", delete(delete_purge_asset))
        .route("/assets/{uuid}/regenerate-sidecar", post(post_regenerate_sidecar))
        .route("/assets/{uuid}/clear-verdict", post(post_clear_verdict))
        .route("/assets/{uuid}/trash", post(post_trash_asset).put(post_trash_asset))
        .route("/assets/{uuid}/restore", post(post_restore_asset).put(post_restore_asset))
        .route("/assets/batch", post(post_batch))
        .route("/folders/trash", post(post_trash_folder).put(post_trash_folder))
        .route("/folders/restore", post(post_restore_folder).put(post_restore_folder))
        .route("/folders/purge", delete(delete_purge_folder))
        .route("/recycle-bin", get(get_recycle_bin))
        .route("/recycle-bin/purge", delete(delete_empty_recycle_bin))
        .route("/recycle-bin/auto-purge", post(post_auto_purge))
        .route(
            "/folders/colors",
            get(get_folder_colors).put(put_folder_color),
        )
        .route("/db/overview", get(get_db_overview_handler))
        .route("/db/assets", get(get_db_assets_handler))
        .route("/db/assets/{uuid}", get(get_db_asset_detail_handler))
        .route("/db/assets/{uuid}/regenerate-sidecar", post(post_regenerate_sidecar))
        .route("/db/jobs", get(get_db_jobs_handler))
        .route("/db/jobs/{id}", get(get_db_job_detail_handler))
        .route("/db/folders", get(get_db_folders_handler))
        .route("/db/schema", get(get_db_schema_handler))
        .route("/db/backup", post(post_db_backup));

    let api_v2 = Router::new()
        .route("/health", get(health_v2))
        .route("/toolchain", get(get_toolchain_status))
        .route("/config", get(get_config).put(put_config))
        .route("/profiles", get(get_profiles_v2))
        .route("/jobs", get(list_jobs))
        .route("/jobs/{id}", get(get_job_v2).delete(delete_job))
        .route("/jobs/finished", delete(delete_finished_jobs))
        .route("/jobs/{id}/film", get(crate::film::get_job_film))
        .route("/jobs/{id}/cancel", post(post_cancel_job))
        .route("/jobs/{id}/retry", post(post_retry_job))
        .route("/jobs/{id}/priority", put(put_job_priority))
        .route("/jobs/{id}/place", put(put_job_place))
        .route("/queue", get(get_queue))
        .route("/queue/pause", post(post_pause_queue))
        .route("/queue/resume", post(post_resume_queue))
        .route("/assets", get(list_assets))
        .route("/assets/{uuid}", get(get_asset))
        .route("/assets/{uuid}/thumb", get(get_thumb))
        .route("/assets/{uuid}/filmstrip", get(get_filmstrip))
        .route("/assets/{uuid}/waveform", get(get_waveform))
        .route("/assets/{uuid}/previews", post(post_asset_previews))
        .route("/assets/{uuid}/play", post(crate::play::post_play))
        // The timeout and the limit on requests end with the head of the answer,
        // so neither cuts a film.
        .route("/play/{ticket}", get(crate::play::get_play))
        .route("/assets/{uuid}/replace", get(crate::replace::get_replacement).post(crate::replace::post_replace))
        .route("/assets/{uuid}/replace/undo", post(crate::replace::post_undo))
        .route("/recycle-bin/replaced", get(crate::replace::get_kept_in_bin))
        .route("/assets/{uuid}/trash", post(post_trash_asset))
        .route("/assets/{uuid}/restore", post(post_restore_asset))
        .route("/assets/{uuid}/purge", delete(delete_purge_asset))
        .route("/assets/{uuid}/regenerate-sidecar", post(post_regenerate_sidecar))
        .route("/assets/{uuid}/clear-verdict", post(post_clear_verdict))
        .route("/folders/trash", post(post_trash_folder))
        .route("/folders/restore", post(post_restore_folder))
        .route("/folders/purge", delete(delete_purge_folder))
        .route("/recycle-bin", get(get_recycle_bin))
        .route("/recycle-bin/purge", delete(delete_empty_recycle_bin))
        .route("/recycle-bin/auto-purge", post(post_auto_purge))
        .route("/ingest", post(post_ingest))
        .route("/ingest/{uuid}", get(get_ingest).delete(delete_ingest))
        .route("/overview", get(crate::overview::get_overview))
        .route("/notifications", get(crate::notify::api::get).put(crate::notify::api::put))
        .route("/notifications/test", post(crate::notify::api::post_test))
        .route("/keys", get(crate::keys::get_keys).post(crate::keys::post_key))
        .route("/keys/{id}", delete(crate::keys::delete_key))
        .route("/session", get(crate::keys::get_session))
        .route("/tls", get(crate::tls::get_tls).put(crate::tls::put_tls))
        .route("/tls/new-certificate", post(crate::tls::post_new_certificate))
        .route(
            "/pairing",
            get(crate::pairing::get_pairing)
                .post(crate::pairing::post_pairing)
                .delete(crate::pairing::delete_pairing),
        )
        .route("/pair", post(crate::pairing::post_pair))
        .route("/in-use", get(crate::in_use::get_in_use).put(crate::in_use::put_in_use))
        .route("/in-use/check", post(crate::in_use::post_check))
        .route("/metrics", get(get_metrics_v2))
        .route("/media-root", get(get_media_root_v2))
        .route("/media-root/check", post(crate::folder_check::post_check))
        .route("/host-hint", get(get_host_hint).put(put_host_hint))
        .route("/host-hint/release", post(post_release_host_hint))
        .route("/previews/start", post(post_start_previews))
        .route("/previews/stop", post(post_stop_previews))
        .route("/hardware-test", get(get_hardware_test).post(post_hardware_test))
        .route("/diagnostics", get(get_diagnostics))
        .route("/db/overview", get(get_db_overview_handler))
        .route("/db/assets", get(get_db_assets_handler))
        .route("/db/assets/{uuid}", get(get_db_asset_detail_handler))
        .route("/db/assets/{uuid}/regenerate-sidecar", post(post_regenerate_sidecar))
        .route("/db/jobs", get(get_db_jobs_handler))
        .route("/db/jobs/{id}", get(get_db_job_detail_handler))
        .route("/db/folders", get(get_db_folders_handler))
        .route("/db/schema", get(get_db_schema_handler))
        .route("/db/backup", post(post_db_backup));

    let allowed_origins = allowed_origin_list(port, &running.server.allowed_origins);
    let hosts = Arc::new(HostRules::new(port, bind_address, &running.server.allowed_hosts));
    let cors = build_cors(&allowed_origins);
    let guard_auth = auth.clone();

    // `/api/events` is a long-lived SSE stream, so it is mounted here rather
    // than inside the nested routers, to sit outside the request timeout — a 30 s cap would cut every client's stream.
    let events = Router::new()
        .route("/api/events", get(sse_events))
        .route("/api/v2/events", get(sse_events));

    // A piece of a file takes as long as it takes: `upload.rs` has its own limit
    // for a client that went silent.
    let pieces = Router::new().route("/api/v2/ingest/{uuid}", put(put_ingest));

    let announce_jobs = state.jobs.clone();
    let timed = Router::new()
        .nest("/api/v2", api_v2)
        .nest("/api", api)
        .layer(axum::middleware::from_fn(move |req, next| {
            announce_asset_mutations(announce_jobs.clone(), req, next)
        }))
        .layer(tower_http::timeout::TimeoutLayer::with_status_code(
            StatusCode::GATEWAY_TIMEOUT,
            REQUEST_TIMEOUT,
        ));

    // Layers run outermost-last, so a request is seen by: concurrency limit,
    // tracing, Host guard, CORS, client header, token, confirmation, audit, then
    // the route. Audit is innermost, so it records changes and not refusals.
    Router::new()
        .merge(events)
        .merge(pieces)
        .merge(timed)
        .fallback(serve_page)
        .layer(axum::middleware::from_fn(audit_changes))
        .layer(axum::middleware::from_fn(require_confirmation))
        .layer(axum::middleware::from_fn(move |req, next| {
            require_token(auth.clone(), req, next)
        }))
        .layer(axum::middleware::from_fn(require_client_header))
        .layer(cors)
        .layer(axum::middleware::from_fn(move |req, next| {
            host_guard(hosts.clone(), guard_auth.clone(), req, next)
        }))
        .layer(axum::middleware::from_fn(limit_body))
        .layer(tower_http::trace::TraceLayer::new_for_http().make_span_with(request_span))
        .layer(tower::limit::ConcurrencyLimitLayer::new(
            MAX_CONCURRENT_REQUESTS,
        ))
        .with_state(state)
}

/// One piece of an uploaded file, the only body that may be large.
fn is_upload_piece(method: &axum::http::Method, path: &str) -> bool {
    *method == axum::http::Method::PUT && path.starts_with("/api/v2/ingest/")
}

/// [`MAX_BODY_BYTES`] for every request but [`is_upload_piece`]: said before
/// anything is read where the client gives a length, and enforced while reading
/// where it does not.
async fn limit_body(mut req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    use axum::RequestExt;
    if is_upload_piece(req.method(), req.uri().path()) {
        return next.run(req).await;
    }
    let announced = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    if announced.is_some_and(|n| n > MAX_BODY_BYTES as u64) {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    axum::extract::DefaultBodyLimit::max(MAX_BODY_BYTES).apply(&mut req);
    next.run(req.with_limited_body()).await
}

/// The span `TraceLayer` wraps around each request.
///
/// The default one records the whole URI, and the SSE streams carry the API
/// token in their query string, so `RUST_LOG=debug` wrote it to the log files.
/// Path only, for every route: a client may put a token in any URL. And without
/// the ticket of a player, which is a part of the path. Same target and level as
/// the default, so existing `RUST_LOG` filters keep working.
fn request_span(req: &axum::extract::Request) -> tracing::Span {
    tracing::debug_span!(
        target: "tower_http::trace",
        "request",
        method = %req.method(),
        path = %crate::play::loggable_path(req.uri().path()),
        version = ?req.version(),
    )
}

/// Which library change a successful mutating request made, if any.
///
/// Returns the asset uuid when the route names exactly one asset, and
/// `Some(None)` for a change that can touch many (folders, the recycle
/// bin). `None` for anything that is not a library mutation.
fn asset_mutation_scope(method: &axum::http::Method, path: &str) -> Option<Option<String>> {
    use axum::http::Method;
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return None;
    }
    let rest = path
        .strip_prefix("/api/v2")
        .or_else(|| path.strip_prefix("/api"))?;
    let mut parts = rest.trim_start_matches('/').split('/');
    let mut section = parts.next()?;
    // The DB viewer's alias (`/db/assets/{uuid}/regenerate-sidecar`) changes
    // the same rows and went unannounced (handoff #10). `/db/backup` is not
    // under `assets` and stays silent.
    if section == "db" {
        section = parts.next()?;
        if section != "assets" {
            return None;
        }
    }
    match section {
        "assets" => match parts.next() {
            // `POST /assets/batch` only reads. It used to be announced as a
            // change, so every rundown Aether resolved made each open web UI
            // fetch the whole library again.
            Some("batch") => None,
            None => Some(None),
            // Only asked for, and the worker tells when they are there; or played;
            // or it names all the assets it changed itself.
            Some(_) if matches!(parts.next(), Some("previews" | "play" | "replace")) => None,
            Some(uuid) if is_canonical_uuid(uuid) => Some(Some(uuid.to_string())),
            Some(_) => None,
        },
        "folders" | "recycle-bin" => Some(None),
        _ => None,
    }
}

/// Tell SSE subscribers that the library changed (UI-02).
///
/// Nothing announced a trim, rating, rename, move, trash, restore or purge, so
/// an edit made from PlayOut -- or from a second tab -- never reached this UI
/// until a reload; the tab that made the change only saw it because it
/// re-paged the whole library afterwards. One layer over the API covers every
/// such route, present and future, and only fires after a 2xx.
///
/// Payload: `{ "uuid": string | null }`. A null uuid means "refetch the list".
async fn announce_asset_mutations(
    jobs: JobQueue,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let scope = asset_mutation_scope(req.method(), req.uri().path());
    let response = next.run(req).await;
    if let Some(uuid) = scope {
        if response.status().is_success() {
            jobs.broadcast(
                "assets_changed",
                &serde_json::json!({ "uuid": uuid }).to_string(),
            );
        }
    }
    response
}

/// `true` when `s` is a canonical, hyphenated UUID.
///
/// PlayOut validates ids client-side, but the service had no server-side
/// guarantee at all: a `{uuid}` path segment was any string (F-08, PlayOut
/// handoff §3.1). Every `{uuid}`/`{id}` route now rejects anything else with
/// 422 before touching the database.
pub fn is_canonical_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &c) in b.iter().enumerate() {
        match i {
            8 | 13 | 18 | 23 => {
                if c != b'-' {
                    return false;
                }
            }
            _ => {
                if !c.is_ascii_hexdigit() {
                    return false;
                }
            }
        }
    }
    true
}

/// Reject a non-canonical id with a 422 that says which field was wrong.
fn reject_bad_id(kind: &'static str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(serde_json::json!({ "error": format!("invalid {} id", kind) })),
    )
        .into_response()
}

/// Upper bound on a `tp` compliance string.
pub const MAX_TP_LEN: usize = 512;

/// `true` when `tp` is an acceptable compliance marker.
///
/// PlayOut's `ComplianceModule.vue` writes this and the service stored any
/// string of any length. This is the provisional grammar from the remediation
/// plan; `docs/audit-2026-09-15/PLAYOUT-CLIENT-CHANGES.md` §3 asks the PlayOut
/// team whether `tp` is really an enumeration, in which case this becomes an
/// allow-list.
pub fn is_valid_tp(tp: &str) -> bool {
    if tp.len() > MAX_TP_LEN {
        return false;
    }
    tp.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                ' ' | '_' | '-' | '|' | ':' | '[' | ']' | '{' | '}' | '"' | ',' | '.'
            )
    })
}

/// Named colours the UI offers, alongside `#rrggbb`.
const NAMED_FOLDER_COLORS: &[&str] = &[
    "default", "red", "orange", "yellow", "green", "teal", "blue", "purple", "pink", "grey",
    "gray",
];

/// `true` when `color` is safe to interpolate into a CSS `style` binding.
///
/// `DbViewer.vue` renders this value straight into a style attribute, so an
/// arbitrary string was a CSS-injection sink (F-08).
pub fn is_valid_folder_color(color: &str) -> bool {
    if color.is_empty() {
        return true; // clears the colour
    }
    if let Some(hex) = color.strip_prefix('#') {
        return hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    NAMED_FOLDER_COLORS.contains(&color.to_ascii_lowercase().as_str())
}

/// `true` when a user-supplied display name is safe to store.
///
/// Length is checked by the caller against `db::MAX_DISPLAY_NAME_LEN`; this
/// rejects control characters, which would corrupt log lines, the sidecar JSON
/// and PlayOut's own rendering.
pub fn is_valid_display_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= db::MAX_DISPLAY_NAME_LEN
        && name == name.trim()
        && !name.chars().any(|c| c.is_control())
}

/// Validate a caller-supplied retry `input_path`.
///
/// Blocking (`canonicalize`) — call it from `spawn_blocking`. A UNC path is
/// rejected outright: `exists()` on `\\host\share` makes the service open an
/// outbound SMB connection and leak an NTLM handshake to an attacker-chosen
/// host (F-08).
pub fn validate_retry_input_path(raw: &str, watch_folders: &[std::path::PathBuf]) -> Result<std::path::PathBuf, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("input_path must not be empty");
    }
    if trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
        return Err("UNC paths are not accepted");
    }
    let p = std::path::Path::new(trimmed);
    if !p.is_absolute() {
        return Err("input_path must be absolute");
    }
    let Ok(canon) = p.canonicalize() else {
        return Err("input_path could not be resolved");
    };
    let inside = |w: &std::path::PathBuf| w.canonicalize().is_ok_and(|w| canon.starts_with(w));
    if !watch_folders.iter().any(inside) {
        return Err("input_path must be inside the watch folder");
    }
    // Containment is checked on the canonical form, but the path handed back is
    // the ordinary one. `canonicalize` yields a Windows verbatim path, and a
    // retry dispatched with that spelling would store it as the job's
    // input_path -- so the adopted record would no longer match the spelling
    // the watcher uses, and `find_pending_by_input_path` would miss it (T2-4).
    // It is also the spelling FFmpeg is then invoked with.
    Ok(crate::paths::strip_verbatim_prefix(&canon))
}

/// Path extractor that accepts only a canonical UUID.
///
/// Used for every `{uuid}` and `{id}` route (job ids are v4 UUIDs too), so an
/// id can never reach a query as an arbitrary string.
pub struct AssetId(pub String);

impl<S> axum::extract::FromRequestParts<S> for AssetId
where
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let Path(raw) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| reject_bad_id("asset"))?;
        if is_canonical_uuid(&raw) {
            Ok(AssetId(raw))
        } else {
            tracing::warn!("rejected non-canonical id on {}", parts.uri.path());
            Err(reject_bad_id("asset"))
        }
    }
}

/// How long a cached `ToolchainStatus` is served before being recomputed.
const TOOLCHAIN_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// How long a cached database health result is served.
const DB_CHECK_TTL: std::time::Duration = std::time::Duration::from_secs(600);

/// A value recomputed at most once per TTL.
pub struct Cached<T> {
    inner: tokio::sync::Mutex<Option<(std::time::Instant, T)>>,
    ttl: std::time::Duration,
}

impl<T: Clone> Cached<T> {
    pub fn new(ttl: std::time::Duration) -> Self {
        Self {
            inner: tokio::sync::Mutex::new(None),
            ttl,
        }
    }

    /// Start warm, with a value computed during startup.
    pub fn seeded(ttl: std::time::Duration, value: T) -> Self {
        Self {
            inner: tokio::sync::Mutex::new(Some((std::time::Instant::now(), value))),
            ttl,
        }
    }

    /// Return whatever is cached without ever recomputing, even if stale.
    ///
    /// For `/api/health`, which PlayOut polls every 5 s and treats as the
    /// liveness signal: it must stay O(1) and side-effect free (handoff §3.5),
    /// so it never triggers a refresh.
    pub async fn peek(&self) -> Option<T> {
        self.inner.lock().await.as_ref().map(|(_, v)| v.clone())
    }

    /// Return the cached value, recomputing it via `refresh` when stale.
    ///
    /// `refresh` runs under the lock, so a burst of concurrent requests
    /// produces one recomputation, not one per request.
    pub async fn get_or_refresh<F, Fut>(&self, refresh: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = T>,
    {
        let mut slot = self.inner.lock().await;
        if let Some((at, value)) = slot.as_ref() {
            if at.elapsed() < self.ttl {
                return value.clone();
            }
        }
        let value = refresh().await;
        *slot = Some((std::time::Instant::now(), value.clone()));
        value
    }

    /// Drop the cached value so the next read recomputes.
    pub async fn invalidate(&self) {
        *self.inner.lock().await = None;
    }
}

/// Recompute the toolchain status off the async runtime.
///
/// `audit_toolchain` spawns `ffmpeg -version` and `ffprobe -version` and hashes
/// both binaries, so it is doubly unsuitable for an async handler (F-07) and
/// far too expensive to run per request: the bundled UI polls `/api/toolchain`
/// every 2 s, which was two process spawns per second per open tab (F-06).
async fn refresh_toolchain_status() -> ToolchainStatus {
    match tokio::task::spawn_blocking(|| crate::bootstrap::audit_toolchain().1).await {
        Ok(status) => status,
        Err(e) => {
            tracing::error!("toolchain audit task failed: {}", e);
            ToolchainStatus {
                ffmpeg_found: false,
                ffprobe_found: false,
                ffmpeg_version: None,
                ffprobe_version: None,
                bundled: false,
                bin_dir: String::new(),
                ffmpeg_sha256: None,
                ffprobe_sha256: None,
                ffmpeg_path: None,
            }
        }
    }
}

impl ServerState {
    /// Toolchain status, recomputed at most once per minute.
    pub async fn toolchain(&self) -> ToolchainStatus {
        self.toolchain_cache
            .get_or_refresh(refresh_toolchain_status)
            .await
    }

    /// Whether the toolchain is usable, from the cache only.
    ///
    /// Never recomputes: `/api/health` must stay cheap. The cache is seeded at
    /// startup and refreshed by `/api/toolchain` (which the UI polls) and
    /// after a successful download, so this is fresh in practice.
    pub async fn toolchain_ready(&self) -> bool {
        match self.toolchain_cache.peek().await {
            Some(s) => s.ffmpeg_found && s.ffprobe_found,
            None => self.toolchain_status.ffmpeg_found && self.toolchain_status.ffprobe_found,
        }
    }

    /// Database health, recomputed at most once per ten minutes.
    ///
    /// `PRAGMA integrity_check` walks the entire database; `quick_check` does
    /// the structural checks only, which is what a diagnostics endpoint needs
    /// and is orders of magnitude cheaper on a large registry (F-06).
    pub async fn db_health(&self) -> String {
        let pool = self.pool.clone();
        self.db_check_cache
            .get_or_refresh(|| async move {
                sqlx::query_scalar::<_, String>("PRAGMA quick_check(1)")
                    .fetch_one(&*pool)
                    .await
                    .unwrap_or_else(|e| {
                        tracing::error!("database quick_check failed: {}", e);
                        "error".to_string()
                    })
            })
            .await
    }
}

/// Routes that destroy data or stop ingest, and so require an explicit
/// confirmation header.
///
/// PlayOut already prompts the operator natively before each of these; the
/// header makes that prompt a protocol requirement rather than a client-side
/// convention, so a stray or replayed request cannot empty the library
/// (PlayOut handoff §3.7).
fn is_destructive(method: &axum::http::Method, path: &str) -> bool {
    // Strip the API prefix so v1 and v2 are handled by one table.
    let p = path
        .strip_prefix("/api/v2")
        .or_else(|| path.strip_prefix("/api"))
        .unwrap_or(path);

    match *method {
        axum::http::Method::DELETE => {
            p == "/folders/purge"
                || p == "/recycle-bin/purge"
                || (p.starts_with("/assets/") && p.ends_with("/purge"))
                || p.starts_with("/keys/")
        }
        axum::http::Method::POST => {
            matches!(
                p,
                "/recycle-bin/auto-purge"
                    | "/folders/trash"
                    | "/jobs/retry-failed"
                    | "/service/stop"
                    | "/tls/new-certificate"
            )
        }
        axum::http::Method::PUT => matches!(p, "/config" | "/notifications" | "/folders/trash"),
        _ => false,
    }
}

/// Header value that arms a destructive operation.
const CONFIRM_HEADER: &str = "x-confirm-destructive";

async fn require_confirmation(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = req.uri().path().to_string();
    if !is_destructive(req.method(), &path) {
        return next.run(req).await;
    }

    let confirmed = req
        .headers()
        .get(CONFIRM_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().eq_ignore_ascii_case("yes"))
        .unwrap_or(false);
    if !confirmed {
        return (
            StatusCode::PRECONDITION_REQUIRED,
            [(header::CONTENT_TYPE, "application/json")],
            br#"{"error":"confirmation_required"}"#.to_vec(),
        )
            .into_response();
    }

    next.run(req).await
}

/// Request fields the audit log may show. A list of what is allowed, so that a
/// field somebody adds later, or sends by mistake, stays out until it is known
/// not to be a secret.
const AUDIT_FIELDS: &[&str] = &[
    "folder_path",
    "virtual_folder",
    "target_folder",
    "fallback_to_root",
    "display_name",
    "trim_in_ms",
    "trim_out_ms",
    "rating",
    "tp",
    "color",
    "policy",
    "max_age_days",
    "input_path",
    "delete_file",
    "only_binned",
    "confirm_replaced",
    "with_uuid",
    "dry_run",
    "if_trim_does_not_fit",
    "old_name",
    "state",
    "filename",
    "size_bytes",
    "content_type",
    "folder",
    "source",
    "before",
    "after",
    "name",
    "role",
    "enabled",
    "port",
    "bind_address",
];

/// Longest value the audit log shows. The names are user text.
const AUDIT_VALUE_CHARS: usize = 200;

/// A handler's own account of what changed, for the audit line. For `PUT
/// /config` and `/notifications`: their body can hold anything, so it is not
/// quoted.
#[derive(Clone)]
pub(crate) struct AuditDetail(Arc<SavedSettings>);

impl AuditDetail {
    pub(crate) fn new(path: &'static str, changes: String) -> Self {
        Self(Arc::new(SavedSettings { path, changes: parking_lot::Mutex::new(changes) }))
    }
}

/// The settings that were saved, until the audit line of the request has them.
///
/// The save goes on when the client leaves or the request takes too long, and
/// that line is written then, without them. They get one of their own.
struct SavedSettings {
    path: &'static str,
    changes: parking_lot::Mutex<String>,
}

impl SavedSettings {
    fn take(&self) -> String {
        std::mem::take(&mut *self.changes.lock())
    }
}

impl Drop for SavedSettings {
    fn drop(&mut self) {
        let changes = self.take();
        if !changes.is_empty() {
            tracing::warn!(
                target: "audit",
                op = "PUT",
                path = self.path,
                remote_addr = "unknown",
                status = 200,
                client = "",
                detail = %format!("{changes} saved_after_the_client_left"),
                "destructive operation"
            );
        }
    }
}

/// `key=value` for the audit line. JSON quoting keeps control characters in a
/// name from forging a second line on the console.
fn audit_pair(key: &str, value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) if s.chars().count() > AUDIT_VALUE_CHARS => {
            let cut: String = s.chars().take(AUDIT_VALUE_CHARS).collect();
            format!("{key}={}...", serde_json::Value::from(cut))
        }
        v => format!("{key}={v}"),
    }
}

/// Same rule as axum's `Json`, so that no body it accepts goes unnoticed.
fn is_json_body(headers: &header::HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
        .and_then(|v| v.strip_prefix("application/").map(str::to_string))
        .is_some_and(|subtype| subtype == "json" || subtype.ends_with("+json"))
}

/// One audit line, written when it goes out of scope.
///
/// On drop, because hyper drops the whole request when the client hangs up. A
/// trim may be in the registry by then, with only its sidecar still to write,
/// and the change must not go unrecorded for want of somebody to answer.
struct AuditRecord {
    method: axum::http::Method,
    path: String,
    remote: String,
    client: String,
    detail: Vec<String>,
    destructive: bool,
    /// `None` until there is a response.
    status: Option<u16>,
}

impl Drop for AuditRecord {
    fn drop(&mut self) {
        let status = self.status.unwrap_or_else(|| {
            // 499 is what nginx logs for a client that hung up.
            let (status, cause) = if std::thread::panicking() {
                (500, "handler_panicked")
            } else {
                (499, "client_left_before_the_answer")
            };
            self.detail
                .push(format!("{cause}: may be done, in part or not at all"));
            status
        });
        let detail = self.detail.join(" ");
        // `op`, `path`, `remote_addr` and `status` are documented; the rest is
        // new.
        macro_rules! record {
            ($level:ident, $message:literal) => {
                tracing::$level!(
                    target: "audit",
                    op = %self.method,
                    path = %self.path,
                    remote_addr = %self.remote,
                    status,
                    client = %self.client,
                    detail = %detail,
                    $message
                )
            };
        }
        if self.destructive {
            record!(warn, "destructive operation");
        } else {
            record!(info, "change");
        }
    }
}

/// Longest wait for the body of a change. The body is read before the request
/// gets to `TimeoutLayer`, which would otherwise have been the limit.
const BODY_TIMEOUT: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(200)
} else {
    REQUEST_TIMEOUT
};

/// Write one line on the `audit` target for every change that reached a route.
///
/// Only destructive operations were recorded, so "who moved this trim" had no
/// answer. Those keep their message and level, which also puts them in the web
/// UI's log panel; the rest are `INFO` and go to the file only.
async fn audit_changes(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    use axum::http::Method;
    let path = req.uri().path().to_string();
    let reads = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS)
        || matches!(path.as_str(), "/api/assets/batch" | "/api/v2/assets/batch" | "/api/v2/in-use/check")
        // Every 5 s; `air_guard_changed` records the ones that change something.
        || path == "/api/v2/host-hint"
        // There can be thousands to a file; `put_ingest` records the last one.
        || is_upload_piece(req.method(), &path);
    if reads || !path.starts_with("/api/") {
        return next.run(req).await;
    }

    let method = req.method().clone();
    let destructive = is_destructive(&method, &path);
    let remote = peer_addr(&req).map_or_else(|| "unknown".to_string(), |a| a.to_string());
    let client: String = req
        .headers()
        .get(CLIENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(40)
        .collect();

    let mut detail: Vec<String> = req
        .uri()
        .query()
        .unwrap_or("")
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .filter(|(k, _)| AUDIT_FIELDS.contains(k))
        .map(|(k, v)| format!("{k}={}", v.chars().take(AUDIT_VALUE_CHARS).collect::<String>()))
        .collect();

    detail.extend(key_of(&req));

    // JSON bodies only: they are small and capped, and a future upload must not
    // be held in memory for the sake of a log line.
    let req = if is_json_body(req.headers()) {
        let (parts, body) = req.into_parts();
        let read = axum::body::to_bytes(body, MAX_BODY_BYTES);
        let bytes = match tokio::time::timeout(BODY_TIMEOUT, read).await {
            Ok(Ok(b)) => b,
            Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            Err(_) => return StatusCode::GATEWAY_TIMEOUT.into_response(),
        };
        match serde_json::from_slice(&bytes) {
            Ok(serde_json::Value::Object(map)) => detail.extend(
                AUDIT_FIELDS
                    .iter()
                    .filter_map(|k| Some((k, map.get(*k)?)))
                    .filter(|(_, v)| !v.is_object() && !v.is_array() && !v.is_null())
                    .map(|(k, v)| audit_pair(k, v)),
            ),
            Ok(serde_json::Value::Null) => {}
            _ if bytes.is_empty() => {}
            _ => detail.push("body_not_shown".into()),
        }
        axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes))
    } else {
        req
    };

    let mut record = AuditRecord {
        method,
        path: crate::play::loggable_path(&path).into_owned(),
        remote,
        client,
        detail,
        destructive,
        status: None,
    };
    let response = next.run(req).await;
    if let Some(AuditDetail(d)) = response.extensions().get() {
        record.detail.push(d.take());
    }
    record.status = Some(response.status().as_u16());
    response
}

/// For the audit line, when a key was used and not the API token.
fn key_of(req: &axum::extract::Request) -> Option<String> {
    let caller = req.extensions().get::<crate::keys::Caller>()?;
    Some(audit_pair("key", &caller.key.as_ref()?.name.as_str().into()))
}

/// Paths that stay reachable without a token.
///
/// PlayOut polls health every 5 s and treats it as the liveness signal; the web
/// UI needs it to show the status light before the operator has typed the
/// token. Both are cheap and side-effect free, so exempting them costs nothing.
fn is_auth_exempt(path: &str) -> bool {
    matches!(path, "/api/health" | "/api/v2/health")
}

/// Opened by the code that a person typed, which `pairing.rs` checks.
fn is_pair(method: &axum::http::Method, path: &str) -> bool {
    *method == axum::http::Method::POST && path == "/api/v2/pair"
}

/// Opened by the ticket in its path, which `play.rs` checks.
fn is_player(method: &axum::http::Method, path: &str) -> bool {
    use axum::http::Method;
    matches!(*method, Method::GET | Method::HEAD) && path.starts_with(crate::play::ROUTE)
}

/// The SSE streams, the only routes where a token may arrive in the URL.
fn is_event_stream(path: &str) -> bool {
    matches!(path, "/api/events" | "/api/v2/events")
}

/// Extract a presented token from `X-Api-Token`, `Authorization: Bearer …`, or
/// a `token=` query parameter.
///
/// The query parameter exists only because `EventSource` cannot set headers, so
/// the SSE stream has no other way to authenticate. The caller passes `query`
/// for those two routes and `None` everywhere else.
fn presented_token(headers: &header::HeaderMap, query: Option<&str>) -> Option<String> {
    if let Some(v) = headers.get("x-api-token").and_then(|v| v.to_str().ok()) {
        if !v.is_empty() {
            return Some(v.to_string());
        }
    }
    if let Some(v) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(rest) = v
            .strip_prefix("Bearer ")
            .or_else(|| v.strip_prefix("bearer "))
        {
            let rest = rest.trim();
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
        }
    }
    for pair in query.unwrap_or("").split('&') {
        if let Some(v) = pair.strip_prefix("token=") {
            if !v.is_empty() {
                return Some(percent_decode(v));
            }
        }
    }
    None
}

fn shown_by(req: &axum::extract::Request) -> Option<String> {
    presented_token(req.headers(), req.uri().query().filter(|_| is_event_stream(req.uri().path())))
}

/// Minimal percent-decoding for the `token=` query parameter. The token
/// alphabet is URL-safe base64, so this only has to cope with a client that
/// encoded it anyway.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Wrong tokens one address may present per window before it gets a 429.
///
/// High enough that an Aether with a mistyped token, which polls the library
/// every 30 s, keeps getting the 401 it knows how to explain.
const MAX_FAILED_ATTEMPTS: u32 = 30;
const FAILED_ATTEMPT_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

/// Addresses remembered at once. Bounds the memory a flood can use.
const MAX_TRACKED_ADDRESSES: usize = 1024;

/// Wrong tokens per client address, in fixed windows (PLAN §4.3).
///
/// It is consulted only after the token has been found wrong, so an address
/// over the limit still gets in with the right one. Otherwise a browser tab
/// with an old token would lock out the Aether on the same PC.
#[derive(Default)]
pub(crate) struct FailedAttempts {
    seen: Mutex<std::collections::HashMap<std::net::IpAddr, (std::time::Instant, u32)>>,
}

/// What one host has for itself: an address, or in IPv6 a whole /64.
pub(crate) fn one_host(ip: std::net::IpAddr) -> std::net::IpAddr {
    match ip.to_canonical() {
        std::net::IpAddr::V6(v6) => std::net::Ipv6Addr::from_bits(v6.to_bits() & (u128::MAX << 64)).into(),
        v4 => v4,
    }
}

impl FailedAttempts {
    /// Count one wrong token. `Some(wait)` when the address is over the limit,
    /// with the time until its window ends, and whether this one crossed it.
    pub(crate) fn record(
        &self,
        ip: std::net::IpAddr,
        now: std::time::Instant,
    ) -> Option<(std::time::Duration, bool)> {
        let ip = one_host(ip);
        let fresh = |start: std::time::Instant| now.duration_since(start) < FAILED_ATTEMPT_WINDOW;
        let mut seen = self.seen.lock();
        if !seen.contains_key(&ip) && seen.len() >= MAX_TRACKED_ADDRESSES {
            seen.retain(|_, (start, _)| fresh(*start));
            if seen.len() >= MAX_TRACKED_ADDRESSES {
                if let Some(oldest) = seen.iter().min_by_key(|(_, v)| v.0).map(|(k, _)| *k) {
                    seen.remove(&oldest);
                }
            }
        }
        let (start, count) = seen.entry(ip).or_insert((now, 0));
        if !fresh(*start) {
            (*start, *count) = (now, 0);
        }
        *count = count.saturating_add(1);
        (*count > MAX_FAILED_ATTEMPTS).then(|| {
            let wait = FAILED_ATTEMPT_WINDOW.saturating_sub(now.duration_since(*start));
            (wait, *count == MAX_FAILED_ATTEMPTS + 1)
        })
    }
}

/// The address a request came from, when the listener recorded it.
fn peer_addr(req: &axum::extract::Request) -> Option<std::net::SocketAddr> {
    req.extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0)
}

/// What opens `/api/**`: the token this run started with, and the keys.
struct Auth {
    token: String,
    failed: FailedAttempts,
    keys: crate::keys::Keys,
    pool: Arc<SqlitePool>,
}

impl Auth {
    /// `None` for somebody who may not come in.
    async fn caller(&self, shown: Option<&str>) -> Result<Option<crate::keys::Caller>, sqlx::Error> {
        use crate::keys::{Caller, PREFIX};
        // Before the keys, so that it opens the door whatever the database does.
        if !self.token.is_empty() && shown.is_some_and(|t| crate::config::tokens_match(&self.token, t)) {
            return Ok(Some(Caller::ADMIN));
        }
        match shown {
            // Also where no token is set: a key that was taken back says so. An
            // old token there is let through, as it always was.
            Some(key) if key.starts_with(PREFIX) => {
                let key = self.keys.find(&self.pool, key).await?;
                Ok(key.and_then(|key| Some(Caller { role: key.role?, key: Some(key) })))
            }
            _ => Ok(self.token.is_empty().then_some(Caller::ADMIN)),
        }
    }

    /// Whether the request brings a token or a key that holds. Not whether it
    /// may come in: without a token everybody on this computer may.
    async fn holds(&self, shown: Option<String>) -> bool {
        let Some(shown) = shown else { return false };
        let caller = self.caller(Some(&shown)).await;
        caller.is_ok_and(|c| c.is_some_and(|c| c.key.is_some() || !self.token.is_empty()))
    }
}

/// Require `server.api_token`, or a key whose role is enough, on every
/// `/api/**` request except the health endpoints.
///
/// Without this, any LAN host (and, before T0-2, any web page the operator had
/// open) could drive every mutating route with no credentials at all — config
/// takeover, library purge, service stop (F-02).
async fn require_token(
    auth: Arc<Auth>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = req.uri().path();
    if !path.starts_with("/api/") || is_auth_exempt(path) || is_player(req.method(), path) || is_pair(req.method(), path) {
        return next.run(req).await;
    }

    let provided = shown_by(&req);
    let caller = match auth.caller(provided.as_deref()).await {
        Ok(caller) => caller,
        Err(e) => {
            tracing::error!("could not read the API keys: {}", e);
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({ "error": "database_unavailable" })),
            )
                .into_response();
        }
    };
    let Some(caller) = caller else {
        // A request without a token guesses nothing: it is a tab from before
        // the token was set, and it needs the 401 to know what to ask for.
        let over_limit = provided
            .and(peer_addr(&req))
            .and_then(|peer| Some((peer, auth.failed.record(peer.ip(), std::time::Instant::now())?)));
        if let Some((peer, (wait, first))) = over_limit {
            // Once per window: the point is to stop the flood, not to log it.
            if first {
                tracing::warn!("too many wrong API tokens from {}", peer.ip());
            }
            let secs = wait.as_secs() + 1;
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, secs.min(FAILED_ATTEMPT_WINDOW.as_secs()).to_string())],
                Json(serde_json::json!({
                    "error": "too_many_failed_attempts",
                    "message": "Too many requests with a wrong API token from this address. \
                                The right token is accepted at any time.",
                })),
            )
                .into_response();
        }
        // Never log the presented value.
        tracing::warn!("rejected unauthenticated request to {}", crate::play::loggable_path(path));
        return unauthorized();
    };
    run_as(caller, req, next).await
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::CONTENT_TYPE, "application/json")],
        br#"{"error":"unauthorized"}"#.to_vec(),
    )
        .into_response()
}

/// The request of somebody who may come in: only what the role allows, and not
/// for longer than the key lasts.
async fn run_as(
    caller: crate::keys::Caller,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use crate::keys::{needed, UntilTakenBack};
    let Some(key) = caller.key.clone() else {
        req.extensions_mut().insert(caller);
        return next.run(req).await;
    };
    // No route, no harm: the fallback says that there is nothing here, which is
    // how a client learns what an older service does not have.
    let route = req.extensions().get::<axum::extract::MatchedPath>();
    if let Some(needs) = route.map(|r| needed(req.method(), r.as_str())).filter(|needs| caller.role < *needs) {
        let path = crate::play::loggable_path(req.uri().path());
        tracing::warn!("the key {:?} may not {} {}", key.name, req.method(), path);
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "role_not_allowed", "role": caller.role.as_str(), "needs": needs.as_str(),
            })),
        )
            .into_response();
    }
    req.extensions_mut().insert(caller);
    let (parts, body) = req.into_parts();
    let (body, broke_off) = UntilTakenBack::watched(body, &key);
    let answer = next.run(axum::extract::Request::from_parts(parts, body)).await;
    if broke_off.load(std::sync::atomic::Ordering::Relaxed) {
        // Whoever read it saw only that it ended early.
        return unauthorized();
    }
    // An answer of a known length is there already. One without is a stream.
    use axum::body::HttpBody;
    if answer.body().size_hint().exact().is_some() {
        return answer;
    }
    answer.map(|body| UntilTakenBack::wrap(body, &key))
}

/// Browser origins permitted by CORS.
///
/// The bundled SPA is same-origin and needs no CORS at all; PlayOut talks from
/// a Rust `reqwest` client and sends no `Origin`. This list exists only for
/// developers running the Vue dev server, so it stays as small as possible
/// (F-02: `CorsLayer::permissive()` let any web page the operator opened drive
/// every mutating route).
fn allowed_origin_list(port: u16, extra: &[String]) -> Vec<String> {
    let mut out = vec![
        format!("http://127.0.0.1:{}", port),
        format!("http://localhost:{}", port),
        format!("http://[::1]:{}", port),
    ];
    for o in extra {
        let o = o.trim().trim_end_matches('/').to_string();
        if !o.is_empty() && !out.contains(&o) {
            out.push(o);
        }
    }
    out
}

fn build_cors(origins: &[String]) -> CorsLayer {
    let parsed: Vec<header::HeaderValue> = origins
        .iter()
        .filter_map(|o| match o.parse::<header::HeaderValue>() {
            Ok(v) => Some(v),
            Err(_) => {
                tracing::warn!("ignoring unparseable allowed origin '{}'", o);
                None
            }
        })
        .collect();
    CorsLayer::new()
        .allow_origin(parsed)
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::PUT,
            axum::http::Method::DELETE,
            axum::http::Method::OPTIONS,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::HeaderName::from_static("x-api-token"),
            header::HeaderName::from_static("x-confirm-destructive"),
            header::HeaderName::from_static(CLIENT_HEADER),
        ])
}

/// Header our own browser client puts on every request.
const CLIENT_HEADER: &str = "x-aether-client";

pub(crate) fn is_named_client(headers: &axum::http::HeaderMap) -> bool {
    headers.get(CLIENT_HEADER).is_some_and(|v| !v.as_bytes().trim_ascii().is_empty())
}

/// Refuse a change that a browser sent on behalf of some other page (PLAN §4.3).
///
/// With no token set, any page the operator has open could POST to loopback: a
/// form or a `no-cors` fetch needs no preflight. A custom header does need one,
/// and CORS grants it only to our own origins, so its presence proves where the
/// request came from.
///
/// Only requests that carry `Origin` or `Sec-Fetch-Site` are asked, because
/// only browsers send those. Aether and scripts pass as before. Never decide
/// this from `User-Agent`: PowerShell calls itself Mozilla.
async fn require_client_header(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use axum::http::Method;
    let headers = req.headers();
    let read_only = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    let from_browser =
        headers.contains_key(header::ORIGIN) || headers.contains_key("sec-fetch-site");
    let named = is_named_client(headers);
    if read_only || !from_browser || named {
        return next.run(req).await;
    }
    tracing::warn!(
        "rejected {} {} from a browser without the X-Aether-Client header",
        req.method(),
        crate::play::loggable_path(req.uri().path())
    );
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({
            "error": "client_header_required",
            "message": "A web page may change things here only with the X-Aether-Client header. \
                        If this is the PlayoutTranscode page itself, reload it.",
        })),
    )
        .into_response()
}

/// The host name in a `Host` header value and its port, if it has one.
///
/// `None` when the value is not a well-formed host. IPv6 literals come back
/// without their brackets.
fn split_host_header(host: &str) -> Option<(&str, Option<u16>)> {
    let host = host.trim();
    let (name, port) = if let Some(rest) = host.strip_prefix('[') {
        let (inner, tail) = rest.split_once(']')?;
        inner.parse::<std::net::Ipv6Addr>().ok()?;
        match tail.strip_prefix(':') {
            Some(p) => (inner, Some(p)),
            None if tail.is_empty() => (inner, None),
            None => return None,
        }
    } else {
        match host.rsplit_once(':') {
            Some((n, p)) => (n, Some(p)),
            None => (host, None),
        }
    };
    let port = match port {
        Some(p) => Some(p.parse::<u16>().ok()?),
        None => None,
    };
    Some((name, port))
}

/// Case and a trailing dot do not make a different host name.
fn normalize_host_name(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

/// A computer name as clients send it in `Host`.
///
/// Windows allows a Greek computer name, but on the wire it is the `xn--` form,
/// and comparing the two would make the service refuse its own name.
fn host_name_on_the_wire(name: &str) -> String {
    let name = normalize_host_name(name);
    if name.is_ascii() {
        return name;
    }
    reqwest::Url::parse(&format!("http://{name}/"))
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or(name)
}

/// Which `Host` headers the service answers to.
struct HostRules {
    port: u16,
    loopback_only: bool,
    /// Normalised: `server.allowed_hosts`, plus this computer's own names when
    /// the service is on the network.
    names: Vec<String>,
}

impl HostRules {
    fn new(port: u16, bind_address: &str, allowed_hosts: &[String]) -> Self {
        let loopback_only = crate::config::is_loopback_bind(bind_address);
        let mut names: Vec<String> = allowed_hosts
            .iter()
            .map(|h| normalize_host_name(h.trim()))
            .filter(|h| !h.is_empty())
            .collect();
        if !loopback_only {
            names.extend(own_host_names());
        }
        Self {
            port,
            loopback_only,
            names,
        }
    }

    fn accepts(&self, host: &str) -> bool {
        let Some((name, port)) = split_host_header(host) else {
            return false;
        };
        let name = normalize_host_name(name);
        // A listed name may sit behind a proxy or a forwarded port, so its port
        // is not compared.
        if self.names.contains(&name) {
            return true;
        }
        let ip = name.parse::<std::net::IpAddr>().ok();
        let loopback = name == "localhost" || ip.is_some_and(|ip| ip.is_loopback());
        if self.loopback_only {
            loopback && port.is_none_or(|p| p == self.port)
        } else {
            // An address cannot be rebound: only a name is looked up in a DNS
            // somebody else controls.
            loopback || ip.is_some()
        }
    }
}

/// The names other computers know this one by, normalised.
///
/// The NetBIOS name (cut at 15 characters), the DNS host name, that name under
/// `.local` (mDNS, never answered by public DNS) and the domain-qualified one.
pub fn own_host_names() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |name: String| {
        let name = host_name_on_the_wire(name.trim());
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    };
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{
            ComputerNameDnsFullyQualified, ComputerNameDnsHostname, ComputerNameNetBIOS,
            GetComputerNameExW,
        };
        for kind in [
            ComputerNameNetBIOS,
            ComputerNameDnsHostname,
            ComputerNameDnsFullyQualified,
        ] {
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            // SAFETY: `len` announces the buffer's real size; on success it
            // comes back as the length written, without the NUL.
            if unsafe { GetComputerNameExW(kind, buf.as_mut_ptr(), &mut len) } != 0 {
                let name = String::from_utf16_lossy(&buf[..len as usize]);
                if kind == ComputerNameDnsHostname && !name.is_empty() {
                    add(format!("{name}.local"));
                }
                add(name);
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(name) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
            add(format!("{}.local", name.trim()));
            add(name);
        }
    }
    out
}

/// Reject DNS rebinding.
///
/// An attacker-controlled name that resolves to this computer would otherwise
/// let a web page reach the API as a same-origin request, bypassing CORS and
/// the client header entirely. Loopback binds had this check; a service on the
/// network, which is easier to reach that way, did not.
async fn host_guard(
    rules: Arc<HostRules>,
    auth: Arc<Auth>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    // No header at all is not a browser. One that cannot be read as text is
    // refused like any other unknown name.
    let host = req
        .headers()
        .get(header::HOST)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .unwrap_or_default();
    let mut accepted = host.is_empty() || rules.accepts(&host);
    // A page of somebody else has no key. So over the encrypted port one that
    // holds is enough, by whatever name a domain has for this computer.
    // Whoever pairs has none yet, and has to show the header that such a page
    // cannot send.
    if !accepted && req.extensions().get::<crate::tls::Encrypted>().is_some() {
        accepted = is_pair(req.method(), req.uri().path()) || auth.holds(shown_by(&req)).await;
    }
    if !accepted {
        tracing::warn!(
            "rejected a request for host {:?}; add the name to server.allowed_hosts if it is yours",
            host
        );
        let name = split_host_header(&host).map_or(host.as_str(), |(name, _)| name);
        return (
            StatusCode::MISDIRECTED_REQUEST,
            Json(serde_json::json!({
                "error": "misdirected_request",
                "message": format!(
                    "This service does not answer to the name '{name}'. Use the computer's IP \
                     address, or add the name to allowed_hosts under [server] in config.toml and \
                     restart the service."
                ),
            })),
        )
            .into_response();
    }
    next.run(req).await
}

/// Resolve a request path against the SPA root without ever escaping it.
///
/// Axum does not normalise dot segments, and `PathBuf::join` with an absolute
/// or drive-qualified component *replaces* the base on Windows. Both make the
/// naive `root.join(uri.path())` an arbitrary file read (F-01). We therefore
/// rebuild the path from scratch, accepting only plain, non-dot segments.
fn safe_join(root: &std::path::Path, request_path: &str) -> Option<std::path::PathBuf> {
    let mut out = root.to_path_buf();
    let mut segments = 0usize;
    for raw in request_path.split(['/', '\\']) {
        if raw.is_empty() || raw == "." {
            continue;
        }
        if raw == ".." {
            return None;
        }
        // Reject anything that is not a single plain file/dir name: drive
        // letters (`C:`), UNC fragments, NTFS alternate data streams, and any
        // component the OS would interpret as a root or prefix.
        if raw.contains(':') || raw.contains('\0') {
            return None;
        }
        let mut comps = std::path::Path::new(raw).components();
        match (comps.next(), comps.next()) {
            (Some(std::path::Component::Normal(c)), None) => out.push(c),
            _ => return None,
        }
        segments += 1;
        if segments > 32 {
            return None;
        }
    }
    Some(out)
}

fn content_type_for(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("js") | Some("mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("html") => "text/html; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("map") => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// A Vite build emits `assets/<name>-<8-char content hash>.<ext>`. The hash
/// changes whenever the bytes change, so such a file may be cached forever;
/// everything else (index.html above all) must be revalidated or a deploy is
/// invisible until the operator hard-reloads.
fn is_content_hashed_asset(path: &std::path::Path, request_path: &str) -> bool {
    if !request_path.starts_with("/assets/") {
        return false;
    }
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let Some((_, hash)) = stem.rsplit_once('-') else {
        return false;
    };
    hash.len() == 8
        && hash
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// A weak validator built from the two things a static file handler can learn
/// without reading the file. It never contains a filesystem path (F-09).
fn etag_for(meta: &std::fs::Metadata) -> Option<String> {
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis();
    Some(format!("W/\"{:x}-{:x}\"", meta.len(), mtime))
}

fn if_none_match_matches(headers: &header::HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == "*" || v.split(',').any(|c| c.trim() == etag))
}

async fn serve_index(web_ui_dir: &std::path::Path) -> Response {
    match tokio::fs::read(web_ui_dir.join("index.html")).await {
        Ok(content) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            content,
        )
            .into_response(),
        Err(_) => {
            tracing::warn!(
                "SPA index.html missing under {}; run `cd web-ui && npm install && npm run build`",
                web_ui_dir.display()
            );
            (
                StatusCode::NOT_FOUND,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                b"web UI not built".to_vec(),
            )
                .into_response()
        }
    }
}

/// A missing file under `/assets/` is a build or deploy fault, not an SPA
/// route: answering it with index.html produced a 200 of HTML where the
/// browser expected a script, which is both a wasted request and a misleading
/// success. The body stays the fixed string -- no path ever reaches it (F-09).
fn static_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        b"not found".to_vec(),
    )
        .into_response()
}

/// Does `Accept-Encoding` list this coding with a non-zero q-value?
fn accepts_encoding(headers: &header::HeaderMap, coding: &str) -> bool {
    let Some(value) = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    value.split(',').any(|part| {
        let mut bits = part.split(';');
        let name = bits.next().unwrap_or("").trim();
        if !name.eq_ignore_ascii_case(coding) && name != "*" {
            return false;
        }
        // `br;q=0` is an explicit refusal, not an offer.
        !bits.any(|p| p.trim().eq_ignore_ascii_case("q=0"))
    })
}

/// Pick the precompressed sibling to serve, if the build produced one and the
/// client will take it.
///
/// The sibling path is built by appending to the path `safe_join` already
/// validated -- never from anything in the request -- so this cannot widen
/// what is reachable (F-01).
async fn precompressed_sibling(
    file_path: &std::path::Path,
    headers: &header::HeaderMap,
) -> Option<(std::path::PathBuf, std::fs::Metadata, &'static str)> {
    for (suffix, coding) in [("br", "br"), ("gz", "gzip")] {
        if !accepts_encoding(headers, coding) {
            continue;
        }
        let mut candidate = file_path.as_os_str().to_os_string();
        candidate.push(".");
        candidate.push(suffix);
        let candidate = std::path::PathBuf::from(candidate);
        if let Ok(meta) = tokio::fs::metadata(&candidate).await {
            if meta.is_file() {
                return Some((candidate, meta, coding));
            }
        }
    }
    None
}

/// What the page may load. Its bundle has one script, in a file; Vue writes
/// `style` attributes; the previews come as `blob:`.
const PAGE_CSP: &str = "default-src 'self'; img-src 'self' blob: data:; media-src 'self' blob:; \
                        style-src 'self' 'unsafe-inline'; connect-src 'self'; object-src 'none'; \
                        base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// [`serve_spa`], with the headers that belong to a page on every HTML answer.
async fn serve_page(uri: Uri, headers: header::HeaderMap, state: State<ServerState>) -> Response {
    let mut response = serve_spa(uri, headers, state).await;
    let h = response.headers_mut();
    if h.get(header::CONTENT_TYPE).is_some_and(|t| t.as_bytes().starts_with(b"text/html")) {
        h.insert(header::CONTENT_SECURITY_POLICY, header::HeaderValue::from_static(PAGE_CSP));
        h.insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
        h.insert(header::REFERRER_POLICY, header::HeaderValue::from_static("no-referrer"));
    }
    response
}

async fn serve_spa(
    uri: Uri,
    headers: header::HeaderMap,
    State(state): State<ServerState>,
) -> Response {
    let request_path = uri.path();
    let Some(file_path) = safe_join(state.web_ui_dir.as_path(), request_path) else {
        tracing::warn!("rejected SPA path traversal attempt: {}", crate::play::loggable_path(request_path));
        return serve_index(state.web_ui_dir.as_path()).await;
    };

    if file_path == *state.web_ui_dir.as_path() {
        return serve_index(state.web_ui_dir.as_path()).await;
    }

    // One metadata call decides 404 vs 304 vs read, so the common revalidation
    // case never reads the file at all.
    let meta = match tokio::fs::metadata(&file_path).await {
        Ok(m) if m.is_file() => m,
        _ => {
            // Anything that is clearly a static asset gets an honest 404;
            // everything else is an SPA route and still falls back to index.
            if request_path.starts_with("/assets/")
                || request_path == "/favicon.svg"
                || request_path == "/favicon.ico"
            {
                return static_not_found();
            }
            return serve_index(state.web_ui_dir.as_path()).await;
        }
    };

    let immutable = is_content_hashed_asset(&file_path, request_path);
    let cache_control = if immutable {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };

    // The content type is always the *original* file's; only the bytes change.
    let content_type = content_type_for(&file_path);
    let (read_path, meta, encoding) = match precompressed_sibling(&file_path, &headers).await {
        Some((path, meta, coding)) => (path, meta, Some(coding)),
        None => (file_path, meta, None),
    };

    // The validator describes the bytes actually sent, so a client that
    // switches encodings revalidates rather than reusing the wrong body.
    let etag = etag_for(&meta);

    if let Some(etag) = etag.as_deref() {
        if if_none_match_matches(&headers, etag) {
            let mut response = (
                StatusCode::NOT_MODIFIED,
                [
                    (header::CACHE_CONTROL, cache_control),
                    (header::ETAG, etag),
                    (header::VARY, "Accept-Encoding"),
                ],
            )
                .into_response();
            if let Some(encoding) = encoding {
                response
                    .headers_mut()
                    .insert(header::CONTENT_ENCODING, header::HeaderValue::from_static(encoding));
            }
            return response;
        }
    }

    match tokio::fs::read(&read_path).await {
        Ok(content) => {
            let mut response = (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, content_type),
                    (header::CACHE_CONTROL, cache_control),
                    (header::VARY, "Accept-Encoding"),
                ],
                content,
            )
                .into_response();
            if let Some(etag) = etag.and_then(|e| header::HeaderValue::from_str(&e).ok()) {
                response.headers_mut().insert(header::ETAG, etag);
            }
            if let Some(encoding) = encoding {
                response
                    .headers_mut()
                    .insert(header::CONTENT_ENCODING, header::HeaderValue::from_static(encoding));
            }
            response
        }
        // Raced with a rebuild between metadata and read: fall back as before.
        Err(_) => serve_index(state.web_ui_dir.as_path()).await,
    }
}

/// Health answers without a token, so it says that something is wrong and where
/// to read about it. The reason itself names folders; it is `start_error` in
/// `/service/status`.
fn ingest_error(handle: &ServiceHandle) -> Option<&'static str> {
    handle.start_error().map(|_| {
        if handle.is_waiting_for_folder() {
            "Ingest is waiting for a folder that does not answer, and starts by itself when it \
             does. Which one is in the web UI and in the service log."
        } else {
            "Ingest did not start. The reason is in the web UI and in the service log."
        }
    })
}

async fn health(State(state): State<ServerState>) -> Json<serde_json::Value> {
    let uptime_ms = state.started_at.elapsed().as_millis() as u64;
    let toolchain_ready = state.toolchain_ready().await;
    Json(serde_json::json!({
        "status": "ok",
        "service": "PlayoutTranscode",
        "version": env!("CARGO_PKG_VERSION"),
        "toolchain_ready": toolchain_ready,
        "service_running": state.service_handle.is_running(),
        "ingest_error": ingest_error(&state.service_handle),
        "air_guard": state.service_handle.air_guard.status(),
        "queue": queue_status(&state),
        "previews": state.service_handle.previews_status(),
        "uptime_ms": uptime_ms,
    }))
}

async fn health_v2(State(state): State<ServerState>) -> impl IntoResponse {
    let uptime_secs = state.started_at.elapsed().as_secs();
    let toolchain_ready = state.toolchain_ready().await;
    Json(serde_json::json!({
        "status": "ok",
        "service": "PlayoutTranscode",
        "api_version": "2.0.0",
        "version": env!("CARGO_PKG_VERSION"),
        "toolchain_ready": toolchain_ready,
        "service_running": state.service_handle.is_running(),
        "ingest_error": ingest_error(&state.service_handle),
        "air_guard": state.service_handle.air_guard.status(),
        "queue": queue_status(&state),
        "previews": state.service_handle.previews_status(),
        "uptime_secs": uptime_secs,
    }))
}

async fn get_profiles_v2() -> impl IntoResponse {
    Json(crate::profiles::get_standard_broadcast_profiles())
}

async fn get_job_v2(State(state): State<ServerState>, AssetId(id): AssetId) -> impl IntoResponse {
    if let Some(job) = state.jobs.get(&id) {
        Json(job).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "Job not found"})),
        )
            .into_response()
    }
}

async fn get_metrics_v2(State(state): State<ServerState>) -> impl IntoResponse {
    let all = state.jobs.all();
    let pending = all.iter().filter(|j| j.state == JobState::Pending).count();
    let active = all
        .iter()
        .filter(|j| j.state == JobState::Processing)
        .count();
    let completed = all
        .iter()
        .filter(|j| j.state == JobState::Completed)
        .count();
    let failed = all.iter().filter(|j| j.state == JobState::Failed).count();
    let uptime_secs = state.started_at.elapsed().as_secs();

    Json(serde_json::json!({
        "jobs": {
            "pending": pending,
            "active": active,
            "completed": completed,
            "failed": failed,
            "total": all.len(),
        },
        "system": {
            "uptime_secs": uptime_secs,
            "active_pids": state.service_handle.active_pids_count(),
            "service_running": state.service_handle.is_running(),
        }
    }))
}

async fn get_diagnostics(State(state): State<ServerState>) -> impl IntoResponse {
    let tool_status = state.toolchain().await;
    let config = state.config.lock().clone();
    let uptime_secs = state.started_at.elapsed().as_secs();
    let all_jobs = state.jobs.all();
    let db_ok = state.db_health().await;

    // T-1c / T-4. A migration that corrects the number the station's trim
    // behaviour hangs on, and a reconcile that decides whether an asset can be
    // played at all, both have to be visible from outside the process. "The
    // binary is fixed" and "the registry is fixed" are different facts.
    let keyframe_backfill = crate::processor::keyframe_backfill_report();
    let missing_assets = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM media_assets WHERE status = 'missing' AND deleted_at IS NULL",
    )
    .fetch_one(&*state.pool)
    .await
    .unwrap_or(-1);

    // Media the service has stopped retrying because the same bytes under the
    // same settings already failed. Visible so that "nothing is happening to my
    // file" has an answer that is not "the watcher is broken".
    //
    // W-5. An operator-cleared verdict is not held back -- it keeps a non-NULL
    // marker only so it stays out of the legacy lookup -- so it is not counted.
    // Same definition as `db::is_retry_suppressed`, the badge's source.
    let permanently_failed_assets = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM media_assets
         WHERE status = 'error' AND qc_verdict_key IS NOT NULL AND qc_verdict_key <> ?1
           AND deleted_at IS NULL",
    )
    .bind(db::QC_VERDICT_CLEARED)
    .fetch_one(&*state.pool)
    .await
    .unwrap_or(-1);

    // W-5. `ready` assets with no keyframe evidence: published before T-7 made
    // an empty scan blocking, and the backfill's re-scan has not succeeded
    // since. Reported, not demoted -- `keyframe_scan_failed` is environmental,
    // and a startup ffprobe hiccup must not pull assets that are already in
    // rundowns off air. Non-zero is a reason to look, not an outage.
    let unverified_keyframe_assets = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM media_assets
         WHERE status = 'ready' AND deleted_at IS NULL
           AND keyframe_offsets_json IN ('[]', '')",
    )
    .fetch_one(&*state.pool)
    .await
    .unwrap_or(-1);

    Json(serde_json::json!({
        "service": {
            "name": "PlayoutTranscode",
            "version": env!("CARGO_PKG_VERSION"),
            "api_version": "2.0.0",
            "running": state.service_handle.is_running(),
            "state": state.service_handle.state().as_str(),
            "uptime_secs": uptime_secs,
            "active_pids": state.service_handle.active_pids_count(),
        },
        "toolchain": tool_status,
        "database": {
            "integrity": db_ok,
        },
        "system": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "logical_cores": crate::config::available_logical_cores(),
            // Where config, the registry, logs and the toolchain actually live
            // (T2-2). Support cannot ask for the right files without it.
            "data_dir": crate::paths::data_dir().to_string_lossy(),
        },
        "keyframe_backfill": keyframe_backfill,
        "metrics": {
            // -1 means the count could not be read, not "none missing".
            "missing_assets": missing_assets,
            "permanently_failed_assets": permanently_failed_assets,
            "unverified_keyframe_assets": unverified_keyframe_assets,
            "pending_jobs": all_jobs.iter().filter(|j| j.state == JobState::Pending).count(),
            "active_jobs": all_jobs.iter().filter(|j| j.state == JobState::Processing).count(),
            "completed_jobs": all_jobs.iter().filter(|j| j.state == JobState::Completed).count(),
            "failed_jobs": all_jobs.iter().filter(|j| j.state == JobState::Failed).count(),
            "total_jobs": all_jobs.len(),
        },
        "config_summary": {
            "watch_folder": config.paths.watch_folder,
            "target_folder": config.paths.target_folder,
            "max_concurrency": config.ingestion.max_concurrency,
            "preset": config.encoding.preset,
            // The *effective* mode: with no `[audio_policy]` section that is
            // EBU R128 now, not the "legacy" this used to report.
            "audio_mode": format!("{:?}", config.effective_audio_policy().mode),
        }
    }))
}

/// Which finished jobs a bulk dismiss should clear.
#[derive(Debug, Deserialize, Default)]
struct DismissQuery {
    /// Comma-separated job states: `failed`, `completed`, `cancelled`.
    /// Defaults to `failed`, which is the clogged one.
    state: Option<String>,
}

/// Take one finished job off the queue.
///
/// Dismissing a job is about the *record*, not the media: the asset row, the
/// mezzanine and the source file are all untouched. A job that is still pending
/// or running is refused with 409 — cancel it first, so an encoder is never
/// left running with nothing tracking it.
async fn delete_job(
    State(state): State<ServerState>,
    AssetId(id): AssetId,
) -> impl IntoResponse {
    match state.jobs.dismiss(&id) {
        Ok(job) => {
            if let Err(e) = crate::db::delete_durable_job(&state.pool, &id).await {
                // The record is already gone from the live queue, so the
                // operator's screen is clean either way; say so rather than
                // failing a request that visibly worked.
                tracing::warn!("Job {} dismissed but its durable row remains: {}", id, e);
            }
            state.jobs.broadcast(
                "job_removed",
                &serde_json::json!({ "ids": [&id] }).to_string(),
            );
            (
                StatusCode::OK,
                Json(serde_json::json!({ "dismissed": 1, "id": id, "state": job.state })),
            )
                .into_response()
        }
        Err(crate::jobs::DismissError::NotFound) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "job not found"})),
        )
            .into_response(),
        Err(crate::jobs::DismissError::StillActive) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "job is still running",
                "detail": "Cancel it first; a running encode must not lose the record tracking it."
            })),
        )
            .into_response(),
    }
}

/// Clear every finished job in the requested states — by default, the failed
/// ones. Running and pending jobs are never touched.
async fn delete_finished_jobs(
    State(state): State<ServerState>,
    Query(q): Query<DismissQuery>,
) -> impl IntoResponse {
    let wanted = q.state.unwrap_or_else(|| "failed".to_string());
    let mut states = Vec::new();
    for token in wanted.split(',').map(|t| t.trim().to_ascii_lowercase()) {
        match token.as_str() {
            "failed" => states.push(JobState::Failed),
            "completed" => states.push(JobState::Completed),
            "cancelled" | "canceled" => states.push(JobState::Cancelled),
            "" => {}
            other => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(serde_json::json!({
                        "error": format!("unknown job state '{}'", other),
                        "detail": "expected any of: failed, completed, cancelled"
                    })),
                )
                    .into_response()
            }
        }
    }
    if states.is_empty() {
        states.push(JobState::Failed);
    }

    let ids = state.jobs.dismiss_all(&states);
    if let Err(e) = crate::db::delete_durable_jobs(&state.pool, &ids).await {
        tracing::warn!("{} job(s) dismissed but their durable rows remain: {}", ids.len(), e);
    }
    if !ids.is_empty() {
        state
            .jobs
            .broadcast("job_removed", &serde_json::json!({ "ids": ids }).to_string());
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({ "dismissed": ids.len(), "ids": ids })),
    )
        .into_response()
}

/// `?limit=&offset=` of a list that is returned whole when neither is given.
///
/// A value that is not a number counts as not given, as in `list_assets`.
fn page_params(params: &std::collections::HashMap<String, String>) -> (Option<i64>, i64) {
    let number = |key: &str| params.get(key).and_then(|v| v.parse::<i64>().ok());
    (
        number("limit").map(|n| db::clamp_asset_limit(Some(n))),
        number("offset").unwrap_or(0).max(0),
    )
}

type PageQuery = Query<std::collections::HashMap<String, String>>;

/// The total goes in a header, so the body stays the array it always was.
fn job_page(jobs: Vec<crate::jobs::JobRecord>, params: &PageQuery) -> Response {
    let (limit, offset) = page_params(params);
    let total = jobs.len();
    let page: Vec<_> = jobs
        .into_iter()
        .skip(offset as usize)
        .take(limit.map_or(usize::MAX, |n| n as usize))
        .collect();
    ([("X-Total-Count", total.to_string())], Json(page)).into_response()
}

async fn list_jobs(State(state): State<ServerState>, params: PageQuery) -> Response {
    job_page(state.jobs.all_recent(), &params)
}

async fn list_active_jobs(State(state): State<ServerState>, params: PageQuery) -> Response {
    job_page(state.jobs.active(), &params)
}

async fn list_completed_jobs(State(state): State<ServerState>, params: PageQuery) -> Response {
    job_page(state.jobs.completed(), &params)
}

async fn list_failed_jobs(State(state): State<ServerState>, params: PageQuery) -> Response {
    job_page(state.jobs.failed(), &params)
}

async fn list_pending_jobs(State(state): State<ServerState>, params: PageQuery) -> Response {
    job_page(state.jobs.pending(), &params)
}

async fn get_config(State(state): State<ServerState>) -> Json<serde_json::Value> {
    let running = &state.running;
    let config = state.config.lock();
    let max_concurrency = config.ingestion.max_concurrency;
    let per_encode_threads = config
        .encoding
        .effective_threads_per_encode(max_concurrency);
    let total_threads = config.encoding.effective_total_threads(max_concurrency);
    let available_cores = crate::config::available_logical_cores();

    let effective_audio = config.effective_audio_policy();
    let effective_validation = config.effective_validation_policy();
    let effective_storage = config.effective_storage_policy();
    let effective_retry = config.effective_retry_policy();
    let effective_toolchain = config.effective_toolchain_policy();

    Json(serde_json::json!({
        "version": config.version,
        "paths": {
            "watch_folder": config.paths.watch_folder,
            "target_folder": config.paths.target_folder,
            "input_folders": config.input_folders,
        },
        "server": {
            "web_port": config.server.web_port,
            "bind_address": config.server.bind_address,
            "allowed_origins": config.server.allowed_origins,
            "allowed_hosts": config.server.allowed_hosts,
            // Never echo the token itself.
            "api_token_set": !config.server.api_token.is_empty(),
            // Saved, and not what this process was started with.
            "restart_needed": config.server != running.server || config.logging != running.logging,
            "running": { "web_port": running.port, "bind_address": running.bind_address },
        },
        "encoding": {
            "preset": config.encoding.preset,
            "ffmpeg_threads": config.encoding.ffmpeg_threads,
            "cpu_cores": config.encoding.cpu_cores,
            "audio_codec": config.encoding.audio_codec,
            "audio_bitrate": config.encoding.audio_bitrate,
            "tune": config.encoding.tune,
            "probesize": config.encoding.probesize,
            "analyzeduration": config.encoding.analyzeduration,
            "copy_conforming_video": config.encoding.copy_conforming_video,
            "hardware_encoder": config.encoding.hardware_encoder,
            "hardware_without_aether": config.encoding.hardware_without_aether,
            // Read-only derived values for the config UI:
            "effective_threads_per_encode": per_encode_threads,
            "effective_total_threads": total_threads,
        },
        "profiles": {
            "a": {
                "enabled": config.profile_a.enabled,
                "crf": config.profile_a.crf,
                "maxrate": config.profile_a.maxrate,
                "bufsize": config.profile_a.bufsize,
            },
            "b": {
                "enabled": config.profile_b.enabled,
                "crf": config.profile_b.crf,
                "maxrate": config.profile_b.maxrate,
                "bufsize": config.profile_b.bufsize,
            },
            "c": {
                "enabled": config.profile_c.enabled,
                "crf": config.profile_c.crf,
                "maxrate": config.profile_c.maxrate,
                "bufsize": config.profile_c.bufsize,
            },
        },
        "ingestion": {
            "settle_secs": config.ingestion.settle_secs,
            "poll_secs": config.ingestion.poll_secs,
            "max_concurrency": config.ingestion.max_concurrency,
            "stable_polls_min": config.ingestion.stable_polls_min,
            "retry_policy": config.ingestion.retry_policy,
            "auto_retry_on_start": config.ingestion.auto_retry_on_start,
            "max_attempts": config.ingestion.max_attempts,
            "retry_delay_ms": config.ingestion.retry_delay_ms,
            "clean_source_after_success": config.ingestion.clean_source_after_success,
            "include_extensions": config.ingestion.include_extensions,
            "exclude_extensions": config.ingestion.exclude_extensions,
            "upload_max_gb": config.ingestion.upload_max_gb,
            "replace_file": config.ingestion.replace_file,
        },
        "logging": {
            "level": config.logging.level,
            "retain_days": config.logging.retain_days,
        },
        "system": {
            "available_logical_cores": available_cores,
        },
        "initialized": config.initialized,
        "audio_policy": effective_audio,
        "validation_policy": effective_validation,
        "storage_policy": effective_storage,
        "retry_policy_v2": effective_retry,
        "toolchain_policy": effective_toolchain,
        "air_guard": config.air_guard,
        "performance": {
            "profile": config.performance.profile,
            "analysis": config.performance.analysis,
            // Read-only: what "auto" comes to.
            "analysis_active": config.performance.finds_black_silence_freeze(),
            "previews": config.performance.previews,
            "previews_active": config.performance.makes_previews(),
        },
    }))
}

#[derive(Deserialize)]
struct ConfigUpdate {
    /// Accepted for wire compatibility but deliberately ignored: the config
    /// version is derived from which sections are present, never asserted by
    /// the caller.
    #[serde(default)]
    #[allow(dead_code)]
    version: Option<u32>,
    #[serde(default)]
    paths: Option<PathsConfigUpdate>,
    #[serde(default)]
    encoding: Option<EncodingConfigUpdate>,
    #[serde(default)]
    profile_a: Option<ProfileConfigUpdate>,
    #[serde(default)]
    profile_b: Option<ProfileConfigUpdate>,
    #[serde(default)]
    profile_c: Option<ProfileConfigUpdate>,
    #[serde(default)]
    ingestion: Option<IngestionConfigUpdate>,
    #[serde(default)]
    audio_policy: Option<crate::config::AudioPolicy>,
    #[serde(default)]
    validation_policy: Option<crate::config::ValidationPolicy>,
    #[serde(default)]
    storage_policy: Option<crate::config::StoragePolicy>,
    #[serde(default)]
    retry_policy_v2: Option<crate::config::RetryPolicyV2>,
    #[serde(default)]
    toolchain_policy: Option<crate::config::ToolchainPolicy>,
    #[serde(default)]
    air_guard: Option<AirGuardConfigUpdate>,
    #[serde(default)]
    performance: Option<PerformanceConfigUpdate>,
    /// These two are read by `patch_checked`.
    #[serde(default)]
    server: Option<serde_json::Value>,
    #[serde(default)]
    logging: Option<serde_json::Value>,
    /// The operator knows that the page may not be found at its address any more.
    #[serde(default)]
    confirm_lockout: Option<bool>,
}

#[derive(Deserialize)]
struct PerformanceConfigUpdate {
    #[serde(default)]
    profile: Option<crate::config::PerformanceProfile>,
    #[serde(default)]
    analysis: Option<crate::config::Switch>,
    previews: Option<crate::config::Switch>,
}

#[derive(Deserialize)]
struct AirGuardConfigUpdate {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    cpu_percent: Option<u32>,
    #[serde(default)]
    cpu_percent_tight: Option<u32>,
}

#[derive(Deserialize)]
struct PathsConfigUpdate {
    #[serde(default)]
    watch_folder: Option<String>,
    /// The whole list, or nothing to leave it as it is.
    #[serde(default)]
    input_folders: Option<Vec<crate::config::InputFolder>>,
    #[serde(default)]
    target_folder: Option<String>,
}

#[derive(Deserialize)]
struct EncodingConfigUpdate {
    #[serde(default)]
    preset: Option<String>,
    #[serde(default)]
    ffmpeg_threads: Option<usize>,
    #[serde(default)]
    cpu_cores: Option<usize>,
    #[serde(default)]
    audio_codec: Option<String>,
    #[serde(default)]
    audio_bitrate: Option<String>,
    #[serde(default)]
    tune: Option<String>,
    #[serde(default)]
    probesize: Option<String>,
    #[serde(default)]
    analyzeduration: Option<String>,
}

#[derive(Deserialize)]
struct ProfileConfigUpdate {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    crf: Option<u8>,
    #[serde(default)]
    maxrate: Option<String>,
    #[serde(default)]
    bufsize: Option<String>,
}

#[derive(Deserialize)]
struct IngestionConfigUpdate {
    #[serde(default)]
    settle_secs: Option<u64>,
    #[serde(default)]
    poll_secs: Option<u64>,
    #[serde(default)]
    max_concurrency: Option<usize>,
    #[serde(default)]
    stable_polls_min: Option<u32>,
    #[serde(default)]
    retry_policy: Option<String>,
    #[serde(default)]
    auto_retry_on_start: Option<bool>,
    #[serde(default)]
    max_attempts: Option<u32>,
    #[serde(default)]
    retry_delay_ms: Option<u64>,
    #[serde(default)]
    clean_source_after_success: Option<bool>,
    /// The rest is read by `patch_checked`.
    #[serde(default)]
    include_extensions: Option<serde_json::Value>,
    #[serde(default)]
    exclude_extensions: Option<serde_json::Value>,
    #[serde(default)]
    upload_max_gb: Option<serde_json::Value>,
}

/// Apply a `PUT /api/config` patch to a copy of the running config and
/// validate the result.
///
/// Extracted from the handler so it is pure and testable: the handler must
/// never mutate `state.config` or touch the on-disk file unless this returns
/// `Ok`. The old code did the opposite — it mutated the shared config, wrote
/// `config.toml`, and only then validated, so an invalid patch was persisted
/// and silently disabled auto-start at the next boot (F-03).
fn apply_config_patch(current: &AppConfig, body: ConfigUpdate) -> Result<AppConfig, String> {
    let mut config = current.clone();

    // `version` is derived, never taken from the request body.
    if let Some(p) = body.paths {
        if let Some(w) = p.watch_folder {
            config.paths.watch_folder = w;
        }
        if let Some(f) = p.input_folders {
            config.input_folders = f;
        }
        if let Some(t) = p.target_folder {
            config.paths.target_folder = t;
        }
    }
    if let Some(e) = body.encoding {
        if let Some(v) = e.preset {
            config.encoding.preset = v;
        }
        if let Some(v) = e.ffmpeg_threads {
            config.encoding.ffmpeg_threads = v;
        }
        if let Some(v) = e.cpu_cores {
            config.encoding.cpu_cores = v;
        }
        if let Some(v) = e.audio_codec {
            config.encoding.audio_codec = v;
        }
        if let Some(v) = e.audio_bitrate {
            config.encoding.audio_bitrate = v;
        }
        if let Some(v) = e.tune {
            config.encoding.tune = v;
        }
        if let Some(v) = e.probesize {
            config.encoding.probesize = v;
        }
        if let Some(v) = e.analyzeduration {
            config.encoding.analyzeduration = v;
        }
    }
    if let Some(p) = body.profile_a {
        if let Some(v) = p.enabled {
            config.profile_a.enabled = v;
        }
        if let Some(v) = p.crf {
            config.profile_a.crf = v;
        }
        if let Some(v) = p.maxrate {
            config.profile_a.maxrate = v;
        }
        if let Some(v) = p.bufsize {
            config.profile_a.bufsize = v;
        }
    }
    if let Some(p) = body.profile_b {
        if let Some(v) = p.enabled {
            config.profile_b.enabled = v;
        }
        if let Some(v) = p.crf {
            config.profile_b.crf = v;
        }
        if let Some(v) = p.maxrate {
            config.profile_b.maxrate = v;
        }
        if let Some(v) = p.bufsize {
            config.profile_b.bufsize = v;
        }
    }
    if let Some(p) = body.profile_c {
        if let Some(v) = p.enabled {
            config.profile_c.enabled = v;
        }
        if let Some(v) = p.crf {
            config.profile_c.crf = v;
        }
        if let Some(v) = p.maxrate {
            config.profile_c.maxrate = v;
        }
        if let Some(v) = p.bufsize {
            config.profile_c.bufsize = v;
        }
    }
    if let Some(i) = body.ingestion {
        if let Some(v) = i.settle_secs {
            config.ingestion.settle_secs = v;
        }
        if let Some(v) = i.poll_secs {
            config.ingestion.poll_secs = v;
        }
        if let Some(v) = i.max_concurrency {
            config.ingestion.max_concurrency = v;
        }
        if let Some(v) = i.stable_polls_min {
            config.ingestion.stable_polls_min = v;
        }
        if let Some(v) = i.retry_policy {
            config.ingestion.retry_policy = v;
        }
        if let Some(v) = i.auto_retry_on_start {
            config.ingestion.auto_retry_on_start = v;
        }
        if let Some(v) = i.max_attempts {
            config.ingestion.max_attempts = v;
        }
        if let Some(v) = i.retry_delay_ms {
            config.ingestion.retry_delay_ms = v;
        }
        if let Some(v) = i.clean_source_after_success {
            config.ingestion.clean_source_after_success = v;
        }
    }

    if let Some(g) = body.air_guard {
        if let Some(v) = g.enabled {
            config.air_guard.enabled = v;
        }
        if let Some(v) = g.cpu_percent {
            config.air_guard.cpu_percent = v;
        }
        if let Some(v) = g.cpu_percent_tight {
            config.air_guard.cpu_percent_tight = v;
        }
    }

    if let Some(p) = body.performance {
        if let Some(v) = p.profile {
            config.performance.profile = v;
        }
        if let Some(v) = p.analysis {
            config.performance.analysis = v;
        }
        if let Some(v) = p.previews {
            config.performance.previews = v;
        }
    }

    let mut saw_v2 = false;
    if let Some(ap) = body.audio_policy.filter(|p| {
        let (shown, now) = (current.effective_audio_policy(), config.effective_audio_policy());
        current.audio_policy.is_some() || *p != shown || *p != now
    }) {
        config.audio_policy = Some(ap);
        saw_v2 = true;
    }
    if let Some(vp) = body.validation_policy.filter(|p| {
        let (shown, now) = (current.effective_validation_policy(), config.effective_validation_policy());
        current.validation_policy.is_some() || *p != shown || *p != now
    }) {
        config.validation_policy = Some(vp);
        saw_v2 = true;
    }
    if let Some(sp) = body.storage_policy.filter(|p| {
        let (shown, now) = (current.effective_storage_policy(), config.effective_storage_policy());
        current.storage_policy.is_some() || *p != shown || *p != now
    }) {
        config.storage_policy = Some(sp);
        saw_v2 = true;
    }
    if let Some(rp) = body.retry_policy_v2.filter(|p| {
        let (shown, now) = (current.effective_retry_policy(), config.effective_retry_policy());
        current.retry_policy_v2.is_some() || *p != shown || *p != now
    }) {
        config.retry_policy_v2 = Some(rp);
        saw_v2 = true;
    }
    if let Some(mut tp) = body.toolchain_policy {
        // The paths name a program this service runs, and the digest decides
        // which download it accepts, so whoever can reach the API must not be
        // the one to choose them. Sending back the value that was
        // read is fine; leaving it out means "keep", not "clear".
        let on_disk = current.effective_toolchain_policy();
        for (key, sent, kept) in [
            ("ffmpeg_path", &mut tp.ffmpeg_path, on_disk.ffmpeg_path),
            ("ffprobe_path", &mut tp.ffprobe_path, on_disk.ffprobe_path),
        ] {
            if sent.is_some() && *sent != kept {
                return Err(format!(
                    "toolchain_policy.{key} can be changed only in config.toml, on the computer \
                     that runs the service"
                ));
            }
            *sent = kept;
        }
        // Absent and empty are the same value here, so an empty one is "keep".
        let sent = tp.download_sha256.trim();
        if !sent.is_empty() && !sent.eq_ignore_ascii_case(on_disk.download_sha256.trim()) {
            return Err(
                "toolchain_policy.download_sha256 can be changed only in config.toml, on the \
                 computer that runs the service"
                    .into(),
            );
        }
        tp.download_sha256 = on_disk.download_sha256;
        if current.toolchain_policy.is_some() || tp != current.effective_toolchain_policy() {
            config.toolchain_policy = Some(tp);
            saw_v2 = true;
        }
    }
    if saw_v2 {
        config.version = 2;
    }

    config.initialized = true;
    config.validate()?;
    Ok(config)
}

/// The settings that differ between two configs, as `section.key=value`.
///
/// The `[server]` section is named but its values are not shown: the API token
/// lives there.
fn config_changes(old: &AppConfig, new: &AppConfig) -> String {
    fn walk(prefix: &str, a: &serde_json::Value, b: &serde_json::Value, out: &mut Vec<String>) {
        if let serde_json::Value::Object(map) = b {
            let name = |k: &String| if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
            for (k, v) in map {
                walk(&name(k), a.get(k).unwrap_or(&serde_json::Value::Null), v, out);
            }
            // The last input folder went away, and the list with it.
            let gone = a.as_object().into_iter().flat_map(|a| a.keys()).filter(|k| !map.contains_key(*k));
            out.extend(gone.map(|k| format!("{}=null", name(k))));
        } else if a != b {
            out.push(if prefix.starts_with("server.") {
                prefix.to_string()
            } else {
                audit_pair(prefix, b)
            });
        }
    }
    let json = |c| serde_json::to_value(c).unwrap_or_default();
    let mut out = Vec::new();
    walk("", &json(old), &json(new), &mut out);
    out.join(" ")
}

/// What this process was started with. `[server]` and `[logging]` are read once:
/// a change that is saved holds from the next start, all of it together.
pub(crate) struct Running {
    pub(crate) port: u16,
    pub(crate) bind_address: String,
    pub(crate) server: crate::config::ServerConfig,
    logging: crate::config::LoggingConfig,
}

/// One setting that was refused, by the name and code the page knows.
#[derive(Serialize)]
struct SettingError {
    key: &'static str,
    code: &'static str,
    #[serde(skip)]
    text: String,
}

/// Apply the settings whose errors the page shows at the field, and check the
/// ones that are new.
///
/// They come as plain JSON: serde's own refusal quotes the value it did not
/// like, and one of these is the token. Tries to open the port, so it must not
/// run on the runtime.
fn patch_checked(current: &AppConfig, body: &ConfigUpdate, running: &Running) -> (AppConfig, Vec<SettingError>) {
    let mut config = current.clone();
    let mut errors = Vec::new();
    let mut refuse = |key, code, text: String| errors.push(SettingError { key, code, text });
    let sent = |section: &Option<serde_json::Value>, key: &str| {
        section.as_ref().and_then(|s| s.get(key)).filter(|v| !v.is_null()).cloned()
    };
    let list = |v: &serde_json::Value| -> Option<Vec<String>> {
        v.as_array()?.iter().map(|s| Some(s.as_str()?.trim().to_string())).collect()
    };

    let mut port_ok = true;
    if let Some(v) = sent(&body.server, "web_port") {
        match v.as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p != 0) {
            Some(p) => config.server.web_port = p,
            None => {
                port_ok = false;
                let must = if v == 0 { "not be 0" } else { "be between 1 and 65535" };
                refuse("server.web_port", "bad_port", format!("server.web_port must {must}"));
            }
        }
    }
    let mut address_ok = true;
    if let Some(v) = sent(&body.server, "bind_address") {
        match v.as_str() {
            Some(a) if a == current.server.bind_address => {}
            Some(a) => {
                let to = listen_ip(a);
                // Another way to write the one that is there changes nothing.
                if to.is_none() || to != listen_ip(&current.server.bind_address) {
                    config.server.bind_address = to.map_or_else(|| a.trim().to_string(), |ip| ip.to_string());
                }
            }
            None => {
                address_ok = false;
                refuse("server.bind_address", "address_not_here", "server.bind_address must be text".into());
            }
        }
    }
    let new_address = config.server.bind_address != current.server.bind_address;
    if address_ok && (new_address || config.server.web_port != current.server.web_port) {
        let port = port_ok.then_some(config.server.web_port);
        match listen_problem(&config.server.bind_address, new_address, port, running) {
            Some("address_not_here") => refuse(
                "server.bind_address",
                "address_not_here",
                format!("server.bind_address '{}' is not an address of this computer", config.server.bind_address),
            ),
            Some(code) => refuse(
                "server.web_port",
                code,
                format!("server.web_port {} is used by another program", config.server.web_port),
            ),
            None => {}
        }
    }

    let mut token_ok = true;
    if let Some(v) = sent(&body.server, "api_token") {
        match v.as_str() {
            Some(t) => config.server.api_token = t.to_string(),
            None => {
                token_ok = false;
                refuse("server.api_token", "token_bad_characters", "server.api_token must be text".into());
            }
        }
    }
    let (bind, token) = (&config.server.bind_address, &config.server.api_token);
    let exposed = new_address && !crate::config::is_loopback_bind(bind);
    if token_ok && (exposed || *token != current.server.api_token) {
        if token.is_empty() {
            if let Err(e) = crate::config::check_exposed_bind(bind, token) {
                refuse("server.api_token", "token_needed", format!("{e} (run `PlayoutTranscode gen-token`)"));
            }
        } else {
            let min = crate::config::MIN_API_TOKEN_LEN;
            if token.chars().count() < min {
                let text = format!("server.api_token must be at least {min} characters");
                refuse("server.api_token", "token_too_short", text);
            }
            if !token.chars().all(|c| c.is_ascii_graphic()) {
                let text = "server.api_token must be printable ASCII with no spaces";
                refuse("server.api_token", "token_bad_characters", text.into());
            }
        }
    }

    if let Some(v) = sent(&body.server, "allowed_origins") {
        match list(&v) {
            Some(l) if l == current.server.allowed_origins => {}
            Some(l) => match l.iter().try_for_each(|o| crate::config::check_allowed_origin(o)) {
                Ok(()) => config.server.allowed_origins = l,
                Err(e) => refuse("server.allowed_origins", "bad_origin", e),
            },
            None => refuse("server.allowed_origins", "bad_origin", "server.allowed_origins must be a list of text".into()),
        }
    }
    if let Some(v) = sent(&body.server, "allowed_hosts") {
        match list(&v) {
            Some(l) if l == current.server.allowed_hosts => {}
            Some(l) => match l.iter().try_for_each(|h| crate::config::check_allowed_host(h)) {
                Ok(()) => config.server.allowed_hosts = l,
                Err(e) => refuse("server.allowed_hosts", "bad_host", e),
            },
            None => refuse("server.allowed_hosts", "bad_host", "server.allowed_hosts must be a list of text".into()),
        }
    }

    if let Some(v) = sent(&body.logging, "level").filter(|v| *v != current.logging.level) {
        let level = v.as_str().unwrap_or_default().trim().to_lowercase();
        match crate::config::check_log_level(&level) {
            Ok(()) => config.logging.level = level,
            Err(e) => refuse("logging.level", "bad_level", e),
        }
    }
    if let Some(v) = sent(&body.logging, "retain_days") {
        match v.as_u64().and_then(|d| u16::try_from(d).ok()) {
            Some(d) => config.logging.retain_days = d,
            None => {
                let text = "logging.retain_days must be between 0 and 65535";
                refuse("logging.retain_days", "bad_size", text.into());
            }
        }
    }

    let new = body.ingestion.as_ref();
    let include = new.and_then(|i| i.include_extensions.as_ref());
    let exclude = new.and_then(|i| i.exclude_extensions.as_ref());
    for (key, sent, kept) in [
        ("ingestion.include_extensions", include, &mut config.ingestion.include_extensions),
        ("ingestion.exclude_extensions", exclude, &mut config.ingestion.exclude_extensions),
    ] {
        let Some(sent) = sent.filter(|v| !v.is_null()) else { continue };
        let sent = list(sent);
        if sent.as_ref() == Some(kept) {
            continue;
        }
        match sent.and_then(|l| l.iter().map(|e| clean_extension(e)).collect::<Option<Vec<_>>>()) {
            Some(mut l) => {
                let mut seen = HashSet::new();
                l.retain(|e| seen.insert(e.clone()));
                *kept = l;
            }
            None => refuse(key, "bad_extension", format!("{key} must be a list like [\"mxf\", \"mov\"]")),
        }
    }
    let size = new.and_then(|i| i.upload_max_gb.as_ref()).filter(|v| !v.is_null());
    if let Some(v) = size.filter(|v| **v != current.ingestion.upload_max_gb) {
        match v.as_u64().filter(|gb| (1..=MAX_UPLOAD_GB).contains(gb)) {
            Some(gb) => config.ingestion.upload_max_gb = gb,
            None => {
                let text = format!("ingestion.upload_max_gb must be between 1 and {MAX_UPLOAD_GB}");
                refuse("ingestion.upload_max_gb", "bad_size", text);
            }
        }
    }
    (config, errors)
}

/// A petabyte: more is a slip of the finger.
const MAX_UPLOAD_GB: u64 = 1_000_000;

/// `mxf` for `.MXF` and `*.mxf`: the watcher compares with that.
fn clean_extension(sent: &str) -> Option<String> {
    let e = sent.strip_prefix('*').unwrap_or(sent);
    let e = e.strip_prefix('.').unwrap_or(e);
    let good = (1..=10).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_alphanumeric());
    good.then(|| e.to_ascii_lowercase())
}

/// Why the service could not listen there at its next start.
///
/// `port` is `None` if that is wrong already and only the address is asked.
fn listen_problem(address: &str, new_address: bool, port: Option<u16>, running: &Running) -> Option<&'static str> {
    // No scope from here (`fe80::1%5`): its number can be another after a restart.
    let Some(to) = listen_ip(address) else {
        // A name that somebody wrote in the file keeps working; it is not looked
        // up here.
        return new_address.then_some("address_not_here");
    };
    if new_address && !to.is_unspecified() && !can_bind(to, 0) {
        return Some("address_not_here");
    }
    let port = port?;
    // On its own port this process would find itself, also from one address to
    // all of them and back. On Windows a listener has either v4 or v6.
    let meets = |now: std::net::IpAddr| {
        let same_kind = cfg!(not(windows)) || now.is_ipv4() == to.is_ipv4();
        now == to || (same_kind && (now.is_unspecified() || to.is_unspecified()))
    };
    let own = port == running.port && listen_ip(&running.bind_address).is_none_or(meets);
    (!own && !can_bind(to, port)).then_some("port_taken")
}

/// Only takes the port, as the start does, and never listens: that would open it
/// to the network, and bring up the question of the Windows firewall.
fn can_bind(ip: std::net::IpAddr, port: u16) -> bool {
    let socket = if ip.is_ipv4() { tokio::net::TcpSocket::new_v4() } else { tokio::net::TcpSocket::new_v6() };
    let Ok(socket) = socket else { return false };
    // As the listener has it there: a connection that has just ended is no
    // reason to refuse.
    #[cfg(not(windows))]
    let _ = socket.set_reuseaddr(true);
    socket.bind((ip, port).into()).is_ok()
}

/// The changes after which the operator may not find the page any more.
fn lockout(old: &AppConfig, new: &AppConfig) -> Vec<&'static str> {
    let (old, new) = (&old.server, &new.server);
    [
        ("web_port", old.web_port != new.web_port),
        ("bind_address", old.bind_address != new.bind_address),
        ("allowed_hosts", old.allowed_hosts != new.allowed_hosts),
        ("api_token", old.api_token != new.api_token),
    ]
    .into_iter()
    .filter_map(|(key, changed)| changed.then_some(key))
    .collect()
}

async fn put_config(State(state): State<ServerState>, Json(body): Json<ConfigUpdate>) -> Response {
    // Held to the end: two changes at once would both start from the same
    // settings, and the second save would undo the first. Waiting for it takes
    // no thread, so a data folder that hangs costs one and not one per request.
    let config_path = state.config_file.clone().lock_owned().await;
    // Goes on when the client leaves: file and memory must say the same.
    let work = tokio::task::spawn_blocking(move || change_config(&state, &config_path, body));
    work.await.unwrap_or_else(|e| {
        tracing::error!("Changing the settings failed: {}", e);
        save_failed()
    })
}

fn save_failed() -> Response {
    let body = serde_json::json!({"error": "config_save_failed"});
    (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response()
}

/// Nothing was changed, and why.
pub(crate) fn save_refused(config_path: &std::path::Path, e: crate::config_file::SaveError) -> Response {
    use crate::config_file::SaveError;
    let refused = |status: StatusCode, body: serde_json::Value| (status, Json(body)).into_response();
    match e {
        SaveError::Changed(why) => {
            tracing::warn!("{} was changed and the settings do not go with it: {}", config_path.display(), why);
            refused(StatusCode::CONFLICT, serde_json::json!({"error": "config_file_changed", "detail": why}))
        }
        SaveError::Backup(e) => {
            tracing::error!("No backup of {}, so nothing was saved: {}", config_path.display(), e);
            refused(StatusCode::INTERNAL_SERVER_ERROR, serde_json::json!({"error": "config_backup_failed"}))
        }
        SaveError::Write(e) => {
            tracing::error!("Failed to save config to {}: {}", config_path.display(), e);
            save_failed()
        }
    }
}

fn change_config(state: &ServerState, config_path: &std::path::Path, body: ConfigUpdate) -> Response {
    let refused = |status: StatusCode, body: serde_json::Value| (status, Json(body)).into_response();
    let current = state.config.lock().clone();
    let (base, errors) = patch_checked(&current, &body, &state.running);
    if let Some(first) = errors.first() {
        let text = format!("Config validation: {}", first.text);
        return refused(StatusCode::UNPROCESSABLE_ENTITY, serde_json::json!({"error": text, "errors": errors}));
    }
    let confirmed = body.confirm_lockout == Some(true);
    let patched = match apply_config_patch(&base, body) {
        Ok(c) => c,
        Err(e) => {
            let text = format!("Config validation: {}", e);
            return refused(StatusCode::UNPROCESSABLE_ENTITY, serde_json::json!({"error": text}));
        }
    };
    let lockout = lockout(&current, &patched);
    if !lockout.is_empty() && !confirmed {
        return refused(StatusCode::CONFLICT, serde_json::json!({"error": "confirm_needed", "lockout": lockout}));
    }

    let mut saved = match crate::config_file::save(config_path, &current, &patched) {
        Ok(c) => c,
        Err(e) => return save_refused(config_path, e),
    };

    let detail = AuditDetail::new("/api/config", config_changes(&current, &saved));
    state.service_handle.air_guard.configure(&saved.air_guard);
    // What somebody wrote there by hand holds after a restart.
    saved.tls = current.tls;
    *state.config.lock() = saved;
    // What was refused is no longer what is configured.
    state.service_handle.clear_start_error(StartBlock::Settings);
    (axum::Extension(detail), Json(serde_json::json!({"success": true}))).into_response()
}

async fn get_toolchain_status(State(state): State<ServerState>) -> Json<ToolchainStatus> {
    Json(state.toolchain().await)
}

#[derive(Deserialize)]
struct EventsQuery {
    only: Option<String>,
}

/// `GET /api/events` — the SSE stream (T2-10).
///
/// Two guarantees a client can rely on:
///
/// * the **first** event is always `connected`, carrying `server_time`. A
///   client uses it to (re)synchronise after the stream is established, and the
///   timestamp lets it tell a fresh connection from a replayed one.
/// * a `resync` event is emitted whenever this subscriber fell behind and the
///   broadcast channel dropped messages for it, carrying how many.
///
/// The second is the one that matters. A slow consumer — a laptop that slept, a
/// browser tab throttled in the background — silently lost events and then went
/// on displaying a stale job list forever, because nothing told it to refetch
/// (F-20). `BroadcastStream` surfaces this as `Lagged(n)`, and the old
/// `.ok()?` discarded it along with the information.
///
/// With `only=notice` there is nothing but `notice` events, neither of the two
/// above: it is for a page nobody looks at, which should not be woken.
async fn sse_events(
    State(state): State<ServerState>,
    Query(query): Query<EventsQuery>,
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let rx = state.jobs.event_sender().subscribe();
    let only_notices = query.only.as_deref() == Some("notice");

    let hello = Event::default().event("connected").data(
        serde_json::json!({
            "server_time": chrono::Utc::now().to_rfc3339(),
            "version": env!("CARGO_PKG_VERSION"),
        })
        .to_string(),
    );
    let hello = (!only_notices).then_some(Ok::<Event, std::convert::Infallible>(hello));
    let head = tokio_stream::iter(hello);

    let tail = BroadcastStream::new(rx).filter_map(
        move |msg: Result<Arc<crate::jobs::SseFrame>, _>| match msg {
            Ok(frame) if only_notices && frame.event != "notice" => None,
            Err(_) if only_notices => None,
            // The producer already serialised both halves; nothing here parses
            // or re-serialises them (SB-05). The bytes on the wire are
            // byte-identical to what the envelope round trip produced.
            Ok(frame) => Some(Ok(Event::default()
                .event(frame.event.as_str())
                .data(frame.data.as_str()))),
            Err(tokio_stream::wrappers::errors::BroadcastStreamRecvError::Lagged(dropped)) => {
                // Not fatal: the subscription is still live and will keep
                // delivering. The client just has to assume its view is stale.
                tracing::warn!(
                    "SSE subscriber fell behind and dropped {} event(s); sending resync",
                    dropped
                );
                Some(Ok(Event::default().event("resync").data(
                    serde_json::json!({ "dropped": dropped }).to_string(),
                )))
            }
        },
    );

    Sse::new(head.chain(tail)).keep_alive(KeepAlive::default())
}

/// `GET /api/stats`. The field names are the wire contract; the counting is
/// now done under the queue's read lock instead of over a full clone of it.
async fn get_stats(State(state): State<ServerState>) -> Json<crate::jobs::JobStateCounts> {
    Json(state.jobs.stats())
}

#[derive(Serialize)]
struct WatchfolderInfo {
    watch_folder: String,
    target_folder: String,
    /// The folders beside `watch_folder`, with their rules, and those of all
    /// that cannot be reached.
    input_folders: Vec<crate::config::InputFolder>,
    missing_folders: Vec<String>,
    settle_secs: u64,
    poll_secs: u64,
    stable_polls_min: u32,
    retry_policy: String,
    max_concurrency: usize,
    /// Additive (T3-7).
    include_extensions: Vec<String>,
    exclude_extensions: Vec<String>,
    /// How often the watcher does a full reconciliation walk, in seconds. Not
    /// the same as `poll_secs` since T3-7: with a healthy filesystem watcher
    /// the walk backs off, because `notify` already reports changes in
    /// milliseconds and the walk is O(files in the watch folder).
    reconcile_secs: u64,
}

async fn get_watchfolder(State(state): State<ServerState>) -> Json<WatchfolderInfo> {
    let config = state.config.lock();
    Json(WatchfolderInfo {
        watch_folder: config.paths.watch_folder.clone(),
        target_folder: config.paths.target_folder.clone(),
        input_folders: config.input_folders.clone(),
        missing_folders: state.service_handle.missing_folders.lock().iter().cloned().collect(),
        settle_secs: config.ingestion.settle_secs,
        poll_secs: config.ingestion.poll_secs,
        stable_polls_min: config.ingestion.stable_polls_min,
        retry_policy: config.ingestion.retry_policy.clone(),
        max_concurrency: config.ingestion.max_concurrency,
        // Additive (T3-7). "Why was my .avi never picked up?" is a support call
        // that these three answer without anyone opening config.toml.
        include_extensions: config.ingestion.include_extensions.clone(),
        exclude_extensions: config.ingestion.exclude_extensions.clone(),
        reconcile_secs: crate::watcher::effective_poll_interval_secs(
            config.ingestion.poll_secs,
            true,
        ),
    })
}

/// `GET /api/v2/media-root` (contract C1).
///
/// PlayOut compares the folder it and CasparCG see against this registry: it
/// reads the marker there and checks `registry_id`, including when this
/// service runs on another machine and `target_folder` is a path only this
/// host understands. Token-protected: it reveals a path.
async fn get_media_root_v2(State(state): State<ServerState>) -> impl IntoResponse {
    let registry_id = match db::registry_id(&state.pool).await {
        Ok(id) => id,
        Err(e) => {
            tracing::error!("Could not read this registry's identity: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "internal_error" })),
            )
                .into_response();
        }
    };
    let target_folder = state.config.lock().paths.target_folder.clone();

    // Off the runtime (PL-07): an SMB target that stops answering would hold a
    // runtime worker for the whole network timeout on a single read.
    let claimed = if target_folder.is_empty() {
        false
    } else {
        let root = std::path::PathBuf::from(&target_folder);
        let id = registry_id.clone();
        tokio::task::spawn_blocking(move || crate::media_root::is_claimed_by(&root, &id))
            .await
            .unwrap_or(false)
    };

    Json(serde_json::json!({
        "registry_id": registry_id,
        "target_folder": target_folder,
        "host": host_name(),
        // Fixed subfolders of the target: `processor` publishes into
        // `videos/`, `identity::sidecar_path_for` into `sidecars/`.
        "layout": { "videos": "videos", "sidecars": "sidecars" },
        "marker_file": crate::media_root::MARKER_FILE_NAME,
        "claimed": claimed,
    }))
    .into_response()
}

/// This machine's name, from the environment (no extra dependency).
fn host_name() -> String {
    ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .chain(std::iter::once_with(|| std::fs::read_to_string("/etc/hostname").ok()).flatten())
        .map(|s| s.trim().to_string())
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

async fn get_service_status(State(state): State<ServerState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "running": state.service_handle.is_running(),
        // Additive (T2-5). `running` is unchanged and still means "Running";
        // `state` distinguishes the two transitional states it collapsed.
        "state": state.service_handle.state().as_str(),
        "generation": state.service_handle.generation(),
        // Additive (T2-12). True when config.toml has been changed since the
        // processing loop started, so the running loop is using the old values.
        "restart_required": state
            .service_handle
            .restart_required(&state.config.lock()),
        // Additive. Why the ingest is not running although it was asked to.
        "start_error": state.service_handle.start_error(),
        // Additive. It is off only because a folder does not answer; the
        // service keeps looking and starts by itself.
        "waiting_for_folder": state.service_handle.is_waiting_for_folder(),
        "air_guard": state.service_handle.air_guard.status(),
        "queue": queue_status(&state),
        "previews": state.service_handle.previews_status(),
    }))
}

async fn get_host_hint(State(state): State<ServerState>) -> Json<serde_json::Value> {
    Json(state.service_handle.air_guard.status())
}

/// `PUT /api/v2/host-hint`: Aether says whether it is on air, every 5 s and at
/// each change.
impl IntoResponse for crate::upload::Refusal {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut body = serde_json::json!({ "success": false, "error": self.code });
        if let (Some(all), serde_json::Value::Object(more)) = (body.as_object_mut(), self.more) {
            all.extend(more);
        }
        (status, Json(body)).into_response()
    }
}

impl ServerState {
    fn upload_rules(&self) -> crate::upload::Rules {
        let config = self.config.lock();
        crate::upload::Rules {
            // Spelled as the watcher spells it: the path is how the asset finds
            // what was said about its file.
            watch: std::path::PathBuf::from(&config.paths.watch_folder),
            max_bytes: config.ingestion.upload_max_gb.saturating_mul(1_000_000_000),
            include: config.ingestion.include_extensions.clone(),
            exclude: config.ingestion.exclude_extensions.clone(),
        }
    }
}

async fn post_ingest(
    State(state): State<ServerState>,
    Json(what): Json<crate::upload::Announcement>,
) -> Result<Response, crate::upload::Refusal> {
    let (uploads, rules) = (state.service_handle.uploads.clone(), state.upload_rules());
    let (id, at) = crate::upload::off_runtime(move || uploads.create(&rules, &what)).await?;
    let expires = chrono::Utc::now() + crate::upload::ABANDONED_AFTER;
    let body = serde_json::json!({
        "upload_id": id, "offset": at.offset, "size_bytes": at.size_bytes,
        "state": at.state, "expires_at": expires.to_rfc3339(),
        "expires_in_secs": crate::upload::ABANDONED_AFTER.as_secs(),
    });
    Ok((StatusCode::CREATED, Json(body)).into_response())
}

#[derive(serde::Deserialize)]
struct PieceQuery {
    offset: u64,
}

async fn put_ingest(
    State(state): State<ServerState>,
    AssetId(id): AssetId,
    Query(q): Query<PieceQuery>,
    req: axum::extract::Request,
) -> Result<Response, crate::upload::Refusal> {
    // A file has one name in either case, and so has its upload.
    let id = id.to_ascii_lowercase();
    let remote = peer_addr(&req).map_or_else(|| "unknown".to_string(), |a| a.to_string());
    let client = req.headers().get(CLIENT_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("");
    let client: String = client.chars().take(40).collect();
    let key = key_of(&req).map_or_else(String::new, |key| format!(" {key}"));
    let (uploads, rules) = (state.service_handle.uploads.clone(), state.upload_rules());
    let look = |file: &std::path::Path| crate::upload::look_inside(file);
    let done = uploads.put(rules, id.clone(), q.offset, req.into_body(), look, (*state.pool).clone()).await;
    // Every piece but the last is only told when something is wrong with it.
    let (status, detail) = match &done {
        Ok(at) if at.state == crate::upload::State::Receiving => return Ok(Json(at).into_response()),
        Ok(_) => (200, "accepted"),
        Err(e) => (e.status, e.code),
    };
    tracing::info!(
        target: "audit", op = "PUT", path = %format!("/api/v2/ingest/{id}"), remote_addr = %remote,
        status, client = %client, detail = %format!("{detail}{key}"), "change"
    );
    done.map(|at| Json(at).into_response())
}

async fn get_ingest(
    State(state): State<ServerState>,
    AssetId(id): AssetId,
) -> Result<Response, crate::upload::Refusal> {
    let id = id.to_ascii_lowercase();
    let (uploads, rules, upload) = (state.service_handle.uploads.clone(), state.upload_rules(), id.clone());
    if let Some(at) = crate::upload::off_runtime(move || uploads.progress(&rules, &upload)).await? {
        return Ok(Json(at).into_response());
    }
    let Some(i) = crate::upload::accepted(&state.pool, &id).await? else {
        return Err(crate::upload::not_found());
    };
    let job = state.jobs.first_by_input_path(&i.input_path, &i.created_at);
    let mut body = serde_json::json!({ "offset": i.size_bytes, "size_bytes": i.size_bytes, "state": "accepted" });
    if let Some(job) = &job {
        body["job_id"] = job.id.clone().into();
    }
    if let Some(asset) = i.asset_uuid.or(job.and_then(|j| j.uuid)) {
        body["asset_uuid"] = asset.into();
    }
    Ok(Json(body).into_response())
}

async fn delete_ingest(
    State(state): State<ServerState>,
    AssetId(id): AssetId,
) -> Result<Response, crate::upload::Refusal> {
    let id = id.to_ascii_lowercase();
    if state.service_handle.uploads.cancel(&state.upload_rules(), &id, &state.pool).await? {
        return Ok(Json(serde_json::json!({ "success": true })).into_response());
    }
    Err(match crate::upload::accepted(&state.pool, &id).await? {
        Some(_) => crate::upload::already_accepted(),
        None => crate::upload::not_found(),
    })
}

async fn put_host_hint(
    State(state): State<ServerState>,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    Json(hint): Json<crate::air_guard::HostHint>,
) -> Json<crate::air_guard::HintAnswer> {
    let from = peer.map(|p| p.0 .0.ip());
    let same_host = from.is_some_and(crate::air_guard::is_this_host);
    let (answer, changed) = state.service_handle.air_guard.hint(hint, same_host);
    if changed {
        state.air_guard_changed(from);
    }
    Json(answer)
}

/// Previews and findings of old files, where no Aether says when it is on air:
/// only when the operator asks, and until they stop it.
async fn post_start_previews(State(state): State<ServerState>) -> Response {
    catch_up(&state, true)
}

async fn post_stop_previews(State(state): State<ServerState>) -> Response {
    catch_up(&state, false)
}

fn catch_up(state: &ServerState, on: bool) -> Response {
    match state.service_handle.catch_up(on) {
        Ok(()) => Json(serde_json::json!({
            "success": true,
            "previews": state.service_handle.previews_status(),
        }))
        .into_response(),
        Err(error) => {
            (StatusCode::CONFLICT, Json(serde_json::json!({ "success": false, "error": error }))).into_response()
        }
    }
}

/// `GET /api/v2/hardware-test`: which card may encode what, and what its test
/// found.
async fn get_hardware_test(State(state): State<ServerState>) -> Response {
    let config = state.config.lock().clone();
    let free = state.service_handle.card_is_free(&config.encoding)();
    let read = move || {
        let tools = crate::bootstrap::ensure_toolchain().ok();
        crate::card::status(&crate::card::kept(), tools.as_ref(), &config, free)
    };
    match tokio::task::spawn_blocking(read).await {
        Ok(status) => Json(status).into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": "internal_error" }))).into_response(),
    }
}

/// `POST /api/v2/hardware-test`: tests the card of the settings against libx264,
/// with the newest films of this service. Answers at once; the GET says when it
/// is over.
async fn post_hardware_test(State(state): State<ServerState>) -> Response {
    let refuse = |error: &str| (StatusCode::CONFLICT, Json(serde_json::json!({ "success": false, "error": error }))).into_response();
    let config = state.config.lock().clone();
    if config.encoding.hardware_encoder.is_off() {
        return refuse("hardware_off");
    }
    let free = state.service_handle.card_is_free(&config.encoding);
    if !free() {
        return refuse("maybe_on_air");
    }
    let films = match db::newest_films(&state.pool, 30).await {
        Ok(films) => films,
        Err(e) => {
            tracing::error!("Could not read the films for the hardware test: {}", e);
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": "internal_error" }))).into_response();
        }
    };
    let Some(turn) = crate::card::turn() else { return refuse("already_running") };
    let handle = state.service_handle.clone();
    // Not on the runtime: its end would wait for minutes of encoding. FFmpeg
    // ends with the service.
    std::thread::spawn(move || {
        let _turn = turn;
        let card = config.encoding.hardware_encoder.name();
        let said = crate::bootstrap::ensure_toolchain()
            .and_then(|tools| crate::card::test(&crate::card::kept(), &tools, &config, &films, free));
        match said {
            Ok(all) => {
                for v in all {
                    let result = v.why.map_or_else(|| "passed".to_string(), |why| format!("failed: {why}"));
                    handle.add_log("info", &format!("{card} test, profile {}: {result}", v.profile));
                }
            }
            Err(why) => handle.add_log("warn", &format!("{card} test: {why}")),
        }
    });
    (StatusCode::ACCEPTED, Json(serde_json::json!({ "success": true }))).into_response()
}

/// The operator's "Full speed" button, for when Aether went away without saying
/// that it is off air.
async fn post_release_host_hint(State(state): State<ServerState>) -> impl IntoResponse {
    match state.service_handle.air_guard.release() {
        Ok(changed) => {
            if changed {
                state.air_guard_changed(None);
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "success": true,
                    "air_guard": state.service_handle.air_guard.status(),
                })),
            )
        }
        Err(error) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "success": false, "error": error })),
        ),
    }
}

impl ServerState {
    /// Save the new on-air state and tell the web UI. In the background: Aether
    /// is on air and must not wait for a disk.
    fn air_guard_changed(&self, from: Option<std::net::IpAddr>) {
        let status = self.service_handle.air_guard.status();
        // The hint itself stays out of the audit log, or it would be a line
        // every five seconds. What it changes is recorded here.
        if let Some(ip) = from {
            tracing::info!(
                target: "audit",
                op = "PUT",
                path = "/api/v2/host-hint",
                remote_addr = %ip,
                status = 200,
                detail = %format!(
                    "on_air={} headroom={} mode={}",
                    status["on_air"], status["headroom"], status["mode"]
                ),
                "change"
            );
        }
        self.jobs.broadcast("air_guard", &status.to_string());
        let this = self.clone();
        tokio::spawn(async move {
            let _one_at_a_time = this.air_guard_save.lock().await;
            let Some(saved) = this.service_handle.air_guard.saved() else {
                return;
            };
            if let Err(e) = db::meta_set(&this.pool, db::META_AIR_GUARD, &saved).await {
                tracing::error!("Could not save the on-air state: {}", e);
            }
        });
    }
}

async fn post_start_service(State(state): State<ServerState>) -> impl IntoResponse {
    let config = state.config.lock().clone();
    if config.paths.watch_folder.trim().is_empty() || config.paths.target_folder.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "success": false,
                "error": "Watch and target folders must be configured first",
            })),
        );
    }

    // Asked before the toolchain check so an already-running service answers
    // immediately instead of hashing 170 MB of FFmpeg to then refuse (T2-5).
    if state.service_handle.state() != crate::service_handle::ServiceState::Stopped {
        let current = state.service_handle.state();
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "success": false,
                "error": match current {
                    crate::service_handle::ServiceState::Stopping => "Service is stopping",
                    crate::service_handle::ServiceState::Starting => "Service is starting",
                    _ => "Service already running",
                },
                "state": current.as_str(),
            })),
        );
    }

    // Off the runtime (F-07, PL-07): this looks at the folders, which on an SMB
    // share that stops answering takes the whole network timeout, and runs
    // FFmpeg. If the request times out meanwhile, the start still goes on.
    let starter = state.ingest.clone();
    let started = tokio::task::spawn_blocking(move || starter.start_now()).await;
    let state_now = state.service_handle.state().as_str();
    match started {
        Ok(Ok(())) => (
            StatusCode::OK,
            Json(serde_json::json!({ "success": true, "state": state_now })),
        ),
        // One shape for every refusal, so a client reads the status for the
        // kind and `error` for the reason: 400 for the settings, 503 for a
        // missing FFmpeg, 409 for a folder or for another start or stop.
        Ok(Err(refusal)) => {
            let (status, error) = match refusal.block {
                StartBlock::Settings => (StatusCode::BAD_REQUEST, refusal.reason),
                StartBlock::Toolchain => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!("FFmpeg toolchain: {}", refusal.reason),
                ),
                StartBlock::Folder | StartBlock::Other => (StatusCode::CONFLICT, refusal.reason),
            };
            (
                status,
                Json(serde_json::json!({
                    "success": false,
                    "error": error,
                    "state": state_now,
                    "waiting_for_folder": state.service_handle.is_waiting_for_folder(),
                })),
            )
        }
        Err(e) => {
            tracing::error!("Start task failed: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "success": false, "error": "internal_error" })),
            )
        }
    }
}

async fn post_stop_service(State(state): State<ServerState>) -> Json<serde_json::Value> {
    // `stop_processing` runs one synchronous `taskkill` per running encode.
    // Off the runtime, like every other process spawn (PL-07).
    let handle = state.service_handle.clone();
    let _ = tokio::task::spawn_blocking(move || crate::service_handle::stop_processing(&handle)).await;
    // Returns while the state is still `Stopping`: the worker thread has to
    // unwind before the service is really stopped, and holding this request
    // open for it would put a 60 s teardown inside an HTTP round-trip. Poll
    // `GET /api/service/status` for `state == "stopped"`.
    Json(serde_json::json!({
        "success": true,
        "state": state.service_handle.state().as_str(),
    }))
}

/// Starts the FFmpeg download worker.
///
/// This writes executables into `<exe_dir>/bin` that the service later runs, so
/// it must never be reachable from off-box. It is protected today by the
/// loopback `Host` guard plus the loopback-only bind rule (T0-2); T1-1 adds the
/// API token on top, and T1-2 pins the download itself.
async fn post_download_ffmpeg(State(state): State<ServerState>) -> Json<serde_json::Value> {
    let started = crate::service_handle::trigger_download(&state.service_handle);
    Json(serde_json::json!({ "success": started }))
}

async fn get_download_status(State(state): State<ServerState>) -> Json<serde_json::Value> {
    crate::service_handle::poll_download_status(&state.service_handle);
    let status = state
        .service_handle
        .download_status
        .lock()
        .clone()
        .unwrap_or_else(|| "idle".into());
    Json(serde_json::json!({ "status": status }))
}

#[derive(Deserialize)]
struct LogsQuery {
    /// Cursor from a previous response's `next`. Absent means "give me the
    /// whole ring", which is the original, unchanged behaviour.
    since: Option<u64>,
}

/// `GET /api/logs` -- the whole ring as a bare array of strings, as before.
/// `GET /api/logs?since=<seq>` -- only what is new, so the viewer can append
/// instead of repainting 500 rows every poll (UX-05).
async fn get_logs(
    State(state): State<ServerState>,
    Query(q): Query<LogsQuery>,
) -> Response {
    match q.since {
        None => Json(state.service_handle.get_logs()).into_response(),
        Some(since) => Json(state.service_handle.logs_since(since)).into_response(),
    }
}

#[derive(Deserialize)]
struct RetryJobBody {
    /// Optional override for retrying a job whose source is no longer in the watch folder.
    /// If omitted, the job's stored `input_path` is used.
    input_path: Option<String>,
}

async fn post_retry_job(
    State(state): State<ServerState>,
    AssetId(id): AssetId,
    body: Option<Json<RetryJobBody>>,
) -> impl IntoResponse {
    let Some(job) = state.jobs.get(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "job not found"})),
        )
            .into_response();
    };
    // Checked again, atomically, by `requeue_for_retry`; this early answer
    // just spares a path validation for a job that cannot be retried.
    if !matches!(
        job.phase,
        crate::jobs::JobPhase::Failed | crate::jobs::JobPhase::Skipped
    ) {
        return retry_refused(crate::jobs::RetryError::NotRetryable(job.phase));
    }
    let path_str: String = body
        .and_then(|b| b.input_path.clone())
        .unwrap_or(job.input_path.clone());
    if path_str.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "no input_path on job"})),
        )
            .into_response();
    }
    // `canonicalize`/`exists` are blocking, and on a UNC path `exists()` opens
    // an outbound SMB connection that leaks an NTLM handshake to whatever host
    // the caller named (F-08). Validate off the async runtime, and only accept
    // a path that really resolves inside the watch folder.
    let watch_folders = state.config.lock().input_dirs();
    let validated = match tokio::task::spawn_blocking(move || {
        validate_retry_input_path(&path_str, &watch_folders)
    })
    .await
    {
        Ok(Ok(p)) => p,
        Ok(Err(reason)) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({ "error": reason })),
            )
                .into_response();
        }
        Err(e) => {
            tracing::error!("retry path validation task failed: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    };
    // Before its category is gone, and kept: it can wait for a slot past a restart.
    let binned = job.error_category.as_deref() == Some(crate::processor::IN_RECYCLE_BIN);
    if binned || job.error_category.as_deref() == Some(crate::processor::SOURCE_REPLACED) {
        let mut noted = db::release_replaced_source_at(&state.pool, &job.input_path).await;
        if let Some(clip) = job.uuid.as_ref().filter(|_| binned && noted.is_ok()) {
            noted = db::release_binned_source(&state.pool, clip).await;
        }
        if let Err(e) = noted {
            tracing::error!("Could not note that {} is wanted again: {}", job.input_path, e);
        }
    }
    // Requeue *before* dispatching, under the queue's lock (UI-03): a second
    // click finds the job already Queued and is refused, and the dispatcher
    // can never reach Probing ahead of the Failed -> Queued transition.
    if let Err(e) = state.jobs.requeue_for_retry(&id, "Re-queued (manual retry)") {
        return retry_refused(e);
    }
    // A retry is the answer to a held cancel: forget it, or the processor
    // would hold the file again.
    if let Err(e) = db::clear_cancelled_source(&state.pool, &job.input_path).await {
        tracing::warn!("Could not clear the cancel of {}: {}", job.input_path, e);
    }
    // Pass the job id so the dispatcher adopts this record rather than
    // creating a second one and leaving this one Pending forever (F-13).
    match state.service_handle.submit_retry(validated, Some(id.clone())) {
        Ok(_) => Json(serde_json::json!({"success": true})).into_response(),
        Err(e) => {
            state.jobs.revert_retry(&id, &e);
            (StatusCode::CONFLICT, Json(serde_json::json!({"error": e}))).into_response()
        }
    }
}

/// Record `path` (as the watcher spells it) with its current size and mtime.
/// A source that cannot be stat'ed is gone, and there is nothing to hold.
async fn remember_cancelled_source(pool: &SqlitePool, path: String) {
    let stat_path = path.clone();
    let stat = tokio::task::spawn_blocking(move || {
        let meta = std::fs::metadata(&stat_path).ok()?;
        let mtime = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        Some((meta.len(), mtime))
    })
    .await
    .ok()
    .flatten();
    if let Some((size, mtime)) = stat {
        if let Err(e) = db::record_cancelled_source(pool, &path, size, mtime).await {
            tracing::warn!("Could not remember the cancel of {}: {}", path, e);
        }
    }
}

fn retry_refused(e: crate::jobs::RetryError) -> Response {
    match e {
        crate::jobs::RetryError::NotFound => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "job not found"})),
        )
            .into_response(),
        crate::jobs::RetryError::NotRetryable(phase) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("Only a failed or skipped job can be retried; this one is {}", phase.as_str()),
                "phase": phase.as_str(),
            })),
        )
            .into_response(),
    }
}

async fn post_cancel_job(
    State(state): State<ServerState>,
    AssetId(id): AssetId,
) -> impl IntoResponse {
    use crate::jobs::CancelError;
    match state.jobs.request_cancel(&id) {
        Ok(()) => {
            state.service_handle.slots.forget(&id);
            // Handoff #1: an operator's cancel is remembered for this exact
            // file, so the next start asks before encoding it again. Only
            // here -- a service stop is not a cancel.
            if let Some(job) = state.jobs.get(&id) {
                remember_cancelled_source(&state.pool, job.input_path).await;
            }
            Json(serde_json::json!({ "success": true })).into_response()
        }
        Err(CancelError::NotFound) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("Job {} not found", id) })),
        )
            .into_response(),
        Err(CancelError::AlreadyFinished) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "The job has already finished" })),
        )
            .into_response(),
        Err(CancelError::Publishing) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "The job is publishing and can no longer be cancelled",
            })),
        )
            .into_response(),
    }
}

fn queue_status(state: &ServerState) -> serde_json::Value {
    let slots = &state.service_handle.slots;
    let since = slots.paused_since();
    serde_json::json!({
        "paused": since.is_some(),
        "paused_since": since,
        "waiting": slots.order().len(),
    })
}

/// The pause, and the waiting jobs in the order they will start.
async fn get_queue(State(state): State<ServerState>) -> Json<serde_json::Value> {
    let mut status = queue_status(&state);
    status["order"] = serde_json::json!(state.service_handle.slots.order());
    Json(status)
}

async fn post_pause_queue(State(state): State<ServerState>) -> Response {
    // Pausing again keeps the time of the first.
    let since = state.service_handle.slots.paused_since();
    set_queue_pause(state, since.or_else(|| Some(chrono::Utc::now().to_rfc3339()))).await
}

async fn post_resume_queue(State(state): State<ServerState>) -> Response {
    set_queue_pause(state, None).await
}

/// Saved first: a pause that a restart forgets would start encodes nobody
/// expects, so one that cannot be saved is refused.
async fn set_queue_pause(state: ServerState, since: Option<String>) -> Response {
    // To its end even if the client hangs up in between.
    let done = tokio::spawn(async move {
        let _one_at_a_time = state.queue_save.lock().await;
        let saved = since.clone().unwrap_or_default();
        db::meta_set(&state.pool, db::META_QUEUE_PAUSED, &saved).await?;
        state.service_handle.slots.pause(since);
        let status = queue_status(&state);
        state.jobs.broadcast("queue", &status.to_string());
        Ok::<_, sqlx::Error>(status)
    });
    match done.await {
        Ok(Ok(queue)) => Json(serde_json::json!({ "success": true, "queue": queue })).into_response(),
        other => {
            tracing::error!("Could not save the pause of the queue: {:?}", other);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "success": false,
                    "error": "The change could not be saved, so nothing changed",
                })),
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
struct PriorityUpdate {
    priority: crate::air_guard::Priority,
}

/// Only a job that waits has a priority. `now` takes the next free slot, also
/// while the queue is paused, but never a slot more than there are.
async fn put_job_priority(
    State(state): State<ServerState>,
    AssetId(id): AssetId,
    Json(body): Json<PriorityUpdate>,
) -> Response {
    // One at a time, so that what is shown is what holds.
    let _one_at_a_time = state.queue_save.lock().await;
    // Shown first: with "now" the job may start inside the second call, and a
    // job that has started shows no priority.
    let shown = state.jobs.set_priority(&id, body.priority);
    // One that waits for the end of another job takes it along to the slots.
    if shown && (state.service_handle.slots.set_priority(&id, body.priority) || state.jobs.is_parked(&id)) {
        return Json(serde_json::json!({ "success": true })).into_response();
    }
    if shown {
        state.jobs.set_priority(&id, Default::default());
    }
    let (status, error) = if state.jobs.get(&id).is_some() {
        (StatusCode::CONFLICT, "The job is not waiting in the queue")
    } else {
        (StatusCode::NOT_FOUND, "There is no such job")
    };
    (status, Json(serde_json::json!({ "success": false, "error": error }))).into_response()
}

#[derive(Deserialize)]
struct PlaceUpdate {
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    after: Option<String>,
}

/// Move a waiting job next to another one. By the name of the neighbour and not
/// by a number: the list the operator sees may be a second old.
async fn put_job_place(
    State(state): State<ServerState>,
    AssetId(id): AssetId,
    Json(body): Json<PlaceUpdate>,
) -> Response {
    let refused = |status, error: &str| (status, Json(serde_json::json!({ "success": false, "error": error }))).into_response();
    let (neighbour, before) = match (body.before, body.after) {
        (Some(n), None) => (n, true),
        (None, Some(n)) => (n, false),
        _ => return refused(StatusCode::UNPROCESSABLE_ENTITY, "one_of_before_or_after"),
    };
    if !is_canonical_uuid(&neighbour) {
        return reject_bad_id("job");
    }
    if neighbour == id {
        return refused(StatusCode::UNPROCESSABLE_ENTITY, "next_to_itself");
    }
    let _one_at_a_time = state.queue_save.lock().await;
    let slots = &state.service_handle.slots;
    let Some(priority) = slots.place(&id, &neighbour, before) else {
        if state.jobs.get(&id).is_none() || state.jobs.get(&neighbour).is_none() {
            return refused(StatusCode::NOT_FOUND, "There is no such job");
        }
        let answer = serde_json::json!({ "success": false, "error": "not_waiting", "order": slots.order() });
        return (StatusCode::CONFLICT, Json(answer)).into_response();
    };
    state.jobs.set_priority(&id, priority);
    // It may have started in between, and then it shows no priority.
    if !slots.waits(&id) && !state.jobs.is_parked(&id) {
        state.jobs.set_priority(&id, Default::default());
    }
    state.jobs.broadcast("queue", &queue_status(&state).to_string());
    Json(serde_json::json!({ "success": true, "order": slots.order() })).into_response()
}

async fn post_retry_all_failed(State(state): State<ServerState>) -> impl IntoResponse {
    let failed = state.jobs.failed();
    // One `exists()` per failed job, on a possibly slow network share, would
    // block a Tokio worker for as long as the whole sweep takes (F-07).
    let paths: Vec<std::path::PathBuf> =
        failed.iter().map(|j| j.input_path.clone().into()).collect();
    let present: Vec<bool> = match tokio::task::spawn_blocking(move || {
        paths.iter().map(|p| p.exists()).collect::<Vec<bool>>()
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            tracing::error!("bulk retry stat task failed: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal_error"})),
            )
                .into_response();
        }
    };

    let mut submitted = 0usize;
    let mut missing = 0usize;
    let mut errors = 0usize;
    for (i, job) in failed.iter().enumerate() {
        let path = std::path::PathBuf::from(&job.input_path);
        if !present.get(i).copied().unwrap_or(false) {
            missing += 1;
            continue;
        }
        // Same order as the single retry: requeue atomically, then dispatch.
        // A job retried individually since `failed()` was read is skipped
        // here instead of being dispatched a second time.
        if state
            .jobs
            .requeue_for_retry(&job.id, "Re-queued (bulk retry)")
            .is_err()
        {
            continue;
        }
        match state.service_handle.submit_retry(path, Some(job.id.clone())) {
            Ok(_) => submitted += 1,
            Err(e) => {
                state.jobs.revert_retry(&job.id, &e);
                errors += 1;
            }
        }
    }
    Json(serde_json::json!({
        "submitted": submitted,
        "source_missing": missing,
        "errors": errors,
    }))
    .into_response()
}

/// `POST /api/service/install` and `/uninstall` used to spawn
/// `powershell ... Start-Process sc.exe -Verb RunAs`, popping a UAC prompt on
/// the console session and, if approved, registering a LocalSystem service
/// whose binPath pointed at whatever directory the exe happened to live in.
/// Unauthenticated and reachable cross-site (F-02), that was a
/// social-engineering privilege-escalation path (F-04).
///
/// Service registration belongs to the installer. These stubs stay for one
/// release so an old cached UI gets a clear message instead of a bare 404.
async fn removed_service_endpoint() -> Response {
    (
        StatusCode::GONE,
        Json(serde_json::json!({
            "success": false,
            "error": "removed; use installer",
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct TrimRequest {
    trim_in_ms: i64,
    trim_out_ms: i64,
}

#[derive(Deserialize)]
struct RatingRequest {
    rating: String,
}

#[derive(Deserialize)]
struct TpRequest {
    tp: String,
}

#[derive(Deserialize)]
struct RenameRequest {
    display_name: String,
}

#[derive(Deserialize)]
struct MoveRequest {
    virtual_folder: String,
}

#[derive(Deserialize)]
struct SubclipRequest {
    display_name: String,
    trim_in_ms: i64,
    trim_out_ms: i64,
}

const MAX_BATCH_UUIDS: usize = 500;

/// `GET /api/assets` — a bounded page of the library (T2-7).
///
/// Three things changed and all three are about response size (F-06):
///
/// * `?limit=` / `?offset=`, defaulting to 1 000 and clamped to 5 000. There is
///   no way to ask for the whole library in one response any more.
/// * `keyframe_offsets` is `[]` unless `?fields=full`. It is the single largest
///   field on a row — tens of kilobytes for a feature — and a listing never
///   needs it. `GET /assets/{uuid}` and `POST /assets/batch` still send the
///   real array, which is what PlayOut's per-asset hydration reads.
/// * `X-Total-Count` says how many rows match, so a client knows whether there
///   is another page without asking for one.
///
/// The body is still a bare JSON array, so a client that ignores all of this
/// keeps parsing the response — it just stops at 1 000 rows.
/// A weak validator for a JSON body: its length and a 64-bit hash of it.
///
/// Derived from the body rather than from a "library changed" counter on
/// purpose. A counter has to be incremented by every mutator, and the one
/// mutator someone forgets to touch is a client that never sees its own edit
/// -- a silent, hard-to-reproduce staleness bug in the registry PlayOut treats
/// as its source of truth. Hashing the body cannot go stale by construction:
/// if the bytes differ, the validator differs. The server still runs the query
/// and serialises the page; what a 304 saves is the transfer, which is the
/// expensive part for a client that refetches a whole library after every
/// trim or rename.
/// SipHash rather than FNV-1a, measured on a 2.2 MB listing body: 0.59 ms
/// against 2.70 ms, because FNV consumes one byte at a time. That is the
/// difference between the validator costing a sixth of the serialisation and
/// costing three quarters of it, on the request PlayOut makes most.
///
/// `DefaultHasher::new()` is deterministic (unlike `RandomState`), so two
/// requests to the same process agree. Its algorithm is explicitly not
/// guaranteed stable across Rust releases, which is fine here: a validator
/// that changes across a rebuild costs one extra 200, never a stale body.
fn weak_etag_for_body(bytes: &[u8]) -> String {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hasher.write(bytes);
    format!("W/\"{:x}-{:x}\"", bytes.len(), hasher.finish())
}

/// Answer a GET whose body is already serialised, honouring `If-None-Match`.
///
/// `extra` headers (the `X-Total-Count` family) are sent on both the 200 and
/// the 304, because a client that reuses its cached page still needs them.
fn json_with_etag(
    headers: &header::HeaderMap,
    body: Vec<u8>,
    extra: Vec<(&'static str, String)>,
) -> Response {
    let etag = weak_etag_for_body(&body);

    let mut builder = Response::builder();
    for (name, value) in &extra {
        builder = builder.header(*name, value);
    }
    builder = builder
        .header(header::ETAG, &etag)
        // A validator is only useful if the client is allowed to revalidate.
        .header(header::CACHE_CONTROL, "no-cache");

    if if_none_match_matches(headers, &etag) {
        return builder
            .status(StatusCode::NOT_MODIFIED)
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    builder
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn list_assets(
    State(state): State<ServerState>,
    headers: header::HeaderMap,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let status_filter = params.get("status").map(|s| s.as_str());
    let limit = db::clamp_asset_limit(params.get("limit").and_then(|v| v.parse::<i64>().ok()));
    let offset = params
        .get("offset")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);
    let full = params.get("fields").map(|f| f == "full").unwrap_or(false);

    match db::find_page(&state.pool, status_filter, limit, offset).await {
        Ok(page) => {
            let response: Vec<AssetResponse> = page
                .assets
                .into_iter()
                .map(|a| {
                    let mut r = AssetResponse::from(a);
                    if !full {
                        r.keyframe_offsets = Vec::new();
                    }
                    r
                })
                .collect();
            let extra = vec![
                ("X-Total-Count", page.total.to_string()),
                ("X-Limit", limit.to_string()),
                ("X-Offset", offset.to_string()),
            ];
            match serde_json::to_vec(&response) {
                // Additive: a client that sends no `If-None-Match` gets the
                // same 200 and the same body it always did.
                Ok(body) => json_with_etag(&headers, body, extra),
                Err(e) => {
                    tracing::error!("failed to serialise the asset page: {}", e);
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({"error": "serialization error"})),
                    )
                        .into_response()
                }
            }
        }
        Err(e) => {
            tracing::error!("DB error on list_assets: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn get_thumb(state: State<ServerState>, id: AssetId, uri: axum::http::Uri) -> Response {
    preview(state, id, uri, crate::previews::Kind::Thumb).await
}

async fn get_filmstrip(state: State<ServerState>, id: AssetId, uri: axum::http::Uri) -> Response {
    preview(state, id, uri, crate::previews::Kind::Filmstrip).await
}

async fn get_waveform(state: State<ServerState>, id: AssetId, uri: axum::http::Uri) -> Response {
    preview(state, id, uri, crate::previews::Kind::Waveform).await
}

/// A file of `previews.rs`, also for an asset in the recycle bin. With the
/// address from the asset a client may keep it: another picture has another one.
async fn preview(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
    uri: axum::http::Uri,
    kind: crate::previews::Kind,
) -> Response {
    use crate::previews::{self, Kind};
    let asset = match db::find_by_uuid_raw(&state.pool, &uuid).await {
        Ok(a) => a,
        Err(e) => {
            tracing::error!("DB error on a preview: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response();
        }
    };
    let file = asset.and_then(|a| {
        let shared = previews::shared_of(&a).unwrap_or_default();
        let there = match kind {
            Kind::Thumb => previews::valid_thumb(&a).is_some(),
            Kind::Filmstrip => shared.filmstrip,
            Kind::Waveform => shared.waveform,
        };
        let dir = previews::dir_of(&state.pool).filter(|_| there)?;
        Some(previews::file_of(&dir, kind, &a.uuid, &a.current_path))
    });
    let bytes = match file {
        Some(f) => tokio::fs::read(f).await.ok(),
        None => None,
    };
    let Some(bytes) = bytes else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no preview"})),
        )
            .into_response();
    };
    let keep = if uri.query().is_some_and(|q| q.contains("v=")) {
        "private, max-age=31536000, immutable"
    } else {
        "private, no-cache"
    };
    (
        [
            (header::CONTENT_TYPE, kind.content_type()),
            (header::CACHE_CONTROL, keep),
        ],
        bytes,
    )
        .into_response()
}

/// Make the previews of this one asset, also in the light profile. They come
/// later, with `assets_changed`.
async fn post_asset_previews(State(state): State<ServerState>, AssetId(uuid): AssetId) -> Response {
    use crate::previews;
    let conflict = |error: &str| {
        (StatusCode::CONFLICT, Json(serde_json::json!({ "success": false, "error": error }))).into_response()
    };
    let accepted = || (StatusCode::ACCEPTED, Json(serde_json::json!({ "success": true }))).into_response();
    let database_error = |e: sqlx::Error| {
        tracing::error!("DB error on the previews of an asset: {}", e);
        (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": "database error"}))).into_response()
    };
    let asset = match db::find_by_uuid(&state.pool, &uuid).await {
        Ok(Some(a)) => a,
        Ok(None) => {
            return (StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "asset not found"}))).into_response()
        }
        Err(e) => return database_error(e),
    };
    if state.config.lock().performance.previews == crate::config::Switch::Off {
        return conflict("previews_off");
    }
    // What `preview_candidates` takes.
    let published = matches!(asset.status.as_str(), "ready" | "error");
    if !published || asset.duration_ms <= 0 || asset.current_path.is_empty() {
        return conflict("not_ready");
    }
    // A file without sound lacks nothing. What could not be made does.
    let shared = previews::shared_of(&asset);
    if previews::valid_thumb(&asset).is_some() && shared.is_some_and(|s| s.is_complete()) {
        return accepted();
    }
    let failed = shared.is_some_and(|s| !s.is_complete());
    if let Err(e) = db::forget_failed_previews(&state.pool, &uuid, failed).await {
        return database_error(e);
    }
    match state.service_handle.make_previews_of(&uuid) {
        Ok(()) => accepted(),
        Err(error) => conflict(error),
    }
}

async fn get_asset(
    State(state): State<ServerState>,
    headers: header::HeaderMap,
    AssetId(uuid): AssetId,
) -> impl IntoResponse {
    match db::find_by_uuid(&state.pool, &uuid).await {
        Ok(Some(asset)) => match serde_json::to_vec(&AssetResponse::from(asset)) {
            Ok(body) => json_with_etag(&headers, body, Vec::new()),
            Err(e) => {
                tracing::error!("failed to serialise an asset: {}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "serialization error"})),
                )
                    .into_response()
            }
        },
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "asset not found"})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error on get_asset: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn put_trim(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
    Json(body): Json<TrimRequest>,
) -> impl IntoResponse {
    if body.trim_in_ms < 0 {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "trim_in_ms must be non-negative"})),
        )
            .into_response();
    }

    // Until the trim is written it is about the file whose length is read here.
    let same_file = db::file_change().await;
    let asset = match db::find_by_uuid(&state.pool, &uuid).await {
        Ok(Some(a)) => a,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "asset not found"})),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!("DB error on put_trim fetch: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response();
        }
    };

    let duration_ms = asset.duration_ms;
    if duration_ms <= 0 {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "asset has no resolved duration; cannot set trim"})),
        )
            .into_response();
    }

    let effective_out = if body.trim_out_ms <= 0 {
        duration_ms
    } else {
        body.trim_out_ms
    };

    if effective_out <= body.trim_in_ms {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "trim_out_ms must be greater than trim_in_ms"})),
        )
            .into_response();
    }

    if effective_out > duration_ms {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": format!("trim_out_ms ({}) exceeds duration_ms ({})", effective_out, duration_ms)})),
        ).into_response();
    }

    let set = db::set_trim(&state.pool, &uuid, body.trim_in_ms, effective_out).await;
    drop(same_file);

    // C-12. The sidecar is PlayOut's copy for when this service is down. A
    // sub-clip has none of its own (C-11). Best effort: the registry is the
    // authority, and a failed patch only leaves the offline copy stale.
    if matches!(set, Ok(true)) && asset.parent_uuid.is_none() && !asset.current_path.is_empty() {
        let media_path = std::path::PathBuf::from(&asset.current_path);
        let (sidecar_uuid, trim_in_ms) = (uuid.clone(), body.trim_in_ms);
        let patched = tokio::task::spawn_blocking(move || {
            crate::identity::patch_sidecar_trim(&media_path, &sidecar_uuid, trim_in_ms, effective_out)
        })
        .await;
        match patched {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::warn!(uuid = %uuid, "Trim saved; the sidecar could not follow: {}", e),
            Err(e) => tracing::warn!(uuid = %uuid, "Trim saved; the sidecar patch did not run: {}", e),
        }
    }

    match set {
        Ok(true) => match db::find_by_uuid(&state.pool, &uuid).await {
            Ok(Some(asset)) => (StatusCode::OK, Json(AssetResponse::from(asset))).into_response(),
            Ok(None) => (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "asset not found"})),
            )
                .into_response(),
            Err(e) => {
                tracing::error!("DB error on put_trim fetch: {}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "database error"})),
                )
                    .into_response()
            }
        },
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "asset not found"})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error on put_trim: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn put_rating(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
    Json(body): Json<RatingRequest>,
) -> impl IntoResponse {
    if !db::is_valid_rating(&body.rating) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "invalid rating; must be one of K, 8, 12, 16, 18"})),
        )
            .into_response();
    }
    match db::set_rating(&state.pool, &uuid, &body.rating).await {
        Ok(true) => match db::find_by_uuid(&state.pool, &uuid).await {
            Ok(Some(asset)) => (StatusCode::OK, Json(AssetResponse::from(asset))).into_response(),
            Ok(None) => (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "asset not found"})),
            )
                .into_response(),
            Err(e) => {
                tracing::error!("DB error on put_rating fetch: {}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "database error"})),
                )
                    .into_response()
            }
        },
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "asset not found"})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error on put_rating: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn put_tp(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
    Json(body): Json<TpRequest>,
) -> impl IntoResponse {
    if !is_valid_tp(&body.tp) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "invalid tp"})),
        )
            .into_response();
    }
    match db::set_tp(&state.pool, &uuid, &body.tp).await {
        Ok(true) => match db::find_by_uuid(&state.pool, &uuid).await {
            Ok(Some(asset)) => (StatusCode::OK, Json(AssetResponse::from(asset))).into_response(),
            Ok(None) => (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "asset not found"})),
            )
                .into_response(),
            Err(e) => {
                tracing::error!("DB error on put_tp fetch: {}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "database error"})),
                )
                    .into_response()
            }
        },
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "asset not found"})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error on put_tp: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn post_subclip(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
    Json(body): Json<SubclipRequest>,
) -> impl IntoResponse {
    if !is_valid_display_name(&body.display_name) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": format!(
                "display_name must be 1-{} characters, trimmed, with no control characters",
                db::MAX_DISPLAY_NAME_LEN
            )})),
        )
            .into_response();
    }
    if body.trim_in_ms < 0 {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "trim_in_ms must be non-negative"})),
        )
            .into_response();
    }

    let _same_file = db::file_change().await;
    let parent = match db::find_by_uuid(&state.pool, &uuid).await {
        Ok(Some(a)) => a,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "parent asset not found"})),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!("DB error on post_subclip parent fetch: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response();
        }
    };

    let duration_ms = parent.duration_ms;
    if duration_ms <= 0 {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "parent asset has no resolved duration"})),
        )
            .into_response();
    }

    let effective_out = if body.trim_out_ms <= 0 {
        duration_ms
    } else {
        body.trim_out_ms
    };

    if effective_out <= body.trim_in_ms {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "trim_out_ms must be greater than trim_in_ms"})),
        )
            .into_response();
    }
    if effective_out > duration_ms {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": format!("trim_out_ms ({}) exceeds parent duration_ms ({})", effective_out, duration_ms)})),
        ).into_response();
    }

    let parent_offsets: Vec<i64> =
        serde_json::from_str(&parent.keyframe_offsets_json).unwrap_or_default();
    let parent_fps = if parent.fps_den > 0 {
        parent.fps_num as f64 / parent.fps_den as f64
    } else {
        parent.fps
    };
    let sub_mezzanine_ok = parent.mezzanine_ok;
    let sub_warnings = db::subclip_keyframe_warnings(
        parent.mezzanine_ok,
        &parent_offsets,
        parent_fps,
        body.trim_in_ms,
    );

    let warnings_json = serde_json::to_string(&sub_warnings).unwrap_or_else(|_| "[]".to_string());

    let new_uuid = uuid::Uuid::new_v4().to_string();
    match db::create_subclip(
        &state.pool,
        &new_uuid,
        &uuid,
        &body.display_name,
        body.trim_in_ms,
        effective_out,
        sub_mezzanine_ok,
        &warnings_json,
    )
    .await
    {
        Ok(Some(asset)) => (StatusCode::CREATED, Json(AssetResponse::from(asset))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "parent asset not found"})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error on post_subclip: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct TrashFolderRequest {
    pub folder_path: String,
}

#[derive(Debug, Deserialize, Default)]
pub struct RestoreAssetRequest {
    #[serde(default)]
    pub target_folder: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RestoreFolderRequest {
    pub folder_path: String,
    #[serde(default)]
    pub fallback_to_root: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct PurgeFolderRequest {
    pub folder_path: String,
}

#[derive(Debug, Deserialize, Default)]
pub struct AutoPurgeRequest {
    #[serde(default)]
    pub policy: Option<String>,
    #[serde(default)]
    pub max_age_days: Option<u32>,
}

async fn get_recycle_bin(State(state): State<ServerState>, params: PageQuery) -> impl IntoResponse {
    let (limit, offset) = page_params(&params);
    match db::recycle_bin_page(&state.pool, limit, offset).await {
        Ok(page) => {
            let responses: Vec<AssetResponse> =
                page.assets.into_iter().map(AssetResponse::from).collect();
            ([("X-Total-Count", page.total.to_string())], Json(responses)).into_response()
        }
        Err(e) => {
            tracing::error!("DB error on get_recycle_bin: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn post_trash_asset(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
) -> impl IntoResponse {
    match db::trash_asset(&state.pool, &uuid).await {
        Ok(true) => (
            StatusCode::OK,
            Json(serde_json::json!({"success": true, "uuid": uuid, "trashed": true})),
        )
            .into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "asset not found or already trashed"})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error on post_trash_asset: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn post_trash_folder(
    State(state): State<ServerState>,
    Json(body): Json<TrashFolderRequest>,
) -> impl IntoResponse {
    if !db::is_valid_virtual_folder(&body.folder_path) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "invalid folder_path"})),
        )
            .into_response();
    }
    match db::trash_folder(&state.pool, &body.folder_path).await {
        Ok(count) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "success": true,
                "folder_path": body.folder_path,
                "trashed_count": count
            })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error on post_trash_folder: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn post_restore_asset(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
    body: Option<Json<RestoreAssetRequest>>,
) -> impl IntoResponse {
    let target = body.and_then(|b| b.target_folder.clone());
    // An invalid target used to be silently downgraded to "/", which moved the
    // asset somewhere the caller never asked for (F-08).
    if let Some(t) = target.as_deref() {
        if !db::is_valid_virtual_folder(t) {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({"error": "invalid target_folder"})),
            )
                .into_response();
        }
    }
    match db::restore_asset(&state.pool, &uuid, target.as_deref()).await {
        Ok(Some(asset)) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "success": true,
                "asset": AssetResponse::from(asset)
            })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "asset not found in recycle bin"})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error on post_restore_asset: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn post_restore_folder(
    State(state): State<ServerState>,
    Json(body): Json<RestoreFolderRequest>,
) -> impl IntoResponse {
    if !db::is_valid_virtual_folder(&body.folder_path) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "invalid folder_path"})),
        )
            .into_response();
    }
    let fallback = body.fallback_to_root.unwrap_or(false);
    match db::restore_folder(&state.pool, &body.folder_path, fallback).await {
        Ok(count) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "success": true,
                "folder_path": body.folder_path,
                "restored_count": count,
                "fallback_to_root": fallback
            })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error on post_restore_folder: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

/// How far a single-asset purge should go.
#[derive(Debug, Deserialize, Default)]
struct PurgeQuery {
    /// `false` removes the registry row and leaves the mezzanine on disk;
    /// `true` removes both. Omitted keeps the historical behaviour, so existing
    /// callers -- PlayOut among them -- are unaffected.
    delete_file: Option<bool>,
    /// `true` deletes nothing, 409 `not_in_bin`, when somebody has restored
    /// the asset since the caller saw it in the recycle bin.
    #[serde(default)]
    only_binned: bool,
    /// Also a file that an asset played until a short time ago. Without it 409
    /// `recently_replaced`, and nothing is deleted.
    #[serde(default)]
    confirm_replaced: bool,
}

/// Clear the recorded QC verdict on an asset, so its source is examined again.
///
/// The escape hatch for the skip. The service refuses to re-encode media whose
/// exact bytes already failed under the exact current settings; this is how an
/// operator overrides that for one asset without having to change a setting or
/// delete the row.
///
/// Not behind `X-Confirm-Destructive`: it deletes nothing and its worst case is
/// one wasted encode.
async fn post_clear_verdict(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
) -> impl IntoResponse {
    match db::clear_qc_verdict(&state.pool, &uuid).await {
        Ok(true) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "cleared": true,
                "detail": "This media will be examined again the next time it is offered."
            })),
        )
            .into_response(),
        Ok(false) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "cleared": false,
                "detail": "No recorded verdict on this asset; nothing was skipping it."
            })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error clearing the QC verdict for {}: {}", uuid, e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn delete_purge_asset(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
    Query(q): Query<PurgeQuery>,
) -> impl IntoResponse {
    // The caller decides, because "take this off the list" and "delete the
    // broadcast master" are different intentions and only the operator knows
    // which one they have. Absent the parameter, behave exactly as before.
    let mode = match q.delete_file {
        Some(false) if q.confirm_replaced => db::PurgeMode::KeepMediaAlsoIfReplaced,
        Some(false) => db::PurgeMode::KeepMedia,
        Some(true) | None if q.confirm_replaced => db::PurgeMode::DeleteMediaAlsoIfReplaced,
        Some(true) | None => db::PurgeMode::DeleteMediaIfUnreferenced,
    };
    let cfg = state.config.lock().clone();
    let target_dir = if !cfg.paths.target_folder.is_empty() {
        Some(std::path::Path::new(&cfg.paths.target_folder))
    } else {
        None
    };
    let watch_dir = if !cfg.paths.watch_folder.is_empty() {
        Some(std::path::Path::new(&cfg.paths.watch_folder))
    } else {
        None
    };

    let purged = if q.only_binned {
        db::purge_binned_asset_with_context(&state.pool, &uuid, mode, target_dir, watch_dir).await
    } else {
        db::purge_single_asset_with_context(&state.pool, &uuid, mode, target_dir, watch_dir).await
    };
    match purged {
        Ok(result) => {
            let kept = result.rows_deleted == 0 && result.warnings.iter().any(|w| w.starts_with(db::RECENTLY_REPLACED));
            if kept || result.warnings == ["not_in_bin"] {
                let error = if kept { db::RECENTLY_REPLACED } else { "not_in_bin" };
                (StatusCode::CONFLICT, Json(serde_json::json!({"error": error, "result": result}))).into_response()
            } else if result.rows_deleted == 0 {
                (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({"error": "asset not found", "result": result})),
                )
                    .into_response()
            } else {
                (StatusCode::OK, Json(result)).into_response()
            }
        }
        Err(e) => {
            tracing::error!("DB error during asset purge: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn post_regenerate_sidecar(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
) -> impl IntoResponse {
    match db::find_by_uuid(&state.pool, &uuid).await {
        Ok(Some(asset)) => {
            if asset.current_path.is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": "Asset has no current_path"})),
                )
                    .into_response();
            }
            // ffprobe, `exists()` and the sidecar write all block; PlayOut
            // writes error bodies verbatim into its diagnostics log, so
            // internal paths and OS error strings stay in `tracing`
            // (F-07, F-09).
            let asset_for_task = asset.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                // Re-probes the mezzanine rather than filling the payload from
                // the registry row and hard-coding the rest (T3-5, F-27).
                let (tools, _) = crate::bootstrap::audit_toolchain();
                crate::identity::rebuild_sidecar_from_media(&asset_for_task, &tools)
            })
            .await;

            match outcome {
                Ok(Ok(path)) => {
                    // The probe takes time, and it may be of the other one now.
                    crate::replace::sidecar_was_written(&state.pool, &uuid, &asset.current_path).await;
                    tracing::info!("Regenerated sidecar for asset '{}': {}", uuid, path.display());
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "ok": true,
                            "uuid": uuid,
                        })),
                    )
                        .into_response()
                }
                Ok(Err(crate::identity::SidecarRebuildError::MezzanineMissing)) => {
                    tracing::warn!(
                        "Sidecar regen for '{}': mezzanine missing at {}",
                        uuid,
                        asset.current_path
                    );
                    (
                        StatusCode::NOT_FOUND,
                        Json(serde_json::json!({"error": "mezzanine_missing"})),
                    )
                        .into_response()
                }
                Ok(Err(crate::identity::SidecarRebuildError::ProbeUnavailable(e))) => {
                    // 503, not 500: the request is fine and will work once
                    // ffprobe is available. The alternative -- writing the
                    // sidecar with fabricated stream properties -- is what T3-5
                    // removed, and a plausible wrong sidecar is worse than a
                    // missing one because nothing downstream can tell.
                    tracing::error!(
                        "Sidecar regen for '{}' could not probe the mezzanine: {}",
                        uuid,
                        e
                    );
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(serde_json::json!({"error": "probe_unavailable"})),
                    )
                        .into_response()
                }
                Ok(Err(crate::identity::SidecarRebuildError::Subclip { parent_uuid })) => {
                    // 409: the request is well-formed but contradicts what the
                    // asset is. The parent's sidecar is the one to regenerate.
                    (
                        StatusCode::CONFLICT,
                        Json(serde_json::json!({
                            "error": "subclip_has_no_sidecar",
                            "parent_uuid": parent_uuid,
                        })),
                    )
                        .into_response()
                }
                Ok(Err(crate::identity::SidecarRebuildError::WriteFailed(e))) => {
                    tracing::error!("Failed to rebuild sidecar for '{}': {}", uuid, e);
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({"error": "sidecar_write_failed"})),
                    )
                        .into_response()
                }
                Err(e) => {
                    tracing::error!("Sidecar regen task failed for '{}': {}", uuid, e);
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({"error": "internal_error"})),
                    )
                        .into_response()
                }
            }
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "Asset not found"})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error looking up asset for sidecar regen: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "Database error"})),
            )
                .into_response()
        }
    }
}

async fn delete_purge_folder(
    State(state): State<ServerState>,
    Json(body): Json<PurgeFolderRequest>,
) -> impl IntoResponse {
    if !db::is_valid_virtual_folder(&body.folder_path) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "invalid folder_path"})),
        )
            .into_response();
    }
    // `preserve_subclips_on_purge` used to choose between two enum variants
    // that evaluated to the identical rule, so it never changed anything.
    // Sub-clips are protected by the reference count on the media path, which
    // is not a setting and cannot be switched off.
    let mode = db::PurgeMode::DeleteMediaIfUnreferenced;
    let cfg = state.config.lock().clone();
    let target_dir = if !cfg.paths.target_folder.is_empty() {
        Some(std::path::Path::new(&cfg.paths.target_folder))
    } else {
        None
    };
    let watch_dir = if !cfg.paths.watch_folder.is_empty() {
        Some(std::path::Path::new(&cfg.paths.watch_folder))
    } else {
        None
    };

    match db::purge_folder_with_context(&state.pool, &body.folder_path, mode, target_dir, watch_dir).await {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(e) => {
            tracing::error!("DB error during folder purge: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn delete_empty_recycle_bin(State(state): State<ServerState>) -> impl IntoResponse {
    // `preserve_subclips_on_purge` used to choose between two enum variants
    // that evaluated to the identical rule, so it never changed anything.
    // Sub-clips are protected by the reference count on the media path, which
    // is not a setting and cannot be switched off.
    let mode = db::PurgeMode::DeleteMediaIfUnreferenced;
    let cfg = state.config.lock().clone();
    let target_dir = if !cfg.paths.target_folder.is_empty() {
        Some(std::path::Path::new(&cfg.paths.target_folder))
    } else {
        None
    };
    let watch_dir = if !cfg.paths.watch_folder.is_empty() {
        Some(std::path::Path::new(&cfg.paths.watch_folder))
    } else {
        None
    };

    match db::purge_recycle_bin_with_context(&state.pool, mode, target_dir, watch_dir).await {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(e) => {
            tracing::error!("DB error during empty recycle bin: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn post_auto_purge(
    State(state): State<ServerState>,
    Json(body): Json<AutoPurgeRequest>,
) -> impl IntoResponse {
    let days = if let Some(ref pol) = body.policy {
        match pol.to_ascii_lowercase().as_str() {
            "disabled" | "none" => 0,
            "1week" | "7days" | "7d" => 7,
            "2weeks" | "14days" | "14d" => 14,
            "3weeks" | "21days" | "21d" => 21,
            "1month" | "30days" | "30d" => 30,
            _ => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(serde_json::json!({"error": "invalid policy, must be one of: disabled, 1week, 2weeks, 3weeks, 1month"})),
                )
                    .into_response();
            }
        }
    } else if let Some(d) = body.max_age_days {
        if d != 0 && d != 7 && d != 14 && d != 21 && d != 30 {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({"error": "max_age_days must be 0, 7, 14, 21, or 30"})),
            )
                .into_response();
        }
        d
    } else {
        0
    };

    // `preserve_subclips_on_purge` used to choose between two enum variants
    // that evaluated to the identical rule, so it never changed anything.
    // Sub-clips are protected by the reference count on the media path, which
    // is not a setting and cannot be switched off.
    let mode = db::PurgeMode::DeleteMediaIfUnreferenced;
    let cfg = state.config.lock().clone();
    let target_dir = if !cfg.paths.target_folder.is_empty() {
        Some(std::path::Path::new(&cfg.paths.target_folder))
    } else {
        None
    };
    let watch_dir = if !cfg.paths.watch_folder.is_empty() {
        Some(std::path::Path::new(&cfg.paths.watch_folder))
    } else {
        None
    };

    match db::auto_purge_expired_with_context(&state.pool, days, mode, target_dir, watch_dir).await {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(e) => {
            tracing::error!("DB error during auto purge: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn put_rename(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
    Json(body): Json<RenameRequest>,
) -> impl IntoResponse {
    if !is_valid_display_name(&body.display_name) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": format!(
                "display_name must be 1-{} characters, trimmed, with no control characters",
                db::MAX_DISPLAY_NAME_LEN
            )})),
        )
            .into_response();
    }
    match db::set_display_name(&state.pool, &uuid, &body.display_name).await {
        Ok(true) => match db::find_by_uuid(&state.pool, &uuid).await {
            Ok(Some(asset)) => (StatusCode::OK, Json(AssetResponse::from(asset))).into_response(),
            Ok(None) => (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "asset not found"})),
            )
                .into_response(),
            Err(e) => {
                tracing::error!("DB error on put_rename fetch: {}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "database error"})),
                )
                    .into_response()
            }
        },
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "asset not found"})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error on put_rename: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn put_move(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
    Json(body): Json<MoveRequest>,
) -> impl IntoResponse {
    if !db::is_valid_virtual_folder(&body.virtual_folder) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "invalid virtual_folder; must start with '/', must not contain '..', and must not end with '/' unless root"})),
        )
            .into_response();
    }
    match db::set_virtual_folder(&state.pool, &uuid, &body.virtual_folder).await {
        Ok(true) => match db::find_by_uuid(&state.pool, &uuid).await {
            Ok(Some(asset)) => (StatusCode::OK, Json(AssetResponse::from(asset))).into_response(),
            Ok(None) => (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "asset not found"})),
            )
                .into_response(),
            Err(e) => {
                tracing::error!("DB error on put_move fetch: {}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "database error"})),
                )
                    .into_response()
            }
        },
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "asset not found"})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error on put_move: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn post_batch(
    State(state): State<ServerState>,
    Json(body): Json<Vec<String>>,
) -> impl IntoResponse {
    if body.len() > MAX_BATCH_UUIDS {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": format!("max {} UUIDs per batch request", MAX_BATCH_UUIDS)})),
        )
            .into_response();
    }

    let mut seen = HashSet::with_capacity(body.len());
    for uuid in &body {
        if !is_canonical_uuid(uuid) {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({"error": "invalid asset id in batch request"})),
            )
                .into_response();
        }
        if !seen.insert(uuid) {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({"error": "duplicate UUIDs in batch request"})),
            )
                .into_response();
        }
    }

    match db::find_batch(&state.pool, &body).await {
        Ok(assets) => {
            let map: serde_json::Map<String, serde_json::Value> = assets
                .into_iter()
                .map(|a| {
                    let uuid = a.uuid.clone();
                    let val = serde_json::to_value(AssetResponse::from(a)).unwrap_or_default();
                    (uuid, val)
                })
                .collect();
            (StatusCode::OK, Json(serde_json::Value::Object(map))).into_response()
        }
        Err(e) => {
            tracing::error!("DB error on post_batch: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

#[derive(serde::Deserialize)]
struct SetFolderColorRequest {
    virtual_folder: String,
    color: String,
}

async fn get_folder_colors(State(state): State<ServerState>) -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );

    match db::get_all_folder_colors(&state.pool).await {
        Ok(colors) => (StatusCode::OK, headers, Json(colors)).into_response(),
        Err(e) => {
            tracing::error!("DB error on get_folder_colors: {}", e);
            (StatusCode::OK, headers, Json(serde_json::json!([]))).into_response()
        }
    }
}

async fn put_folder_color(
    State(state): State<ServerState>,
    Json(body): Json<SetFolderColorRequest>,
) -> impl IntoResponse {
    if !db::is_valid_virtual_folder(&body.virtual_folder) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "invalid virtual_folder"})),
        )
            .into_response();
    }
    if !is_valid_folder_color(&body.color) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "invalid color; expected #rrggbb or a named colour"})),
        )
            .into_response();
    }
    match db::set_folder_color(&state.pool, &body.virtual_folder, &body.color).await {
        Ok(_) => StatusCode::OK.into_response(),
        Err(e) => {
            tracing::error!("DB error on put_folder_color: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

// ── DB Viewer API Handlers ───────────────────────────────────────────────────

/// `POST /api/db/backup` — take a registry snapshot now (T2-13).
///
/// Token-protected like every other `/api/**` route, but deliberately **not**
/// behind `X-Confirm-Destructive`: it creates a file and deletes nothing except
/// snapshots past the retention window. Making an operator jump through a
/// confirmation to take a backup is the wrong incentive.
async fn post_db_backup(State(state): State<ServerState>) -> impl IntoResponse {
    let pool = state.pool.clone();
    let data_dir = crate::paths::data_dir();

    match db::backup_now(&pool, &data_dir).await {
        Ok(path) => {
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            tracing::info!("Registry backup written: {} ({} bytes)", file_name, size);
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "success": true,
                    // The name, not the path: error bodies and success bodies
                    // alike stay free of filesystem paths (T1-4).
                    "file_name": file_name,
                    "size_bytes": size,
                })),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!("Registry backup failed: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"success": false, "error": "backup_failed"})),
            )
                .into_response()
        }
    }
}

async fn get_db_overview_handler(State(state): State<ServerState>) -> impl IntoResponse {
    match db::get_db_overview(&state.pool).await {
        Ok(overview) => {
            // Additive: an operator asking "when was this last backed up?" has
            // nowhere else to look.
            let backups = db::list_backups(&crate::paths::data_dir());
            let mut body = serde_json::to_value(&overview).unwrap_or(serde_json::json!({}));
            if let Some(obj) = body.as_object_mut() {
                obj.insert(
                    "backups".to_string(),
                    serde_json::to_value(&backups).unwrap_or(serde_json::json!([])),
                );
            }
            (StatusCode::OK, Json(body)).into_response()
        }
        Err(e) => {
            tracing::error!("DB error on get_db_overview: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn get_db_assets_handler(
    State(state): State<ServerState>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let filter = params.get("filter").map(|s| s.as_str());
    let search = params.get("search").map(|s| s.as_str());
    let limit = params.get("limit").and_then(|s| s.parse::<i64>().ok());
    let offset = params.get("offset").and_then(|s| s.parse::<i64>().ok());

    match db::query_db_assets(&state.pool, filter, search, limit, offset).await {
        Ok(page) => (StatusCode::OK, Json(page)).into_response(),
        Err(e) => {
            tracing::error!("DB error on get_db_assets: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn get_db_asset_detail_handler(
    State(state): State<ServerState>,
    AssetId(uuid): AssetId,
) -> impl IntoResponse {
    match db::get_db_asset_detail(&state.pool, &uuid).await {
        Ok(Some(detail)) => (StatusCode::OK, Json(detail)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "asset not found"})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error on get_db_asset_detail: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn get_db_jobs_handler(
    State(state): State<ServerState>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let state_filter = params.get("state").map(|s| s.as_str());
    let search = params.get("search").map(|s| s.as_str());
    let limit = params.get("limit").and_then(|s| s.parse::<i64>().ok());
    let offset = params.get("offset").and_then(|s| s.parse::<i64>().ok());

    match db::query_db_jobs(&state.pool, state_filter, search, limit, offset).await {
        Ok(page) => (StatusCode::OK, Json(page)).into_response(),
        Err(e) => {
            tracing::error!("DB error on get_db_jobs: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn get_db_job_detail_handler(
    State(state): State<ServerState>,
    AssetId(id): AssetId,
) -> impl IntoResponse {
    match db::get_db_job_detail(&state.pool, &id).await {
        Ok(Some(detail)) => (StatusCode::OK, Json(detail)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "job not found"})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("DB error on get_db_job_detail: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn get_db_folders_handler(State(state): State<ServerState>) -> impl IntoResponse {
    match db::get_db_folders(&state.pool).await {
        Ok(folders) => (StatusCode::OK, Json(folders)).into_response(),
        Err(e) => {
            tracing::error!("DB error on get_db_folders: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

async fn get_db_schema_handler(State(state): State<ServerState>) -> impl IntoResponse {
    match db::get_db_schema(&state.pool).await {
        Ok(schema) => (StatusCode::OK, Json(schema)).into_response(),
        Err(e) => {
            tracing::error!("DB error on get_db_schema: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// Audit lines written while `run` runs, as `(status, detail)`.
    async fn audited<F: std::future::Future>(run: F) -> (F::Output, Vec<(u64, String)>) {
        #[derive(Clone, Default)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let sink = Sink::default();
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish();
        let out = {
            let _scope = tracing::subscriber::set_default(subscriber);
            run.await
        };
        let text = String::from_utf8(sink.0.lock().clone()).unwrap();
        let lines = text
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .filter(|l| l["target"] == "audit")
            .map(|l| {
                let f = &l["fields"];
                (f["status"].as_u64().unwrap(), f["detail"].as_str().unwrap().to_string())
            })
            .collect();
        (out, lines)
    }

    fn audited_router(work: std::time::Duration) -> Router {
        Router::new()
            .route(
                "/api/x",
                axum::routing::put(move || async move {
                    tokio::time::sleep(work).await;
                    StatusCode::OK
                }),
            )
            .layer(axum::middleware::from_fn(audit_changes))
    }

    fn change(content_type: &str, body: axum::body::Body) -> axum::extract::Request {
        axum::http::Request::put("/api/x")
            .header(header::CONTENT_TYPE, content_type)
            .body(body)
            .unwrap()
    }

    /// hyper drops the request when the client hangs up. The change may have
    /// been made by then, so the line may not depend on an answer.
    #[tokio::test]
    async fn a_change_whose_client_went_away_is_still_audited() {
        use tower::ServiceExt;
        let app = audited_router(std::time::Duration::from_secs(60));
        let req = change("application/json", r#"{"trim_in_ms": 40}"#.into());
        let (_, lines) = audited(async {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(50), app.oneshot(req)).await;
        })
        .await;
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].0, 499);
        assert!(lines[0].1.starts_with("trim_in_ms=40 "), "{lines:?}");
    }

    /// The body is read outside `TimeoutLayer`, so it needs its own limit.
    #[tokio::test]
    async fn a_body_that_never_arrives_does_not_hold_the_request_open() {
        use tower::ServiceExt;
        let app = audited_router(std::time::Duration::ZERO);
        let stalled = axum::body::Body::from_stream(tokio_stream::pending::<
            Result<Vec<u8>, std::io::Error>,
        >());
        let (response, lines) = audited(tokio::time::timeout(
            std::time::Duration::from_secs(10),
            app.oneshot(change("application/json", stalled)),
        ))
        .await;
        let response = response.expect("answered in time").unwrap();
        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
        assert!(lines.is_empty(), "it never reached a route: {lines:?}");
    }

    #[tokio::test]
    async fn a_handler_that_panicked_is_not_blamed_on_the_client() {
        use tower::ServiceExt;
        async fn broken() {
            panic!("expected by this test")
        }
        let app = Router::new()
            .route("/api/x", axum::routing::put(broken))
            .layer(axum::middleware::from_fn(audit_changes));
        let req = change("application/json", "".into());
        // `spawn_local` keeps the panic, and the log subscriber, on this thread.
        let local = tokio::task::LocalSet::new();
        let (joined, lines) = audited(
            local.run_until(async { tokio::task::spawn_local(app.oneshot(req)).await }),
        )
        .await;
        assert!(joined.unwrap_err().is_panic());
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].0, 500);
        assert!(lines[0].1.starts_with("handler_panicked"), "{lines:?}");
    }

    #[tokio::test]
    async fn every_body_the_handlers_accept_leaves_a_trace_in_the_audit_line() {
        use tower::ServiceExt;
        for (content_type, body, detail) in [
            ("application/json; charset=utf-8", r#"{"rating": "K"}"#, r#"rating="K""#),
            ("application/vnd.x+json", r#"{"rating": "K"}"#, r#"rating="K""#),
            ("Application/JSON", r#"{"rating": "K"}"#, r#"rating="K""#),
            // serde takes a struct as an array too.
            ("application/json", "[40,80]", "body_not_shown"),
            ("application/json", "", ""),
        ] {
            let app = audited_router(std::time::Duration::ZERO);
            let (_, lines) = audited(app.oneshot(change(content_type, body.into()))).await;
            assert_eq!(lines, [(200, detail.to_string())], "{content_type} {body}");
        }
    }

    fn root() -> &'static Path {
        Path::new(if cfg!(windows) {
            r"C:\app\web-ui\dist"
        } else {
            "/app/web-ui/dist"
        })
    }

    #[test]
    fn safe_join_allows_plain_assets() {
        let p = safe_join(root(), "/assets/index-abc123.js").expect("allowed");
        assert!(p.starts_with(root()));
        assert!(p.ends_with("index-abc123.js"));
    }

    #[test]
    fn safe_join_rejects_dot_dot_traversal() {
        assert!(safe_join(root(), "/../config.toml").is_none());
        assert!(safe_join(root(), "/assets/../../media_assets.db").is_none());
        assert!(safe_join(root(), "/..%2fconfig.toml").is_some()); // not decoded => literal name
        assert!(safe_join(root(), "/a/b/../../../etc/passwd").is_none());
    }

    #[test]
    fn safe_join_rejects_absolute_and_drive_paths() {
        assert!(safe_join(root(), "/C:/Windows/win.ini").is_none());
        assert!(safe_join(root(), "/c:\\windows\\win.ini").is_none());
        assert!(safe_join(root(), "/index.html:stream").is_none());
    }

    #[test]
    fn safe_join_normalises_root_and_dot_segments() {
        assert_eq!(safe_join(root(), "/").unwrap(), root().to_path_buf());
        assert_eq!(safe_join(root(), "").unwrap(), root().to_path_buf());
        assert_eq!(
            safe_join(root(), "/./assets/./app.css").unwrap(),
            root().join("assets").join("app.css")
        );
    }

    #[test]
    fn safe_join_rejects_absurd_depth() {
        let deep = "/a".repeat(64);
        assert!(safe_join(root(), &deep).is_none());
    }

    #[test]
    fn destructive_route_table() {
        use axum::http::Method;

        let destructive = [
            (Method::DELETE, "/api/folders/purge"),
            (Method::DELETE, "/api/recycle-bin/purge"),
            (Method::DELETE, "/api/assets/3f2504e0-4f89-41d3-9a0c-0305e82c3301/purge"),
            (Method::POST, "/api/recycle-bin/auto-purge"),
            (Method::POST, "/api/folders/trash"),
            (Method::POST, "/api/jobs/retry-failed"),
            (Method::POST, "/api/service/stop"),
            (Method::PUT, "/api/config"),
            (Method::PUT, "/api/folders/trash"),
            // v2 resolves through the same table.
            (Method::DELETE, "/api/v2/folders/purge"),
            (Method::PUT, "/api/v2/config"),
        ];
        for (m, p) in destructive {
            assert!(is_destructive(&m, p), "{} {} should be destructive", m, p);
        }

        let safe = [
            (Method::GET, "/api/config"),
            (Method::GET, "/api/health"),
            (Method::GET, "/api/recycle-bin"),
            (Method::POST, "/api/service/start"),
            (Method::POST, "/api/folders/restore"),
            (Method::POST, "/api/assets/3f2504e0-4f89-41d3-9a0c-0305e82c3301/trash"),
            (Method::POST, "/api/assets/3f2504e0-4f89-41d3-9a0c-0305e82c3301/restore"),
            (Method::PUT, "/api/assets/3f2504e0-4f89-41d3-9a0c-0305e82c3301/rename"),
            (Method::DELETE, "/api/assets/3f2504e0-4f89-41d3-9a0c-0305e82c3301"),
            // A path that merely mentions purge is not a purge route.
            (Method::GET, "/api/db/assets?search=purge"),
            (Method::POST, "/purge"),
        ];
        for (m, p) in safe {
            assert!(!is_destructive(&m, p), "{} {} should not be destructive", m, p);
        }
    }

    #[test]
    fn the_db_viewer_alias_announces_its_asset_mutation() {
        use axum::http::Method;
        let u = "3f2504e0-4f89-41d3-9a0c-0305e82c3301";
        for p in [
            format!("/api/v2/db/assets/{u}/regenerate-sidecar"),
            format!("/api/db/assets/{u}/regenerate-sidecar"),
            format!("/api/v2/assets/{u}/regenerate-sidecar"),
        ] {
            assert_eq!(
                asset_mutation_scope(&Method::POST, &p),
                Some(Some(u.to_string())),
                "{p}"
            );
        }
        assert_eq!(
            asset_mutation_scope(&Method::POST, "/api/assets/batch"),
            None,
            "a read, whatever its method"
        );
        assert_eq!(
            asset_mutation_scope(&Method::POST, "/api/v2/db/backup"),
            None
        );
        assert_eq!(
            asset_mutation_scope(&Method::GET, &format!("/api/v2/db/assets/{u}")),
            None
        );
    }

    #[test]
    fn canonical_uuid_grammar() {
        assert!(is_canonical_uuid("3f2504e0-4f89-41d3-9a0c-0305e82c3301"));
        assert!(is_canonical_uuid("3F2504E0-4F89-41D3-9A0C-0305E82C3301"));

        for bad in [
            "",
            "3f2504e0-4f89-41d3-9a0c-0305e82c330",
            "3f2504e0-4f89-41d3-9a0c-0305e82c33011",
            "3f2504e04f8941d39a0c0305e82c3301",
            "3f2504e0-4f89-41d3-9a0c-0305e82c330g",
            "3f2504e0_4f89_41d3_9a0c_0305e82c3301",
            "../../config.toml",
            "' OR 1=1 --",
        ] {
            assert!(!is_canonical_uuid(bad), "{:?} must be rejected", bad);
        }
    }

    #[test]
    fn tp_grammar() {
        for ok in ["", "TP", "SHOW", "TP|18:00", "A,B.C [x] {y} \"z\"", "x"] {
            assert!(is_valid_tp(ok), "{:?} should be valid", ok);
        }
        for bad in [
            "<script>",
            "drop\u{0}table",
            "new\nline",
            "tab\there",
            "emoji \u{1F600}",
        ] {
            assert!(!is_valid_tp(bad), "{:?} should be invalid", bad);
        }
        assert!(is_valid_tp(&"x".repeat(MAX_TP_LEN)));
        assert!(!is_valid_tp(&"x".repeat(MAX_TP_LEN + 1)));
    }

    #[test]
    fn folder_color_grammar() {
        for ok in ["", "#a1b2c3", "#FFFFFF", "blue", "GREY"] {
            assert!(is_valid_folder_color(ok), "{:?} should be valid", ok);
        }
        for bad in [
            "#12345",
            "#1234567",
            "#gggggg",
            "rgb(1,2,3)",
            "red; background: url(http://evil.example/x)",
            "expression(alert(1))",
            "chartreuse",
        ] {
            assert!(!is_valid_folder_color(bad), "{:?} should be invalid", bad);
        }
    }

    #[test]
    fn display_name_grammar() {
        assert!(is_valid_display_name("Promo 2026 - Final"));
        assert!(is_valid_display_name("Ειδήσεις 20:00"));
        assert!(is_valid_display_name(&"x".repeat(db::MAX_DISPLAY_NAME_LEN)));

        for bad in [
            "",
            " leading",
            "trailing ",
            "line\nbreak",
            "bell\u{7}",
        ] {
            assert!(!is_valid_display_name(bad), "{:?} should be invalid", bad);
        }
        assert!(!is_valid_display_name(&"x".repeat(db::MAX_DISPLAY_NAME_LEN + 1)));
    }

    #[test]
    fn retry_input_path_rules() {
        let dir = std::env::temp_dir().join(format!("pt-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let watch = dir.join("watch");
        std::fs::create_dir_all(&watch).unwrap();
        let inside = watch.join("clip.mp4");
        std::fs::write(&inside, b"x").unwrap();
        let outside = dir.join("elsewhere.mp4");
        std::fs::write(&outside, b"x").unwrap();

        let more = dir.join("away");
        let watch_str = [more, watch.clone()];

        assert!(validate_retry_input_path(&inside.to_string_lossy(), &watch_str).is_ok());

        // A UNC path must be refused before anything touches the filesystem:
        // `exists()` on one leaks an NTLM handshake to the named host.
        assert_eq!(
            validate_retry_input_path("\\\\evil.example\\share\\x.mp4", &watch_str),
            Err("UNC paths are not accepted")
        );
        assert_eq!(
            validate_retry_input_path("//evil.example/share/x.mp4", &watch_str),
            Err("UNC paths are not accepted")
        );
        assert_eq!(
            validate_retry_input_path("relative/clip.mp4", &watch_str),
            Err("input_path must be absolute")
        );
        assert_eq!(
            validate_retry_input_path("", &watch_str),
            Err("input_path must not be empty")
        );
        assert_eq!(
            validate_retry_input_path(&outside.to_string_lossy(), &watch_str),
            Err("input_path must be inside the watch folder")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn patch_test_config(tag: &str) -> (AppConfig, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("pt-patch-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let watch = dir.join("watch");
        std::fs::create_dir_all(&watch).unwrap();
        let mut cfg = AppConfig::default();
        cfg.paths.watch_folder = watch.to_string_lossy().to_string();
        cfg.paths.target_folder = dir.join("target").to_string_lossy().to_string();
        assert!(cfg.validate().is_ok(), "fixture must be valid");
        (cfg, dir)
    }

    fn patch_from(json: serde_json::Value) -> ConfigUpdate {
        serde_json::from_value(json).expect("patch body")
    }

    #[test]
    fn config_patch_rejects_target_inside_watch() {
        let (cfg, dir) = patch_test_config("overlap");
        let nested = std::path::Path::new(&cfg.paths.watch_folder).join("out");
        let err = apply_config_patch(
            &cfg,
            patch_from(serde_json::json!({
                "paths": { "target_folder": nested.to_string_lossy() }
            })),
        )
        .expect_err("target inside watch must be rejected");
        assert!(err.contains("overlap"), "unexpected message: {}", err);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_patch_rejects_bad_ffmpeg_strings() {
        let (cfg, dir) = patch_test_config("ffstr");
        assert!(apply_config_patch(
            &cfg,
            patch_from(serde_json::json!({ "encoding": { "tune": "nope" } }))
        )
        .is_err());
        assert!(apply_config_patch(
            &cfg,
            patch_from(serde_json::json!({ "profile_a": { "maxrate": "15M -f null -" } }))
        )
        .is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The listener of this process is no other program, on whichever of its
    /// addresses the port is asked for.
    #[test]
    fn the_own_port_is_not_taken() {
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = held.local_addr().unwrap().port();
        let running = |bind: &str, port| Running {
            port,
            bind_address: bind.into(),
            server: Default::default(),
            logging: Default::default(),
        };
        for (now, next) in [
            ("127.0.0.1", "127.0.0.1"),
            ("127.0.0.1", "0.0.0.0"),
            ("0.0.0.0", "127.0.0.1"),
            ("localhost", "127.0.0.1"),
        ] {
            assert_eq!(listen_problem(next, now != next, Some(port), &running(now, port)), None, "{now} -> {next}");
        }
        assert_eq!(listen_problem("127.0.0.1", false, Some(port), &running("127.0.0.1", 1)), Some("port_taken"));

        // `0.0.0.0` has no v6 address there, so this is another program.
        #[cfg(windows)]
        {
            let held = std::net::TcpListener::bind("[::1]:0").unwrap();
            let port = held.local_addr().unwrap().port();
            assert_eq!(listen_problem("::1", true, Some(port), &running("0.0.0.0", port)), Some("port_taken"));
            assert_eq!(listen_problem("::1", true, Some(port), &running("::", port)), None);
        }
    }

    #[test]
    fn config_patch_ignores_caller_supplied_version() {
        let (cfg, dir) = patch_test_config("version");
        let before = cfg.version;
        let patched = apply_config_patch(&cfg, patch_from(serde_json::json!({ "version": 99 })))
            .expect("empty patch is valid");
        assert_eq!(patched.version, before, "version must be derived, not taken");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_patch_applies_valid_changes() {
        let (cfg, dir) = patch_test_config("apply");
        let patched = apply_config_patch(
            &cfg,
            patch_from(serde_json::json!({
                "encoding": { "preset": "veryfast", "tune": "film" },
                "ingestion": { "max_concurrency": 3 }
            })),
        )
        .expect("valid patch");
        assert_eq!(patched.encoding.preset, "veryfast");
        assert_eq!(patched.encoding.tune, "film");
        assert_eq!(patched.ingestion.max_concurrency, 3);
        assert!(patched.initialized);
        // The source config is untouched.
        assert_eq!(cfg.ingestion.max_concurrency, AppConfig::default().ingestion.max_concurrency);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn removed_service_endpoints_return_410() {
        let resp = removed_service_endpoint().await;
        assert_eq!(resp.status(), StatusCode::GONE);
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .expect("body");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(json["success"], serde_json::json!(false));
        assert_eq!(json["error"], serde_json::json!("removed; use installer"));
    }

    #[test]
    fn allowed_origins_cover_loopback_and_extras() {
        let list = allowed_origin_list(4353, &["http://localhost:5173/".to_string()]);
        assert!(list.contains(&"http://127.0.0.1:4353".to_string()));
        assert!(list.contains(&"http://localhost:4353".to_string()));
        assert!(list.contains(&"http://[::1]:4353".to_string()));
        assert!(list.contains(&"http://localhost:5173".to_string()));
        assert!(!list.iter().any(|o| o.contains("evil")));
    }

    #[test]
    fn failed_attempts_expire_and_stay_bounded() {
        let f = FailedAttempts::default();
        let t0 = std::time::Instant::now();
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        for _ in 0..MAX_FAILED_ATTEMPTS {
            assert!(f.record(ip("192.168.1.5"), t0).is_none());
        }
        let (wait, first) = f.record(ip("192.168.1.5"), t0).expect("over the limit");
        assert!(first && wait <= FAILED_ATTEMPT_WINDOW);
        assert!(!f.record(ip("192.168.1.5"), t0).expect("still over").1);
        // The same host over a dual-stack socket.
        assert!(f.record(ip("::ffff:192.168.1.5"), t0).is_some());
        assert!(f.record(ip("192.168.1.6"), t0).is_none(), "another address");
        assert!(f.record(ip("192.168.1.5"), t0 + FAILED_ATTEMPT_WINDOW).is_none());

        for i in 0..(MAX_TRACKED_ADDRESSES as u32 * 2) {
            f.record(std::net::Ipv4Addr::from(0x0a00_0000 + i).into(), t0);
        }
        assert!(f.seen.lock().len() <= MAX_TRACKED_ADDRESSES);
    }

    #[test]
    fn a_greek_computer_name_is_compared_as_clients_send_it() {
        assert_eq!(host_name_on_the_wire("MEDIA-PC."), "media-pc");
        let wire = host_name_on_the_wire("Εκπομπή");
        assert!(wire.starts_with("xn--") && wire.is_ascii(), "{wire}");
    }

    #[test]
    fn host_header_guard_accepts_only_loopback_names() {
        let rules = HostRules::new(4353, "127.0.0.1", &[]);
        assert!(rules.accepts("127.0.0.1:4353"));
        assert!(rules.accepts("localhost:4353"));
        assert!(rules.accepts("LOCALHOST"));
        assert!(rules.accepts("[::1]:4353"));
        assert!(rules.accepts("127.0.0.1"));

        assert!(!rules.accepts("evil.example"));
        assert!(!rules.accepts("evil.localtest.me:4353"));
        assert!(!rules.accepts("127.0.0.1:9999"));
        assert!(!rules.accepts("192.168.1.10:4353"));
        assert!(!rules.accepts("[::1:4353"));
    }

    #[test]
    fn content_type_is_derived_from_extension() {
        assert_eq!(
            content_type_for(Path::new("x/app.JS")),
            "application/javascript; charset=utf-8"
        );
        assert_eq!(
            content_type_for(Path::new("x/app.css")),
            "text/css; charset=utf-8"
        );
        assert_eq!(content_type_for(Path::new("x/logo.svg")), "image/svg+xml");
        assert_eq!(
            content_type_for(Path::new("x/blob")),
            "application/octet-stream"
        );
    }

    /// T-1 + T-7, at the point where the corrupt keyframe list did visible
    /// damage: the sub-clip alignment check.
    #[test]
    fn a_subclip_cut_on_a_keyframe_earns_no_warning() {
        // A corrected offsets list -- the one the T-1 backfill writes.
        let offsets = [0_i64, 2000, 4000, 6000];

        // 0 is the most common sub-clip IN there is, and it is a keyframe.
        assert!(db::subclip_keyframe_warnings(true, &offsets, 25.0, 0).is_empty());
        assert!(db::subclip_keyframe_warnings(true, &offsets, 25.0, 4000).is_empty());
        // Within half a frame either side.
        assert!(db::subclip_keyframe_warnings(true, &offsets, 25.0, 2015).is_empty());

        // And a genuinely off-keyframe IN still says so.
        assert_eq!(
            db::subclip_keyframe_warnings(true, &offsets, 25.0, 3000),
            vec!["trim_in_not_keyframe_aligned".to_string()]
        );
    }

    /// The list the broken parser produced for every real mezzanine. A sub-clip
    /// at 0 -- on a keyframe -- was flagged, because 0 had been dropped from
    /// the list. Every such warning in the field today is false; the backfill
    /// is what clears them.
    #[test]
    fn the_pre_backfill_offsets_are_what_made_the_warning_wrong() {
        let corrupt = [2000_i64, 4000, 6000];
        assert_eq!(
            db::subclip_keyframe_warnings(true, &corrupt, 25.0, 0),
            vec!["trim_in_not_keyframe_aligned".to_string()],
            "documents the old behaviour this fix and its backfill exist to undo"
        );
    }

    /// T-7. A parent whose keyframe scan produced nothing knows nothing about
    /// alignment, and must not pretend otherwise. The old guard tested the
    /// *string* `"[]"`, which is not empty, so it warned on every sub-clip of
    /// such a parent.
    #[test]
    fn a_parent_with_no_keyframes_does_not_warn_about_alignment() {
        assert!(db::subclip_keyframe_warnings(true, &[], 25.0, 3000).is_empty());
        // Nor does an unverified parent.
        assert!(db::subclip_keyframe_warnings(false, &[0, 2000], 25.0, 3000).is_empty());
    }
}
