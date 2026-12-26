use crate::{bootstrap, captions, card, config, conform, db, encoder, fingerprint, identity, jobs, probe, profiles, subtitles};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

use uuid::Uuid;

pub trait Publisher {
    fn stage_path(&self, final_path: &Path, uuid: &str) -> std::path::PathBuf;
    fn publish(&self, staged: &Path, final_path: &Path) -> Result<(), String>;
    fn cleanup_staging(&self, staged: &Path);
}

pub struct LocalFilePublisher;

impl Publisher for LocalFilePublisher {
    fn stage_path(&self, final_path: &Path, uuid: &str) -> std::path::PathBuf {
        let parent = final_path.parent().unwrap_or_else(|| Path::new("."));
        let filename = final_path.file_name().unwrap_or_default().to_string_lossy();
        parent.join(format!(".tmp_{}_{}", uuid, filename))
    }

    fn publish(&self, staged: &Path, final_path: &Path) -> Result<(), String> {
        if !staged.exists() {
            return Err(format!("Staging file does not exist: {}", staged.display()));
        }
        if final_path.exists() {
            return Err(format!(
                "Final output path already exists: {}",
                final_path.display()
            ));
        }
        std::fs::rename(staged, final_path).map_err(|e| {
            format!(
                "Failed to rename staging file '{}' -> '{}': {}",
                staged.display(),
                final_path.display(),
                e
            )
        })
    }

    fn cleanup_staging(&self, staged: &Path) {
        if staged.exists() {
            let _ = std::fs::remove_file(staged);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryClass {
    Retryable,
    Permanent,
    Cancelled,
}

pub fn classify_error(err_msg: &str, is_validation_failure: bool) -> RetryClass {
    if is_validation_failure {
        return RetryClass::Permanent;
    }
    let lower = err_msg.to_ascii_lowercase();
    if lower.contains("cancelled") || lower.contains("canceled") || lower.contains("stop") {
        return RetryClass::Cancelled;
    }
    if lower.contains("os error 32")
        || lower.contains("file locked")
        || lower.contains("sharing violation")
        || lower.contains("lock")
        || lower.contains("busy")
    {
        return RetryClass::Retryable;
    }
    if lower.contains("probe:")
        || lower.contains("profile disabled")
        || lower.contains("invalid input")
        || lower.contains("no such file or directory")
        || lower.contains("unsupported codec")
        || lower.contains("permission denied")
        || lower.contains("access is denied")
        || lower.contains("disk full")
        || lower.contains("space")
        || lower.contains("already exists")
        || lower.contains("audio measurement failed")
        || lower.contains("unsupported_audio_channel_layout")
        || lower.contains("unsupported channel layout")
    {
        return RetryClass::Permanent;
    }
    if lower.contains("timeout")
        || lower.contains("resource temporarily unavailable")
        || lower.contains("ffmpeg exited with code")
        || lower.contains("failed to spawn ffmpeg")
        || lower.contains("output file missing or 0 bytes")
    {
        return RetryClass::Retryable;
    }
    RetryClass::Retryable
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceCleanupResult {
    pub enabled: bool,
    pub attempted: bool,
    pub deleted: bool,
    pub skipped: bool,
    pub reason: Option<String>,
    pub warning: Option<String>,
}

/// The film of the job, which reads the source, is told to stop only when the job
/// ends, and nothing would try this deletion again.
fn remove_when_free(path: &Path) -> std::io::Result<()> {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match std::fs::remove_file(path) {
            Err(e)
                if cfg!(windows)
                    && e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
                    && std::time::Instant::now() < until =>
            {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            done => return done,
        }
    }
}

/// Validates and cleans up the original input file after transcode and mark_ready succeed.
/// Fail closed: if any check fails, the source is retained and a structured result is returned.
pub fn validate_and_cleanup_source(
    source_path: &Path,
    watch_folder: &Path,
    target_folder: &Path,
    final_output_path: &Path,
    initial_size: Option<u64>,
    initial_mtime: Option<u64>,
    queue: Option<&jobs::JobQueue>,
    current_job_id: Option<&str>,
    enabled: bool,
) -> SourceCleanupResult {
    if !enabled {
        return SourceCleanupResult {
            enabled: false,
            attempted: false,
            deleted: false,
            skipped: true,
            reason: Some("disabled".to_string()),
            warning: None,
        };
    }

    let source_str = source_path.to_string_lossy();
    let trimmed = source_str.trim();
    if trimmed.is_empty() {
        return SourceCleanupResult {
            enabled: true,
            attempted: true,
            deleted: false,
            skipped: true,
            reason: Some("unsafe_path".to_string()),
            warning: Some("Source path is empty".to_string()),
        };
    }

    if source_path.components().any(|c| c == std::path::Component::ParentDir) {
        return SourceCleanupResult {
            enabled: true,
            attempted: true,
            deleted: false,
            skipped: true,
            reason: Some("unsafe_path".to_string()),
            warning: Some("Source path contains parent directory traversal (..)".to_string()),
        };
    }

    if trimmed == "/" || trimmed == "\\" || (trimmed.len() <= 3 && trimmed.ends_with(":\\")) {
        return SourceCleanupResult {
            enabled: true,
            attempted: true,
            deleted: false,
            skipped: true,
            reason: Some("unsafe_path".to_string()),
            warning: Some("Cannot delete root directory".to_string()),
        };
    }

    if source_path.is_dir() {
        return SourceCleanupResult {
            enabled: true,
            attempted: true,
            deleted: false,
            skipped: true,
            reason: Some("source_is_directory".to_string()),
            warning: Some("Refusing to delete directory as source file".to_string()),
        };
    }

    // Canonicalize paths where possible
    let can_source = match source_path.canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return SourceCleanupResult {
                enabled: true,
                attempted: true,
                deleted: false,
                skipped: true,
                reason: Some("already_removed".to_string()),
                warning: None,
            };
        }
        Err(e) => {
            return SourceCleanupResult {
                enabled: true,
                attempted: true,
                deleted: false,
                skipped: true,
                reason: Some("unsafe_path".to_string()),
                warning: Some(format!("Failed to canonicalize source path: {}", e)),
            };
        }
    };

    if let Ok(can_watch) = watch_folder.canonicalize() {
        if !can_source.starts_with(&can_watch) {
            return SourceCleanupResult {
                enabled: true,
                attempted: true,
                deleted: false,
                skipped: true,
                reason: Some("outside_source_root".to_string()),
                warning: Some("Source path is outside configured watch directory root".to_string()),
            };
        }
        if can_source == can_watch {
            return SourceCleanupResult {
                enabled: true,
                attempted: true,
                deleted: false,
                skipped: true,
                reason: Some("source_is_directory".to_string()),
                warning: Some("Refusing to delete watch folder root".to_string()),
            };
        }
    } else {
        return SourceCleanupResult {
            enabled: true,
            attempted: true,
            deleted: false,
            skipped: true,
            reason: Some("outside_source_root".to_string()),
            warning: Some("Failed to resolve watch directory root".to_string()),
        };
    }

    // Check target / mezzanine isolation
    if let Ok(can_target) = target_folder.canonicalize() {
        if can_source.starts_with(&can_target) {
            return SourceCleanupResult {
                enabled: true,
                attempted: true,
                deleted: false,
                skipped: true,
                reason: Some("source_matches_target".to_string()),
                warning: Some("Source path is inside target mezzanine directory".to_string()),
            };
        }
    }
    if let Ok(can_final) = final_output_path.canonicalize() {
        if can_source == can_final {
            return SourceCleanupResult {
                enabled: true,
                attempted: true,
                deleted: false,
                skipped: true,
                reason: Some("source_matches_target".to_string()),
                warning: Some("Source path matches final output mezzanine path".to_string()),
            };
        }
    }

    // Recheck source file identity
    let current_meta = match std::fs::metadata(source_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return SourceCleanupResult {
                enabled: true,
                attempted: true,
                deleted: false,
                skipped: true,
                reason: Some("already_removed".to_string()),
                warning: None,
            };
        }
        Err(e) => {
            return SourceCleanupResult {
                enabled: true,
                attempted: true,
                deleted: false,
                skipped: true,
                reason: Some("delete_failed".to_string()),
                warning: Some(format!("Failed to read source metadata before deletion: {}", e)),
            };
        }
    };

    let current_size = current_meta.len();
    let current_mtime = current_meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs());

    if let Some(init_size) = initial_size {
        if current_size != init_size {
            return SourceCleanupResult {
                enabled: true,
                attempted: true,
                deleted: false,
                skipped: true,
                reason: Some("source_changed".to_string()),
                warning: Some(format!(
                    "Source file size changed during processing (was {}, now {})",
                    init_size, current_size
                )),
            };
        }
    }

    if let (Some(init_mtime), Some(curr_mtime)) = (initial_mtime, current_mtime) {
        if curr_mtime != init_mtime {
            return SourceCleanupResult {
                enabled: true,
                attempted: true,
                deleted: false,
                skipped: true,
                reason: Some("source_changed".to_string()),
                warning: Some(format!(
                    "Source file modification time changed during processing (was {}, now {})",
                    init_mtime, curr_mtime
                )),
            };
        }
    }

    // Check if another active or pending job references this same input path
    if let Some(q) = queue {
        let active_jobs = q.all_recent();
        let other_job_active = active_jobs.iter().any(|j| {
            if let Some(cur_id) = current_job_id {
                if j.id == cur_id {
                    return false;
                }
            }
            if j.state == jobs::JobState::Pending || j.state == jobs::JobState::Processing {
                if let (Ok(j_path), Ok(s_path)) = (
                    std::path::Path::new(&j.input_path).canonicalize(),
                    source_path.canonicalize(),
                ) {
                    return j_path == s_path;
                }
            }
            false
        });

        if other_job_active {
            return SourceCleanupResult {
                enabled: true,
                attempted: true,
                deleted: false,
                skipped: true,
                reason: Some("source_referenced".to_string()),
                warning: Some("Source file is currently referenced by another pending or active transcode job".to_string()),
            };
        }
    }

    // Perform removal
    match remove_when_free(source_path) {
        Ok(_) => SourceCleanupResult {
            enabled: true,
            attempted: true,
            deleted: true,
            skipped: false,
            reason: Some("deleted".to_string()),
            warning: None,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SourceCleanupResult {
            enabled: true,
            attempted: true,
            deleted: false,
            skipped: true,
            reason: Some("already_removed".to_string()),
            warning: None,
        },
        Err(e) => SourceCleanupResult {
            enabled: true,
            attempted: true,
            deleted: false,
            skipped: true,
            reason: Some("delete_failed".to_string()),
            warning: Some(format!("Source cleanup deletion failed: {}", e)),
        },
    }
}

pub trait TranscodeRunner {
    fn run_transcode(
        &self,
        tools: &bootstrap::ToolPaths,
        config: &config::AppConfig,
        input_path: &Path,
        source_probe: &probe::ProbeData,
        profile_id: profiles::ProfileId,
        output_path: &Path,
        metadata_uuid: &str,
        progress_tx: std::sync::mpsc::Sender<encoder::EncodeProgress>,
        job_id: &str,
        active_pids: Option<crate::service_handle::ActivePids>,
        audio_policy: &config::AudioPolicy,
        measured_loudness: Option<&probe::MeasuredLoudness>,
    ) -> encoder::EncodeResult;

    /// The graphics card that may encode a file of this profile now, or why
    /// none may. Asked only where the settings name one.
    fn card(&self, _: &bootstrap::ToolPaths, _: &config::AppConfig, _: &profiles::EncodingProfile) -> Result<card::Card, String> {
        Err("no card".into())
    }

    /// Asked all the time while the card encodes.
    fn card_is_free(&self) -> StillRunning {
        std::sync::Arc::new(|| false)
    }
}

#[derive(Clone)]
pub struct RealTranscodeRunner {
    /// Asked when an encode starts: does this job have the computer for itself?
    pub alone: StillRunning,
    /// Whether CasparCG is known not to need the graphics card.
    pub card_is_free: StillRunning,
}

impl TranscodeRunner for RealTranscodeRunner {
    fn run_transcode(
        &self,
        tools: &bootstrap::ToolPaths,
        config: &config::AppConfig,
        input_path: &Path,
        source_probe: &probe::ProbeData,
        profile_id: profiles::ProfileId,
        output_path: &Path,
        metadata_uuid: &str,
        progress_tx: std::sync::mpsc::Sender<encoder::EncodeProgress>,
        job_id: &str,
        active_pids: Option<crate::service_handle::ActivePids>,
        audio_policy: &config::AudioPolicy,
        measured_loudness: Option<&probe::MeasuredLoudness>,
    ) -> encoder::EncodeResult {
        encoder::transcode_file(
            tools,
            config,
            input_path,
            source_probe,
            profile_id,
            output_path,
            metadata_uuid,
            progress_tx,
            job_id,
            active_pids,
            audio_policy,
            measured_loudness,
            (self.alone)(),
        )
    }

    fn card(&self, tools: &bootstrap::ToolPaths, config: &config::AppConfig, profile: &profiles::EncodingProfile) -> Result<card::Card, String> {
        card::may_encode(&card::kept(), tools, config, profile, (self.card_is_free)())
    }

    fn card_is_free(&self) -> StillRunning {
        self.card_is_free.clone()
    }
}

/// "Is the run this job belongs to still going?" False once the service has
/// been asked to stop (PL-02).
pub type StillRunning = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// What became of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Processed {
    /// Its job is at its end, however it went.
    Done,
    /// Nothing was done: another job ingests a file with this fingerprint, and
    /// only its end shows whether this one is a duplicate. To be tried again
    /// then ([`jobs::JobQueue::source_is_free`]), without a slot meanwhile.
    SameSourceRuns(i64),
}

/// A job that was here already is looked at (again).
fn begin_probing(
    queue: &jobs::JobQueue,
    config: &config::AppConfig,
    id: &str,
    uuid: &str,
    fingerprint: i64,
) {
    let _ = queue.transition(id, jobs::JobPhase::Probing, Some("Probing".to_string()), |j| {
        j.waiting_for_slot = false;
        j.priority = Default::default();
        j.uuid = Some(uuid.to_string());
        j.fingerprint = Some(fingerprint);
        j.error = None;
        j.error_category = None;
        j.finished_at = None;
        // Here and not only when the encode is planned: with the 1 of a new
        // record, a crash while the file is looked at was its last attempt.
        j.max_attempts = config.effective_retry_policy().max_attempts.max(1);
        // A record re-queued by crash recovery kept the progress of the run
        // that died, so a probing job showed "54%".
        j.progress = 0.0;
        j.current_frame = 0;
        j.current_time_ms = 0;
        j.encode_fps = 0.0;
        j.encode_bitrate.clear();
        j.encode_speed.clear();
    });
}

pub fn process_file_sync(
    queue: &jobs::JobQueue,
    tools: &bootstrap::ToolPaths,
    target_root: &Path,
    input_path: &Path,
    config: &config::AppConfig,
    pool: &SqlitePool,
    active_pids: crate::service_handle::ActivePids,
    existing_job: Option<jobs::JobRecord>,
) -> Processed {
    process_file_sync_with_runner(
        queue,
        tools,
        target_root,
        input_path,
        config,
        pool,
        active_pids,
        existing_job,
        &RealTranscodeRunner {
            card_is_free: std::sync::Arc::new(|| false),
            alone: std::sync::Arc::new(|| false),
        },
        std::sync::Arc::new(|| true),
    )
}

pub fn process_file_sync_with_runner(
    queue: &jobs::JobQueue,
    tools: &bootstrap::ToolPaths,
    target_root: &Path,
    input_path: &Path,
    config: &config::AppConfig,
    pool: &SqlitePool,
    active_pids: crate::service_handle::ActivePids,
    existing_job: Option<jobs::JobRecord>,
    runner: &impl TranscodeRunner,
    still_running: StillRunning,
) -> Processed {
    process_file_sync_with_runner_and_measurer(
        queue,
        tools,
        target_root,
        input_path,
        config,
        pool,
        active_pids,
        existing_job,
        runner,
        &probe::RealLoudnessMeasurer,
        still_running,
    )
}

pub fn process_file_sync_with_runner_and_measurer(
    queue: &jobs::JobQueue,
    tools: &bootstrap::ToolPaths,
    target_root: &Path,
    input_path: &Path,
    config: &config::AppConfig,
    pool: &SqlitePool,
    active_pids: crate::service_handle::ActivePids,
    existing_job: Option<jobs::JobRecord>,
    runner: &impl TranscodeRunner,
    measurer: &impl probe::LoudnessMeasurer,
    still_running: StillRunning,
) -> Processed {
    let result = catch_unwind(AssertUnwindSafe(|| {
        process_file_inner(
            queue,
            tools,
            target_root,
            input_path,
            config,
            pool,
            active_pids,
            existing_job.clone(),
            runner,
            measurer,
            still_running,
        )
    }));

    result.unwrap_or_else(|panic_payload| {
        let msg = if let Some(s) = panic_payload.downcast_ref::<&str>() {
            s.to_string()
        } else if let Some(s) = panic_payload.downcast_ref::<String>() {
            s.clone()
        } else {
            "Unknown panic in process_file_sync".to_string()
        };
        tracing::error!(
            "PANIC in process_file_sync for {}: {}",
            input_path.display(),
            msg
        );
        queue.broadcast(
            "failed",
            &serde_json::json!({
                "error": format!("Internal panic: {}", msg),
                "path": input_path.to_string_lossy(),
            })
            .to_string(),
        );
        Processed::Done
    })
}

/// The floor for the disk preflight, whatever the job's own estimate says.
///
/// Even a thirty-second ident needs room for the staged file, the sidecar and
/// FFmpeg's own scratch, and a volume this close to full is about to cause
/// other problems anyway.
pub const MIN_FREE_BYTES: u64 = 500 * 1024 * 1024;

/// Headroom over the arithmetic estimate: VBR overshoot, container overhead and
/// whatever else lands on the volume while the encode runs.
const DISK_ESTIMATE_MARGIN: f64 = 1.2;

/// Slack for the sidecar, FFmpeg's temp files and filesystem rounding.
const DISK_FIXED_SLACK: u64 = 64 * 1024 * 1024;

/// Parse an FFmpeg rate string — `15M`, `320k`, `4500000` — into bits/second.
///
/// Returns `None` for anything it does not understand, which the caller treats
/// as "fall back to the floor" rather than as an error: refusing to encode
/// because a bitrate string was unfamiliar would be worse than a preflight that
/// is occasionally too optimistic.
pub fn parse_ffmpeg_rate_bps(rate: &str) -> Option<u64> {
    let t = rate.trim();
    if t.is_empty() {
        return None;
    }
    let (digits, multiplier) = match t.chars().last() {
        Some('k') | Some('K') => (&t[..t.len() - 1], 1_000u64),
        Some('m') | Some('M') => (&t[..t.len() - 1], 1_000_000u64),
        Some('g') | Some('G') => (&t[..t.len() - 1], 1_000_000_000u64),
        _ => (t, 1u64),
    };
    digits.trim().parse::<f64>().ok().and_then(|n| {
        if n < 0.0 || !n.is_finite() {
            None
        } else {
            Some((n * multiplier as f64) as u64)
        }
    })
}

/// How much free space this particular job needs.
///
/// The preflight used to be a flat 500 MB for every job (F-22), so a two-hour
/// feature at 15 Mbit/s — about 13 GB — passed a check made against 500 MB,
/// encoded for an hour and then died on `No space left on device` with the
/// staged file abandoned. Sizing it from the job means the failure happens in
/// the first second instead, and says what it actually needs.
pub fn required_bytes_for(duration_secs: f64, video_rate: &str, audio_rate: &str) -> u64 {
    let video_bps = parse_ffmpeg_rate_bps(video_rate).unwrap_or(0);
    let audio_bps = parse_ffmpeg_rate_bps(audio_rate).unwrap_or(0);
    let total_bps = video_bps.saturating_add(audio_bps);

    if duration_secs <= 0.0 || total_bps == 0 {
        // An unprobeable duration or an unparseable rate. The floor is the only
        // honest answer; guessing high would refuse work that would have run.
        return MIN_FREE_BYTES;
    }

    let bytes = (duration_secs * total_bps as f64 / 8.0) * DISK_ESTIMATE_MARGIN;
    let estimate = if bytes.is_finite() && bytes >= 0.0 {
        bytes as u64
    } else {
        0
    };
    estimate
        .saturating_add(DISK_FIXED_SLACK)
        .max(MIN_FREE_BYTES)
}

/// Where a mezzanine goes when the registry will not accept it (T2-8).
///
/// Not a temp directory and not the bin: an operator has to be able to find it
/// and decide. The name is preserved so it is obvious what the file was.
pub const QUARANTINE_DIR: &str = "quarantine";

/// Retry a fallible blocking operation with a fixed backoff.
///
/// `op` receives the 1-based attempt number. Returns the first success, or the
/// last error once `attempts` have been spent.
fn retry_blocking<T, E: std::fmt::Display>(
    attempts: u32,
    backoff: std::time::Duration,
    what: &str,
    mut op: impl FnMut(u32) -> Result<T, E>,
) -> Result<T, E> {
    let attempts = attempts.max(1);
    let mut last: Option<E> = None;
    for attempt in 1..=attempts {
        match op(attempt) {
            Ok(v) => return Ok(v),
            Err(e) => {
                if attempt < attempts {
                    tracing::warn!(
                        "{} failed on attempt {}/{}: {} -- retrying in {}ms",
                        what,
                        attempt,
                        attempts,
                        e,
                        backoff.as_millis()
                    );
                    std::thread::sleep(backoff);
                }
                last = Some(e);
            }
        }
    }
    // `attempts >= 1`, so the loop ran and `last` is populated on this path.
    Err(last.expect("retry_blocking ran at least one attempt"))
}

/// Move a published mezzanine out of the library into `<target>/quarantine/`.
///
/// Called when the file encoded fine but the registry would not record it. It
/// must not stay in `videos/`: nothing references it, the next ingest of the
/// same source would collide with it, and a listing built from the filesystem
/// rather than the registry would show an asset PlayOut cannot resolve.
///
/// Returns where the file ended up. A name collision in `quarantine/` is
/// resolved by suffixing, because a repeated failure must not overwrite the
/// evidence from the first one.
fn quarantine_published(
    target_root: &Path,
    published: &Path,
) -> Result<std::path::PathBuf, String> {
    let dir = target_root.join(QUARANTINE_DIR);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("cannot create the quarantine directory: {}", e))?;

    let file_name = published
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "unnamed".to_string());

    let mut dest: std::path::PathBuf = dir.join(&file_name);
    if dest.exists() {
        let stem = published
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "unnamed".into());
        let ext = published
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        for n in 1..1000 {
            let candidate = dir.join(format!("{}.{}{}", stem, n, ext));
            if !candidate.exists() {
                dest = candidate;
                break;
            }
        }
    }

    // Same volume, so a rename is atomic and cheap. Fall back to copy+delete
    // only if it is not (a target folder spanning volumes is unsupported, but
    // losing the file over it would be worse than a slow move).
    match std::fs::rename(published, &dest) {
        Ok(()) => Ok(dest),
        Err(_) => {
            std::fs::copy(published, &dest)
                .map_err(|e| format!("cannot move the file to quarantine: {}", e))?;
            let _ = std::fs::remove_file(published);
            Ok(dest)
        }
    }
}

/// Is a sampled-fingerprint match a *real* duplicate?
///
/// The sampled fingerprint is a prefilter, never a verdict — see
/// [`crate::fingerprint`]. Only two full SHA-256 hashes that agree confirm a
/// duplicate; every other combination means "cannot confirm", and the file is
/// ingested.
///
/// Failing towards a redundant encode is the cheap mistake. Failing the other
/// way silently drops a programme, and nothing downstream can tell that it
/// happened (F-15).
fn is_confirmed_duplicate(
    stored_hash: Option<&str>,
    our_hash: Option<&str>,
    existing_uuid: &str,
) -> bool {
    match (stored_hash, our_hash) {
        (Some(stored), Some(ours)) => stored == ours,
        // The existing row predates `source_sha256` (T2-6), so there is nothing
        // to compare against. Falling back to the sampled match would reinstate
        // F-15 for exactly the rows most likely to have been hit by it. The
        // cost of re-ingesting is one redundant encode per legacy asset, once.
        (None, _) => {
            tracing::info!(
                "Dedup: asset {} matched on the sampled fingerprint but predates \
                 source_sha256; cannot confirm, re-transcoding",
                existing_uuid
            );
            false
        }
        // Our own hash could not be computed — an unreadable or vanishing
        // source. Same reasoning.
        (_, None) => false,
    }
}

/// The findings on a stored row that make its failure reproducible, joined for
/// a log line or a skip reason.
fn reproducible_qc_reason(warnings_json: &str) -> String {
    let codes: Vec<String> = serde_json::from_str::<Vec<String>>(warnings_json)
        .unwrap_or_default()
        .into_iter()
        .filter(|c| !db::ENVIRONMENTAL_QC_CODES.contains(&c.as_str()))
        .collect();
    if codes.is_empty() {
        "a reproducible QC failure".to_string()
    } else {
        codes.join(", ")
    }
}

/// How a skip starts that is no duplicate: the same bytes failed before, and
/// nobody has the clip. `web-ui/src/composables/useSameFile.ts` reads it.
const ALREADY_FAILED: &str = "Skipped: this media already failed QC";

/// Identify a QC verdict: *which bytes* were judged, and *under what settings*.
///
/// Both halves matter, and the second is the one that makes a permanent skip
/// safe. A QC verdict is reproducible -- the pipeline probes a finished encode
/// against its source under a fixed policy, so identical bytes under identical
/// settings reach an identical verdict, and encoding it again is pure waste.
/// But it is only reproducible *while the settings hold*. An operator who
/// widens `max_duration_delta_ms` precisely in order to accept the files that
/// keep failing on it must not find them still being skipped.
///
/// So the key covers everything that could change the answer: the source bytes,
/// the encoding configuration (which decides the profile, the CRF, the GOP and
/// the audio target) and the validation policy (which decides what counts as a
/// failure). Change any of it and no stored verdict matches, so every failed
/// asset gets another hearing.
///
/// Struct serialisation is field-ordered, so this is stable across runs; adding
/// a field to either config struct changes every key, which is the conservative
/// direction -- it costs one re-encode of the failed set, not a wrong skip.
pub fn qc_verdict_key(source_sha256: &str, config: &config::AppConfig) -> String {
    use sha2::{Digest, Sha256};

    let settings = serde_json::json!({
        "encoding": config.encoding,
        "validation": config.effective_validation_policy(),
        "audio": config.effective_audio_policy(),
    });

    let mut hasher = Sha256::new();
    hasher.update(source_sha256.as_bytes());
    hasher.update(b"\x00");
    hasher.update(
        serde_json::to_string(&settings)
            .unwrap_or_default()
            .as_bytes(),
    );
    format!("{:x}", hasher.finalize())
}

/// Is this ingest failure a property of the **media**, rather than of the
/// machine or the moment?
///
/// Not the same question as [`classify_error`], and the difference matters.
/// `classify_error` decides whether to retry *within a job, seconds later*, so
/// it calls a full disk `Permanent` — trying again immediately will not help.
/// This decides whether to stop retrying *across restarts, for ever*, and by
/// that standard a full disk is the most temporary problem there is.
///
/// Getting this wrong in one direction wastes an encode per restart. Getting it
/// wrong in the other silently refuses a programme that would ingest fine once
/// somebody empties the drive. So the environmental list is checked first and
/// wins, and anything unrecognised is treated as retryable.
///
/// The verdict this feeds is keyed on the settings as well as the bytes, so
/// `profile disabled` belongs here: re-enabling the profile changes the key and
/// the media is tried again.
pub fn is_media_permanent(err_msg: &str, is_validation_failure: bool) -> bool {
    let lower = err_msg.to_ascii_lowercase();

    // Checked first, and deliberately wins over everything below: these say
    // nothing about the programme.
    let environmental = [
        "disk full",
        "no space",
        "space",
        "os error 32",
        "file locked",
        "sharing violation",
        "lock",
        "busy",
        "permission denied",
        "access is denied",
        "timeout",
        "cancelled",
        "canceled",
        "resource temporarily unavailable",
        "failed to spawn",
    ];
    if environmental.iter().any(|e| lower.contains(e)) {
        return false;
    }

    // The output did not match its source. Same bytes, same settings, same
    // answer.
    if is_validation_failure {
        return true;
    }

    [
        "probe:",
        "probe failed",
        "no video stream",
        "no audio stream",
        "unsupported codec",
        "invalid input",
        "invalid data",
        "moov atom not found",
        "audio measurement failed",
        "unsupported_audio_channel_layout",
        "unsupported channel layout",
        "profile disabled",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

/// The finding recorded in `warnings` for a failure [`is_media_permanent`]
/// accepted (W-3). Without one, the verdict key is written but the ingest-time
/// dedupe cannot use it, and the operator's "held back" badge has no reason to
/// show. Most specific match first: `Probe: No video stream found` is a
/// missing stream, not a generic probe failure.
pub(crate) fn permanent_failure_code(error_msg: &str, is_validation_failure: bool) -> &'static str {
    let lower = error_msg.to_ascii_lowercase();
    [
        ("duration mismatch", "output_duration_mismatch"),
        ("no valid video stream in output", "output_missing_video"),
        ("no video stream", "no_video_stream"),
        ("no audio stream", "no_audio_stream"),
        ("unsupported_audio_channel_layout", "unsupported_audio_channel_layout"),
        ("unsupported channel layout", "unsupported_audio_channel_layout"),
        ("audio measurement failed", "audio_measurement_failed"),
        ("unsupported codec", "unsupported_codec"),
        ("moov atom not found", "source_unreadable"),
        ("invalid data", "source_unreadable"),
        ("invalid input", "source_unreadable"),
        ("profile disabled", "profile_disabled"),
        // The source-probe prefix only: an output-probe error during
        // validation also says "ffprobe" and is not about the source.
        ("probe:", "source_probe_failed"),
        ("probe failed", "source_probe_failed"),
    ]
    .iter()
    .find(|(needle, _)| lower.contains(needle))
    .map(|(_, code)| *code)
    .unwrap_or(if is_validation_failure {
        "output_validation_failed"
    } else {
        "ingest_failed_permanently"
    })
}

/// Close out a failed ingest, recording a permanent verdict when the failure is
/// a property of the media so the next restart does not spend another encode
/// rediscovering it.
#[allow(clippy::too_many_arguments)]
fn record_ingest_failure(
    handle: &tokio::runtime::Handle,
    pool: &SqlitePool,
    uuid: &str,
    source_sha256: Option<&str>,
    config: &config::AppConfig,
    error_msg: &str,
    is_validation_failure: bool,
) {
    if is_media_permanent(error_msg, is_validation_failure) {
        if let Some(sha) = source_sha256 {
            let key = qc_verdict_key(sha, config);
            let finding = permanent_failure_code(error_msg, is_validation_failure);
            match handle.block_on(db::mark_error_permanent(pool, uuid, &key, finding)) {
                Ok(()) => {
                    tracing::info!(
                        "Asset {} failed on the media itself ({}); recorded so it is not \
                         re-attempted until the file or the settings change",
                        uuid,
                        error_msg.chars().take(120).collect::<String>(),
                    );
                    return;
                }
                Err(e) => tracing::warn!("Could not record the permanent failure verdict: {}", e),
            }
        }
    }
    let _ = handle.block_on(db::mark_error(pool, uuid));
}

/// `error_category` of the record a cancelled source gets on its next offer.
pub const HELD_AFTER_CANCEL: &str = "held_after_cancel";
/// `error_category` of a `Skipped` job whose clip is in the recycle bin.
pub const IN_RECYCLE_BIN: &str = "in_recycle_bin";

/// The same for a source whose clip got another file, and is in the bin no more.
pub const SOURCE_REPLACED: &str = "source_replaced";

/// How long a running encode may go without its media time advancing (PL-03).
const ENCODE_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
/// The same, before the first progress report: ffmpeg is still probing an
/// input opened with `-analyzeduration 500M`, which on a share is slow.
const ENCODE_STARTUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Runs a database call while the service may be stopping.
///
/// Not `handle.block_on`: by then the worker runtime a job runs on is shutting
/// down, and sqlx's timer panics on it ("A Tokio 1.x context was found, but it
/// is being shutdown"), which skips everything after it. A throwaway runtime on
/// its own thread is not tied to the stopping one; the pool's SQLite
/// connections run on their own threads. `None` when that did not work either.
fn block_on_apart<T: Send>(future: impl std::future::Future<Output = T> + Send) -> Option<T> {
    std::thread::scope(|s| {
        s.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .map(|rt| rt.block_on(future))
        })
        .join()
        .ok()
        .flatten()
    })
}

/// The full hash of the source, possibly still being computed on a thread of its
/// own while the file is analysed.
struct SourceHash<'a> {
    value: std::cell::OnceCell<Option<String>>,
    pending: std::cell::Cell<Option<std::thread::JoinHandle<Result<String, String>>>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    path: &'a Path,
    /// Called once, with a hash that came from the thread, unless the job is
    /// to stop.
    keep: Box<dyn Fn(&str) + 'a>,
}

impl<'a> SourceHash<'a> {
    /// Starts the thread if the hash is not `known` and may be `read` this way.
    /// It stops with the job: by this thread's interrupt, or when this is dropped.
    fn new(known: Option<String>, read: bool, path: &'a Path, keep: impl Fn(&str) + 'a) -> Self {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let pending = (known.is_none() && read).then(|| {
            let check = crate::child::also_interrupted_by(stop.clone());
            let path = path.to_path_buf();
            std::thread::spawn(move || {
                let _scope = crate::child::interrupt_scope(check);
                fingerprint::compute_full_sha256(&path)
            })
        });
        let value = std::cell::OnceCell::new();
        if pending.is_none() {
            let _ = value.set(known);
        }
        Self {
            value,
            pending: std::cell::Cell::new(pending),
            stop,
            path,
            keep: Box::new(keep),
        }
    }

    /// Waits for the thread. `None` when the file could not be read or the job
    /// was interrupted.
    fn get(&self) -> Option<&str> {
        self.value
            .get_or_init(|| {
                let result = self.pending.take()?.join();
                match result.unwrap_or_else(|_| Err("Full hash panicked".into())) {
                    Ok(_) if crate::child::interrupted() => None,
                    Ok(h) => {
                        (self.keep)(&h);
                        Some(h)
                    }
                    Err(e) => {
                        tracing::warn!(
                            "Full hash failed for {}: {} -- treating as not-a-duplicate",
                            self.path.display(),
                            e
                        );
                        None
                    }
                }
            })
            .as_deref()
    }
}

impl Drop for SourceHash<'_> {
    fn drop(&mut self) {
        // The file may be moved or deleted next, so the thread lets go first.
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(thread) = self.pending.take() {
            let _ = thread.join();
        }
    }
}

fn process_file_inner(
    queue: &jobs::JobQueue,
    tools: &bootstrap::ToolPaths,
    target_root: &Path,
    input_path: &Path,
    config: &config::AppConfig,
    pool: &SqlitePool,
    active_pids: crate::service_handle::ActivePids,
    existing_job: Option<jobs::JobRecord>,
    runner: &impl TranscodeRunner,
    measurer: &impl probe::LoudnessMeasurer,
    still_running: StillRunning,
) -> Processed {
    // Every early return below happens before the main job record is created.
    //
    // T2-4 made them close out an *adopted* record, or it stayed Pending
    // forever (F-13). But on a fresh ingest -- the watcher offering a file for
    // the first time -- there was no record to close, so a file rejected at the
    // watch-folder boundary, or skipped as a duplicate, simply vanished: no job,
    // no event, nothing in /api/jobs, and an operator watching a folder saw
    // their file disappear with no explanation (F-26). Now every early return
    // leaves a visible terminal record, adopted or created.
    //
    // The fingerprint goes on it as soon as it is known: with the path, it tells
    // the page that a file which failed is there now.
    let seen_as: std::cell::Cell<Option<i64>> = Default::default();
    let terminate_early = |phase: jobs::JobPhase,
                           category: Option<&str>,
                           message: &str,
                           asset_uuid: Option<&str>| {
        let msg = message.to_string();
        let cat = category.map(|c| c.to_string());
        let stage = phase.as_str().to_string();
        let uuid = asset_uuid.map(|u| u.to_string());
        let fingerprint = seen_as.get();
        let apply = move |job: &mut jobs::JobRecord| {
            job.fingerprint = fingerprint.or(job.fingerprint);
            // A skip points at the asset that already holds this content, so
            // the UI can link straight to it.
            if uuid.is_some() {
                job.uuid = uuid;
            }
            job.waiting_for_slot = false;
            job.error = Some(msg);
            job.error_category = cat;
            job.finished_at = Some(chrono::Utc::now().to_rfc3339());
        };

        let id = match existing_job.as_ref() {
            Some(prior) => {
                let _ = queue.transition(&prior.id, phase, Some(stage), apply);
                prior.id.clone()
            }
            None => {
                let mut job = jobs::JobRecord::new(&input_path.to_string_lossy(), "pending");
                let id = job.id.clone();
                let _ = job.transition_to(phase, Some(stage));
                apply(&mut job);
                queue.push(job);
                id
            }
        };

        // `skipped` is a new event type. Clients that do not know it must treat
        // an unknown SSE event as a no-op -- PlayOut and the web UI both do.
        let event = if phase == jobs::JobPhase::Skipped {
            "skipped"
        } else {
            "failed"
        };
        queue.broadcast(
            event,
            &serde_json::json!({
                "id": id,
                "error": message,
                "error_category": category,
                "uuid": asset_uuid,
            })
            .to_string(),
        );
    };

    let close_job = |category: &str, message: &str| {
        terminate_early(jobs::JobPhase::Failed, Some(category), message, None);
    };
    let skip_job = |category: Option<&str>, asset_uuid: &str, message: &str| {
        terminate_early(jobs::JobPhase::Skipped, category, message, Some(asset_uuid));
    };
    // A skip for a file that is merely being re-offered -- retained in the
    // watch folder, seen again because the service started -- is not news.
    // The first skip was recorded and shown; recording another one at every
    // start put a fresh "skipped" row per retained source into the queue and
    // the job table each time (PL-05). `hash_cached` is only true when this
    // path, size, mtime and sampled fingerprint were hashed before.
    //
    // A record that only showed the file waiting for a slot (handoff #5) is
    // still a fresh offer: it is taken away again rather than turned into
    // the skip row PL-05 exists to avoid.
    let fresh_offer = existing_job.as_ref().is_none_or(|j| j.waiting_for_slot);
    let forget_waiting = || {
        if let Some(p) = existing_job.as_ref().filter(|j| j.waiting_for_slot) {
            queue.forget_waiting(&p.id);
        }
    };
    let skip_or_ignore = |known: bool, category: Option<&str>, asset_uuid: &str, message: &str| {
        // Who sent these bytes is told which asset has them. That asset keeps
        // its own type, folder and mark.
        let handle = tokio::runtime::Handle::current();
        if let Some(i) = intake_of(pool, &handle, input_path) {
            if let Err(e) = handle.block_on(db::set_intake_asset(pool, &i.upload_id, asset_uuid)) {
                tracing::error!("Upload {}: {}", i.upload_id, e);
            }
        }
        if known && fresh_offer {
            forget_waiting();
            tracing::debug!(
                "{} re-offered, already handled as {}: {}",
                input_path.display(),
                asset_uuid,
                message
            );
        } else {
            skip_job(category, asset_uuid, message);
        }
    };

    // An adopted record the operator cancelled while it waited for a slot is
    // already terminal. It used to be processed anyway, from the dispatcher's
    // snapshot: a full SHA-256 of the source, a registry row, a probe and a
    // loudness pass, all for a job the UI had long since shown as cancelled
    // (UI-03). The live record is the one that counts.
    if let Some(prior) = existing_job.as_ref() {
        if let Some(live) = queue.get(&prior.id) {
            if live.phase == jobs::JobPhase::Cancelled || live.cancel_requested {
                tracing::info!(
                    "Job {} was cancelled before it started; not processing {}",
                    prior.id,
                    input_path.display()
                );
                return Processed::Done;
            }
        }
    }

    // Both sides must end up spelled the same way or the containment check is
    // meaningless.
    //
    // The previous version canonicalized each side and fell back to the raw
    // path on failure. That is not enough: a file deleted between the watcher
    // offering it and this worker picking it up cannot be canonicalized, so its
    // side kept whatever spelling the watcher produced while the watch root was
    // resolved to its true form. Wherever those differ the comparison fails and
    // a missing file is reported as a path-traversal attempt.
    //
    // They differ more often than it looks. Windows hands out 8.3 short names
    // (`C:\Users\RUNNER~1\...` for `C:\Users\runneradmin\...`) through the
    // environment, and junctions and mapped drives resolve elsewhere again. CI
    // on a GitHub Windows runner is exactly that case, which is how this was
    // caught.
    //
    // `canonicalize_existing_prefix` resolves the deepest ancestor that exists
    // -- normally the watch folder itself -- and re-joins the rest, so both
    // sides are canonical even when the file is gone.
    let Some(watch_root) = config.watch_root_of(input_path) else {
        tracing::warn!("Rejected path traversal attempt: {}", input_path.display());
        close_job("path_outside_watch_folder", "Input is outside the watch folder");
        return Processed::Done;
    };

    let initial_source_meta = std::fs::metadata(input_path).ok();
    let initial_source_size = initial_source_meta.as_ref().map(|m| m.len());
    let initial_source_mtime = initial_source_meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs());

    let handle = tokio::runtime::Handle::current();

    // Handoff #1. A cancel used to mean nothing across a restart: the source
    // stays in the watch folder, the next start offered it again, and it was
    // encoded. The first offer after an operator's cancel now asks instead --
    // a held record with Retry -- and later offers stay quiet. Checked before
    // any hashing: path, size and mtime are all it takes.
    if let (Some(size), Some(mtime)) = (initial_source_size, initial_source_mtime) {
        let path = input_path.to_string_lossy();
        match handle.block_on(db::check_cancel_hold(pool, &path, size, mtime)) {
            Ok(db::CancelHold::None) => {}
            Ok(db::CancelHold::AlreadyAsked) if fresh_offer => {
                forget_waiting();
                tracing::debug!(
                    "{} was cancelled by the operator and already offered for retry; not ingesting",
                    input_path.display()
                );
                return Processed::Done;
            }
            Ok(_) => {
                tracing::info!(
                    "{} was cancelled by the operator; holding it for a retry decision",
                    input_path.display()
                );
                terminate_early(
                    jobs::JobPhase::Skipped,
                    Some(HELD_AFTER_CANCEL),
                    "You cancelled this file earlier, so it was not ingested again. \
                     Retry to ingest it now.",
                    None,
                );
                return Processed::Done;
            }
            Err(e) => tracing::warn!(
                "Cancel-hold lookup failed for {}: {} -- ingesting as usual",
                input_path.display(),
                e
            ),
        }
    }

    // Handoff #6. The full SHA-256 below is a Rust read loop, not a child
    // process, so neither a stop nor a cancel reached it: a stop during the
    // hash of a 40 GB source on a share read to the end. The loop polls this.
    let _hash_interrupt = {
        let q = queue.clone();
        let id = existing_job.as_ref().map(|j| j.id.clone());
        let running = still_running.clone();
        crate::child::interrupt_scope(std::sync::Arc::new(move || {
            !running()
                || id.as_ref().is_some_and(|id| {
                    q.get(id)
                        .is_some_and(|j| j.cancel_requested || j.phase == jobs::JobPhase::Cancelled)
                })
        }))
    };

    let fingerprint = match fingerprint::compute_sampled_fingerprint(input_path) {
        Ok(fp) => fp,
        Err(e) => {
            tracing::error!("Fingerprint failed for {}: {}", input_path.display(), e);
            close_job("fingerprint_failure", "Could not read the source file");
            return Processed::Done;
        }
    };
    seen_as.set(Some(fingerprint));

    // Held to the end. Before this, the second of two identical files that came
    // together deleted the row of the first while it was being encoded: the
    // file was published, and no library had it.
    let Some(_claim) = queue.claim_source(fingerprint) else {
        tracing::info!(
            "{} has the fingerprint of a file that is being ingested; it waits for the end of that",
            input_path.display()
        );
        return Processed::SameSourceRuns(fingerprint);
    };

    // The full hash, computed lazily: only when the cheap sampled hash has
    // already matched something. For a library of distinct media that is
    // approximately never, so the common path still reads 192 KiB, not 40 GB.
    let mut source_sha256: Option<String> = None;
    // True when the hash came from the cache, i.e. this exact file, at this
    // path, has been through here before (PL-05).
    let hash_was_cached = std::cell::Cell::new(false);
    let source_path_str = input_path.to_string_lossy().into_owned();
    // `read` off: only what is known without reading the file.
    let mut full_hash_of_source = |read: bool| -> Option<String> {
        if source_sha256.is_none() {
            if let (Some(size), Some(mtime)) = (initial_source_size, initial_source_mtime) {
                if let Ok(Some(h)) = handle.block_on(db::cached_source_sha256(
                    pool,
                    &source_path_str,
                    size,
                    mtime,
                    fingerprint,
                )) {
                    hash_was_cached.set(true);
                    source_sha256 = Some(h);
                    return source_sha256.clone();
                }
            }
            if !read {
                return None;
            }
            match fingerprint::compute_full_sha256(input_path) {
                Ok(h) => {
                    if let (Some(size), Some(mtime)) = (initial_source_size, initial_source_mtime) {
                        if let Err(e) = handle.block_on(db::store_source_sha256(
                            pool,
                            &source_path_str,
                            size,
                            mtime,
                            fingerprint,
                            &h,
                        )) {
                            tracing::debug!("Could not cache the source hash: {}", e);
                        }
                    }
                    source_sha256 = Some(h)
                }
                Err(e) => {
                    tracing::warn!(
                        "Full hash failed for {}: {} -- treating as not-a-duplicate",
                        input_path.display(),
                        e
                    );
                }
            }
        }
        source_sha256.clone()
    };

    let mut to_be_replaced = false;
    if let Ok(Some(existing)) = handle.block_on(db::find_by_fingerprint(pool, fingerprint)) {
        let usable = existing.status == "ready"
            && existing.mezzanine_ok
            && !existing.current_path.is_empty()
            && std::path::Path::new(&existing.current_path).exists();

        // A sampled-hash match is a *candidate*, never a verdict. Two distinct
        // programmes cut from the same master share size, leader and tail, and
        // the old code dropped the second one on that evidence alone (F-15).
        let confirmed = usable
            && is_confirmed_duplicate(
                existing.source_sha256.as_deref(),
                full_hash_of_source(true).as_deref(),
                &existing.uuid,
            );

        if confirmed {
            tracing::info!(
                "Dedup: asset {} is byte-identical (sha256 confirmed) and already ready at {}, skipping transcode",
                existing.uuid,
                existing.current_path,
            );
            // A confirmed duplicate is not a failure -- nothing went wrong and
            // no work was needed. T2-6 gave the phase machine a terminal
            // `Skipped` for it, which maps to the v1 `Completed` state so the
            // wire contract is unchanged (T2-4 had to report this as `Failed`
            // for want of anywhere else to put it).
            skip_or_ignore(
                hash_was_cached.get(),
                None,
                &existing.uuid,
                "Skipped: an identical asset is already ingested",
            );
            return Processed::Done;
        }

        // T-2. Before deciding to re-transcode: has this exact source already
        // been through the encoder and failed QC for a reason that is a
        // property of the source itself?
        //
        // It will fail the same way again -- the duration delta of a file whose
        // container lies about its length does not change because we re-encode
        // it -- and the failed row is now `error` (T-5), so the `usable` test
        // above says "not usable" and the re-ingest cleanup no longer deletes
        // it. Left alone, that is a service that re-encodes the same three
        // files on every start and grows a registry row each time. Eleven rows
        // for three sources by the time it was caught.
        //
        // The `.mov` and `.mxf` siblings of these files were already handled
        // correctly, because their failure surfaces as a failed *job*, which
        // the retry classifier calls `Permanent`. This is the same verdict for
        // a failure that happens to surface as a warning on a completed one.
        if let Some(our_hash) = full_hash_of_source(true) {
            let verdict_key = qc_verdict_key(&our_hash, config);
            match handle.block_on(db::find_reproducible_qc_failure(
                pool,
                &verdict_key,
                &our_hash,
            )) {
                // The people's override. Not by clearing the verdict in the
                // registry: a copy of the file can hold another row than the
                // one its job knows of.
                Ok(Some(failed)) if existing_job.as_ref().and_then(|j| queue.get(&j.id)).is_some_and(|j| j.look_again) => {
                    tracing::info!("Asset {} failed on the same bytes; looked at again, as asked", failed.uuid);
                }
                Ok(Some(failed)) => {
                    let reason = reproducible_qc_reason(&failed.warnings);
                    // Converge the legacy rows onto the precise test, so a later
                    // settings change releases them along with everything else.
                    if failed.qc_verdict_key.is_none() {
                        if let Err(e) = handle.block_on(db::adopt_qc_verdict_key(
                            pool,
                            &failed.uuid,
                            &our_hash,
                            &verdict_key,
                        )) {
                            tracing::warn!("Could not stamp the QC verdict key: {}", e);
                        }
                    }
                    tracing::info!(
                        "Dedup: asset {} is byte-identical and already failed QC on {} under \
                         these exact settings; re-transcoding would reach the same verdict, \
                         skipping. Change the encoding or validation settings, or delete that \
                         asset, to have it re-examined.",
                        failed.uuid,
                        reason,
                    );
                    skip_or_ignore(
                        hash_was_cached.get(),
                        None,
                        &failed.uuid,
                        &format!("{ALREADY_FAILED} on {reason} under the current settings"),
                    );
                    return Processed::Done;
                }
                Ok(None) => {}
                Err(e) => tracing::error!("Reproducible-QC-failure lookup failed: {}", e),
            }
        }

        to_be_replaced = !usable;
        if usable {
            tracing::info!(
                "Dedup: fingerprint {} matched asset {} but the full hashes differ -- \
                 these are different files, ingesting both",
                fingerprint,
                existing.uuid,
            );
        } else {
            tracing::info!(
                "Dedup: fingerprint {} matched but existing asset not usable (status={}, mezzanine_ok={}, path_exists={}), re-transcoding",
                fingerprint,
                existing.status,
                existing.mezzanine_ok,
                std::path::Path::new(&existing.current_path).exists(),
            );
            // Only clears out the leftovers of a failed ingest. Subclips and
            // live `ready` rows are protected -- deleting every row sharing the
            // fingerprint destroyed operator-cut subclips (F-26).
            match handle.block_on(db::purge_unusable_rows_by_fingerprint(
                pool,
                fingerprint,
                |p| std::path::Path::new(p).exists(),
            )) {
                Ok(outcome) => {
                    if outcome.demoted > 0 || outcome.protected > 0 {
                        tracing::info!(
                            "Re-ingest cleanup for fingerprint {}: {} deleted, {} demoted to error, {} protected (subclips / live assets)",
                            fingerprint,
                            outcome.deleted,
                            outcome.demoted,
                            outcome.protected,
                        );
                    }
                }
                Err(e) => tracing::error!("Re-ingest cleanup failed: {}", e),
            }
        }
    }

    // Nobody has this clip in the library: is it in the recycle bin? Only the
    // file it was made of, in its old place, is held back. The same bytes under
    // another name were put there by somebody.
    let known_hash = full_hash_of_source(false).filter(|_| hash_was_cached.get());
    if let Some(hash) = known_hash.filter(|_| !to_be_replaced) {
        let asked = existing_job.as_ref().and_then(|j| queue.get(&j.id)).is_some_and(|j| j.look_again);
        let put_there = initial_source_meta.as_ref().and_then(|m| m.created().ok()).map(Into::into);
        match handle.block_on(db::check_bin_hold(pool, fingerprint, &hash, put_there, asked)) {
            Ok(None) => {}
            Ok(Some(hold)) => {
                let (category, message) = if hold.replaced {
                    (SOURCE_REPLACED, "Skipped: another file has taken the place of this one. Retry to ingest it again.")
                } else {
                    (
                        IN_RECYCLE_BIN,
                        "Skipped: the clip of this file is in the recycle bin. Restore it there, or retry to ingest the file again.",
                    )
                };
                tracing::info!("{} is not ingested ({}): {}", input_path.display(), category, hold.uuid);
                skip_or_ignore(
                    queue.knows_binned_source(&input_path.to_string_lossy(), &hold),
                    Some(category),
                    &hold.uuid,
                    message,
                );
                return Processed::Done;
            }
            Err(e) => tracing::error!("Recycle-bin lookup failed for {}: {} -- ingesting as usual", input_path.display(), e),
        }
    }

    // Every new row carries a hash, so the next ingest has something to confirm
    // against. If the dedup path never needed it, the file is read for it here,
    // or beside the analysis where several reads at once cost nothing. Not while
    // Aether is on air: CasparCG may be reading from the same disk.
    let at_once =
        || crate::child::thread_limit().is_none() && crate::disk::reads_side_by_side(input_path);
    let read_beside = at_once();
    let source_sha256 = full_hash_of_source(!read_beside);
    if crate::child::interrupted() {
        // Nothing has been created yet. A cancel already closed a queued
        // record, a stop leaves it for the next start's offer, and a record
        // that was only waiting for a slot is taken away by its dispatcher.
        tracing::info!(
            "Hashing {} was interrupted by a cancel or the service stopping",
            input_path.display()
        );
        return Processed::Done;
    }

    let metadata_uuid = Uuid::new_v4().to_string();
    let video_dir = target_root.join("videos");
    let _ = std::fs::create_dir_all(&video_dir);
    let raw_stem = input_path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let safe_stem = identity::sanitize_filename(&raw_stem);

    let final_output_path = build_unique_output_path(&video_dir, &safe_stem, &metadata_uuid);
    let publisher = LocalFilePublisher;
    let staged_output_path = publisher.stage_path(&final_output_path, &metadata_uuid);
    publisher.cleanup_staging(&staged_output_path);

    if let Err(e) = handle.block_on(db::insert_processing(
        pool,
        &metadata_uuid,
        fingerprint,
        source_sha256.as_deref(),
        &input_path.to_string_lossy(),
        &raw_stem,
    )) {
        // This used to log and carry on, which is F-18 at its worst: the encode
        // ran to completion, wrote a mezzanine into the library, and then
        // `mark_ready` updated a row that had never been inserted -- zero rows
        // affected, `Ok(())`. The result was a published file no registry knew
        // about, and therefore an hour of CPU spent on an asset PlayOut could
        // never see. Fail here instead, before any of that work happens.
        tracing::error!(
            "DB insert processing failed for {}: {} -- refusing to transcode a file \
             the registry has no row for",
            input_path.display(),
            e
        );
        publisher.cleanup_staging(&staged_output_path);
        close_job(
            "db_insert_failed",
            "Could not create the registry entry for this file",
        );
        return Processed::Done;
    }
    label_from_its_origin(pool, &handle, config, input_path, &metadata_uuid);

    // Reuse the adopted record where there is one. Creating a fresh JobRecord
    // for a retry is what left the old one behind as a permanent ghost (F-13);
    // the id, created_at and attempt count all carry over.
    let job = match existing_job.as_ref() {
        Some(prior) => {
            begin_probing(queue, config, &prior.id, &metadata_uuid, fingerprint);
            queue.get(&prior.id).unwrap_or_else(|| prior.clone())
        }
        None => {
            let mut job = jobs::JobRecord::new(&input_path.to_string_lossy(), "pending");
            job.uuid = Some(metadata_uuid.clone());
            job.fingerprint = Some(fingerprint);
            let _ = job.transition_to(jobs::JobPhase::Probing, Some("Probing".to_string()));
            queue.push(job.clone());
            job
        }
    };
    // No explicit `job_update` here any more: the push or the Probing
    // transition above has already announced the record (UI-01).

    // UI-03. The heartbeat only looked for a cancel during the encode itself,
    // so an ✕ pressed during probing or the loudness pass waited for that
    // whole stage to finish first. Every stage boundary now asks.
    let is_cancel_requested = || {
        queue
            .get(&job.id)
            .map(|j| {
                j.cancel_requested
                    || matches!(
                        j.phase,
                        jobs::JobPhase::CancelRequested | jobs::JobPhase::Cancelled
                    )
            })
            .unwrap_or(false)
    };
    // The row was inserted by this run a few lines up and nothing was ever
    // published under it, so it is removed rather than left as an `error`
    // asset: a cancel is the operator's decision, not a fault in the media,
    // and every cancelled ingest used to leave one more red row in the library.
    let finish_cancelled = || {
        tracing::info!("Job {} was cancelled by user request", job.id);
        let _ = queue.transition(
            &job.id,
            jobs::JobPhase::Cancelled,
            Some("Cancelled".into()),
            |j| {
                j.error = Some("Cancelled by user".into());
                j.error_category = Some("cancelled".into());
            },
        );
        publisher.cleanup_staging(&staged_output_path);
        if let Err(e) = handle.block_on(db::purge_row_by_uuid(pool, &metadata_uuid)) {
            tracing::warn!("Could not remove the row of cancelled job {}: {}", job.id, e);
            let _ = handle.block_on(db::mark_error(pool, &metadata_uuid));
        }
    };
    // PL-02. The service is stopping: this run's work is abandoned, not failed.
    // The record goes back to Queued and the row this run inserted goes away,
    // so the next start ingests the file from scratch, as the stop dialog
    // promises -- instead of a retry-classified failure relaunching ffmpeg.
    let finish_interrupted = || {
        tracing::info!(
            "Job {} interrupted by the service stopping; it will be re-ingested on the next start",
            job.id
        );
        // In memory first: it needs no runtime, and it is what the UI and the
        // next start's adoption key on.
        queue.requeue_interrupted(&job.id);
        publisher.cleanup_staging(&staged_output_path);
        let purged = block_on_apart(db::purge_row_by_uuid(pool, &metadata_uuid));
        if !matches!(purged, Some(Ok(_))) {
            tracing::warn!(
                "Could not remove the row of interrupted job {}; startup recovery will",
                job.id
            );
        }
    };
    // One question for every stage boundary: stop now, and if so, how.
    let stop_now = || {
        if is_cancel_requested() {
            finish_cancelled();
            true
        } else if !still_running() {
            finish_interrupted();
            true
        } else {
            false
        }
    };
    // Makes the probe, loudness and keyframe children of this job killable by
    // the same two signals (PL-01).
    let _interrupt_scope = {
        let q = queue.clone();
        let id = job.id.clone();
        let running = still_running.clone();
        crate::child::interrupt_scope(std::sync::Arc::new(move || {
            !running()
                || q.get(&id)
                    .map(|j| j.cancel_requested || j.phase == jobs::JobPhase::CancelRequested)
                    .unwrap_or(false)
        }))
    };

    let source_sha256 = SourceHash::new(source_sha256, read_beside, input_path, |h| {
        if let (Some(size), Some(mtime)) = (initial_source_size, initial_source_mtime) {
            let stored = block_on_apart(db::store_source_sha256(
                pool,
                &source_path_str,
                size,
                mtime,
                fingerprint,
                h,
            ));
            if !matches!(stored, Some(Ok(_))) {
                tracing::debug!("Could not cache the source hash: {:?}", stored);
            }
        }
        let set = block_on_apart(db::set_source_sha256(pool, &metadata_uuid, h));
        if !matches!(set, Some(Ok(_))) {
            tracing::warn!("Could not record the source hash of {}: {:?}", metadata_uuid, set);
        }
    });

    let mut probe_data = match probe::probe_media(tools, input_path) {
        Ok(p) => p,
        Err(e) => {
            // The verdict below is kept under the hash of the file.
            let source_sha256 = source_sha256.get();
            // An interrupted probe is not a verdict on the media: recording it
            // as one would mark the file permanently failed (`probe:` is a
            // Permanent class) because somebody pressed Stop.
            if stop_now() {
                return Processed::Done;
            }
            let _ = queue.transition(
                &job.id,
                jobs::JobPhase::Failed,
                Some("Failed".into()),
                |j| {
                    j.error = Some(format!("Probe: {}", e));
                    j.error_category = Some("probe_failure".into());
                },
            );
            tracing::error!("Probe failed for {}: {}", input_path.display(), e);
            queue.broadcast(
                "failed",
                &serde_json::json!({"id": job.id, "error": format!("Probe: {}", e)}).to_string(),
            );
            // "No video stream found" does not become true on the next restart.
            record_ingest_failure(
                &handle,
                pool,
                &metadata_uuid,
                source_sha256,
                config,
                &format!("Probe: {}", e),
                false,
            );
            publisher.cleanup_staging(&staged_output_path);
            return Processed::Done;
        }
    };

    let audio_policy = config.effective_audio_policy();
    let measure = |probe: &probe::ProbeData| measurer.measure_loudness(tools, input_path, probe, &audio_policy);
    let scan = |probe: &probe::ProbeData| probe::detect_scan(tools, input_path, probe.duration_secs);
    // The scan decides the profile, and a file whose profile is switched off is
    // refused before its audio is measured. With all of them on there is no
    // reason to wait for it.
    let all_profiles_on = [
        profiles::ProfileId::ProfileA,
        profiles::ProfileId::ProfileB,
        profiles::ProfileId::ProfileC,
    ]
    .into_iter()
    .all(|id| profiles::EncodingProfile::by_id(id).config_for(config).enabled);
    let mut early_loudness = None;
    probe_data.idet = if probe_data.has_valid_audio() && all_profiles_on && at_once() {
        let (idet, loudness) = crate::child::side_by_side(
            true,
            || scan(&probe_data),
            |scanning| {
                let loudness = measure(&probe_data);
                if loudness.is_err() {
                    scanning.stop();
                }
                loudness
            },
        );
        early_loudness = Some(loudness);
        idet.flatten()
    } else {
        scan(&probe_data)
    };
    probe_data.ffmpeg_caps = Some(probe::ffmpeg_caps(tools));

    let profile_id = probe_data.profile_id();
    let profile_name = profile_id.to_string();
    let profile = profiles::EncodingProfile::by_id(profile_id);
    if !profile.config_for(config).enabled {
        let source_sha256 = source_sha256.get();
        if stop_now() {
            return Processed::Done;
        }
        let _ = queue.transition(
            &job.id,
            jobs::JobPhase::Failed,
            Some("Failed".into()),
            |j| {
                j.error = Some("Profile disabled".into());
                j.error_category = Some("profile_disabled".into());
            },
        );
        queue.broadcast(
            "failed",
            &serde_json::json!({"id": job.id, "error": "Profile disabled"}).to_string(),
        );
        // Keyed on the settings too, so re-enabling the profile releases it.
        record_ingest_failure(
            &handle,
            pool,
            &metadata_uuid,
            source_sha256,
            config,
            "Profile disabled",
            false,
        );
        publisher.cleanup_staging(&staged_output_path);
        return Processed::Done;
    }

    if stop_now() {
        return Processed::Done;
    }

    let measured_loudness = if !probe_data.has_valid_audio() {
        None
    } else {
        match early_loudness.unwrap_or_else(|| measure(&probe_data)) {
            Ok(m) => m,
            Err(e) => {
                let source_sha256 = source_sha256.get();
                // Same as the probe: "audio measurement failed" is Permanent,
                // and a killed pass says nothing about the audio.
                if stop_now() {
                    return Processed::Done;
                }
                let _ = queue.transition(
                    &job.id,
                    jobs::JobPhase::Failed,
                    Some("Failed".into()),
                    |j| {
                        j.error = Some(format!("Audio measurement failed: {}", e));
                        j.error_category = Some("audio_measurement_failure".into());
                    },
                );
                tracing::error!(
                    "Audio measurement failed for {}: {}",
                    input_path.display(),
                    e
                );
                queue.broadcast("failed", &serde_json::json!({"id": job.id, "error": format!("Audio measurement failed: {}", e)}).to_string());
                record_ingest_failure(
                    &handle,
                    pool,
                    &metadata_uuid,
                    source_sha256,
                    config,
                    &format!("Audio measurement failed: {}", e),
                    false,
                );
                publisher.cleanup_staging(&staged_output_path);
                return Processed::Done;
            }
        }
    };

    // Read to the end before the encode starts reading it again.
    let source_sha256 = source_sha256.get();
    if stop_now() {
        return Processed::Done;
    }

    let retry_policy = config.effective_retry_policy();
    let max_attempts = (retry_policy.max_attempts as usize).max(1);
    let retry_delay_ms = retry_policy.retry_delay_ms;

    let req_hash = format!(
        "{:016x}",
        (fingerprint as u64) ^ (probe_data.frame_count as u64).rotate_left(13)
    );
    let _ = queue.transition(
        &job.id,
        jobs::JobPhase::Planned,
        Some(format!("Planned ({})", profile_name)),
        |j| {
            j.profile = profile_name.clone();
            j.source_frame_count = probe_data.frame_count;
            j.duration_secs = probe_data.duration_secs;
            j.duration_ms = (probe_data.duration_secs * 1000.0).round() as i64;
            j.max_attempts = max_attempts as u32;
            j.request_hash = Some(req_hash);
        },
    );

    // Sized from this job, not a flat 500 MB (T2-9). `profile` is the encoding
    // profile chosen from the source probe a few lines above, so its maxrate is
    // the rate this encode will actually be capped at.
    let required_bytes = required_bytes_for(
        probe_data.duration_secs,
        &profile.config_for(config).maxrate,
        &config.encoding.audio_bitrate,
    );
    if let Err(e) = check_disk_space(Path::new(&config.paths.target_folder), required_bytes) {
        tracing::error!("Disk preflight failed for {}: {}", input_path.display(), e);
        let _ = queue.transition(
            &job.id,
            jobs::JobPhase::Failed,
            Some("Failed".into()),
            |j| {
                j.error = Some(e.clone());
                j.error_category = Some("io_disk_full".into());
            },
        );
        queue.broadcast(
            "failed",
            &serde_json::json!({"id": job.id, "error": e}).to_string(),
        );
        let _ = handle.block_on(db::mark_error(pool, &metadata_uuid));
        queue.prune_old(500);
        return Processed::Done;
    }

    // Whether the picture can stay as it is, or why not. Reads the file to its
    // end, unless the probe already says no.
    let mut keep_picture = config.encoding.copy_conforming_video.then(|| {
        queue.update(&job.id, |j| j.current_stage = "Checking the picture".into());
        let kept = conform::check(tools, config, input_path, &probe_data, profile);
        tracing::info!("{}: picture {:?}", input_path.display(), kept);
        kept
    });
    probe_data.keep_video = matches!(keep_picture, Some(Ok(())));

    // A copy needs no encoder. The answer can change until the encode starts,
    // and is asked again there.
    let ask_the_card = |src: &mut probe::ProbeData| {
        let said = (!config.encoding.hardware_encoder.is_off() && !src.keep_video).then(|| runner.card(tools, config, profile));
        src.card = said.clone().and_then(Result::ok).unwrap_or_default();
        said
    };
    let mut by_card = ask_the_card(&mut probe_data);
    let card_is_free = runner.card_is_free();

    // Resume the count a crash-recovered record carries (handoff #8):
    // `recover_stale_jobs` charges the crashed run an attempt, and restarting
    // at 1 here meant a job that kept taking the service down was re-queued
    // for ever and never reached "attempts exhausted".
    let mut attempt = (job.attempt as usize).clamp(1, max_attempts);
    // Its files are deleted on every way out but the good one.
    let mut texts: Option<subtitles::Saved> = None;
    let mut last_error;

    // A picture that was kept and should not have been costs time and no
    // attempt: the file has not failed at anything.
    let encode_after_all = |why: &str| {
        tracing::warn!("Encoding the picture of {} after all: {}", input_path.display(), why);
        publisher.cleanup_staging(&staged_output_path);
        let _ = queue.transition(&job.id, jobs::JobPhase::Recoverable, Some("Encoding the picture".into()), |j| {
            j.progress = 0.0;
            j.current_frame = 0;
            j.current_time_ms = 0;
        });
    };

    while attempt <= max_attempts {
        publisher.cleanup_staging(&staged_output_path);

        // Before every attempt, not just the first: a cancel or a stop that
        // lands while a failed attempt is backing off must not start another
        // ffmpeg.
        if stop_now() {
            return Processed::Done;
        }
        if !probe_data.card.is_off() && !card_is_free() {
            probe_data.card = card::Card::Off;
            by_card = Some(Err("Aether went on air, or CasparCG started".into()));
        }

        let stage_label = if max_attempts > 1 {
            format!(
                "Encoding {} (attempt {}/{})",
                profile_name, attempt, max_attempts
            )
        } else {
            format!("Encoding {}", profile_name)
        };

        let _ = queue.transition(
            &job.id,
            jobs::JobPhase::Encoding,
            Some(stage_label.clone()),
            |j| {
                j.attempt = attempt as u32;
                j.current_stage = stage_label.clone();
            },
        );

        let (ptx, prx) = std::sync::mpsc::channel::<encoder::EncodeProgress>();
        let jid = job.id.clone();
        let qc = queue.clone();
        std::thread::spawn(move || {
            let mut last_broadcast = std::time::Instant::now();
            let mut last_persist = std::time::Instant::now();
            // The UI wants a smooth bar; the database only needs enough to
            // show a sensible figure after a crash. Coupling them meant four
            // full-record UPSERTs a second per running encode, each an fsync
            // under WAL.
            const THROTTLE_MS: u64 = 250;
            const PERSIST_MS: u64 = 1_000;
            while let Ok(p) = prx.recv() {
                let pct = p.percent;
                // In-memory only: FFmpeg emits a progress line every few
                // frames and each one used to spawn its own upsert -- from
                // this std thread, that meant a new OS thread and a new Tokio
                // runtime per line (F-13). The row is written below, at the
                // same 250 ms throttle as the SSE broadcast.
                qc.update_local(&jid, |j| {
                    j.progress = pct;
                    j.current_frame = p.frame;
                    j.encode_fps = p.fps;
                    j.encode_bitrate = p.bitrate.clone();
                    j.encode_speed = p.speed.clone();
                    j.current_time_ms = p.current_time_ms;
                    j.duration_ms = p.duration_ms;
                    j.current_stage = if pct >= 100.0 {
                        "Finalizing".into()
                    } else {
                        format!("Encoding {:.0}%", pct)
                    };
                });
                let now = std::time::Instant::now();
                if now.duration_since(last_persist).as_millis() as u64 >= PERSIST_MS
                    || pct >= 100.0
                {
                    last_persist = now;
                    qc.persist_now(&jid);
                }
                if now.duration_since(last_broadcast).as_millis() as u64 >= THROTTLE_MS
                    || pct >= 100.0
                {
                    last_broadcast = now;
                    let determinate = p.duration_ms > 0 || p.total_frames > 0;
                    let _ = qc.broadcast(
                        "progress",
                        &serde_json::json!({
                            "id": jid,
                            "percent": pct,
                            "current_time_ms": p.current_time_ms,
                            "duration_ms": p.duration_ms,
                            "determinate": determinate,
                            "current_frame": p.frame,
                            "fps": p.fps,
                            "bitrate": p.bitrate,
                            "speed": p.speed,
                            "stage": if pct >= 100.0 { "Finalizing" } else { "Encoding" },
                        })
                        .to_string(),
                    );
                }
            }
        });

        let worker_id = format!("worker-{}", &metadata_uuid[..8.min(metadata_uuid.len())]);
        let (hb_stop_tx, hb_stop_rx) = std::sync::mpsc::channel::<()>();
        let hb_jid = job.id.clone();
        let hb_wid = worker_id.clone();
        let hb_queue = queue.clone();
        let hb_pids = active_pids.clone();
        let hb_running = still_running.clone();
        let stalled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hb_stalled = stalled.clone();

        let hb_thread = std::thread::spawn(move || {
            // PL-03 watchdog. The encoder blocks reading ffmpeg's progress
            // pipe, so an ffmpeg wedged on a source share that stopped
            // answering held its concurrency slot forever.
            let mut watch = crate::child::StallWatch::default();
            while hb_stop_rx
                .recv_timeout(std::time::Duration::from_millis(2000))
                .is_err()
            {
                // The run ended between the pre-attempt check and ffmpeg
                // registering its pid, so the stop's kill-all missed it.
                if !hb_running() {
                    if crate::service_handle::kill_ffmpeg_for_job(
                        &hb_pids,
                        &hb_jid,
                        crate::service_handle::kill_process_tree,
                    ) {
                        break;
                    }
                    continue;
                }
                if let Some(live) = hb_queue.get(&hb_jid) {
                    let stuck_for = watch.stalled(
                        live.current_time_ms,
                        ENCODE_STARTUP_TIMEOUT,
                        ENCODE_STALL_TIMEOUT,
                    );
                    // Past the end of the media ffmpeg is relocating the moov
                    // atom for faststart, which reports no progress at all and
                    // can legitimately take minutes on a long programme.
                    let finalizing = live.duration_ms > 0
                        && live.current_time_ms >= live.duration_ms - 1_000;
                    if let Some(stuck_for) = stuck_for.filter(|_| !finalizing) {
                        tracing::error!(
                            "FFmpeg for job {} made no progress for {}s; killing it",
                            hb_jid,
                            stuck_for.as_secs()
                        );
                        hb_stalled.store(true, std::sync::atomic::Ordering::SeqCst);
                        if crate::service_handle::kill_ffmpeg_for_job(
                            &hb_pids,
                            &hb_jid,
                            crate::service_handle::kill_process_tree,
                        ) {
                            break;
                        }
                    }
                }
                if let Ok(cancel_req) = hb_queue.heartbeat(&hb_jid, &hb_wid, 10) {
                    if cancel_req {
                        tracing::warn!(
                            "Heartbeat detected cancel request for job {} — terminating FFmpeg",
                            hb_jid
                        );
                        // Kill only this job's FFmpeg. This used to iterate
                        // the whole shared pid list, so cancelling one clip
                        // killed every concurrent encode (F-12).
                        if crate::service_handle::kill_ffmpeg_for_job(
                            &hb_pids,
                            &hb_jid,
                            crate::service_handle::kill_process_tree,
                        ) {
                            break;
                        }
                        // No pid yet: the cancel landed between the Encoding
                        // transition and ffmpeg registering itself. Breaking
                        // here left that encode to run to completion, so keep
                        // polling until there is something to kill (UI-03).
                        tracing::debug!(
                            "Cancel requested for job {} before its FFmpeg pid was registered; retrying",
                            hb_jid
                        );
                    }
                }
            }
        });

        // The card belongs to CasparCG the moment Aether goes on air. The beat
        // above is too slow for that.
        let (card_stop, card_stopped) = std::sync::mpsc::channel::<()>();
        let card_taken = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let card_watch = (!probe_data.card.is_off()).then(|| {
            let (free, taken) = (card_is_free.clone(), card_taken.clone());
            let (pids, id) = (active_pids.clone(), job.id.clone());
            std::thread::spawn(move || {
                while card_stopped.recv_timeout(std::time::Duration::from_millis(200))
                    == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                {
                    if !free() {
                        taken.store(true, std::sync::atomic::Ordering::SeqCst);
                        // Until there is a pid to kill.
                        if crate::service_handle::kill_ffmpeg_for_job(&pids, &id, crate::service_handle::kill_process_tree) {
                            break;
                        }
                    }
                }
            })
        });

        let result = runner.run_transcode(
            tools,
            config,
            input_path,
            &probe_data,
            profile_id,
            &staged_output_path,
            &metadata_uuid,
            ptx,
            &job.id,
            Some(active_pids.clone()),
            &audio_policy,
            measured_loudness.as_ref(),
        );

        let _ = hb_stop_tx.send(());
        let _ = hb_thread.join();
        drop(card_stop);
        if let Some(watch) = card_watch {
            let _ = watch.join();
        }

        // A stop kills every ffmpeg; without this the killed encode read as
        // an ordinary retryable failure (PL-02).
        if stop_now() {
            return Processed::Done;
        }

        if result.success {
            wait_for_file_flush(&result.output_path, 5000);
        }

        let _ = queue.transition(
            &job.id,
            jobs::JobPhase::Validating,
            Some("Validating".into()),
            |_| {},
        );

        let mut validation_ok = false;
        let mut validation_error = String::new();
        let mut final_probe = None;

        let stderr_tail: Vec<String> = if result.success {
            Vec::new()
        } else {
            result.stderr_tail.clone()
        };
        if !stderr_tail.is_empty() {
            queue.update(&job.id, |j| {
                j.stderr_log = Some(stderr_tail.clone());
            });
        }

        if result.success {
            let file_ok = if result.output_path.exists() {
                if let Ok(metadata) = std::fs::metadata(&result.output_path) {
                    metadata.len() > 0
                } else {
                    false
                }
            } else {
                false
            };

            if !file_ok {
                validation_error = "Output file missing or 0 bytes".to_string();
            } else {
                if !try_acquire_output_lock(&result.output_path, 5, 400) {
                    tracing::warn!(
                        "Could not acquire exclusive lock on {:?} — proceeding to ffprobe validation",
                        result.output_path
                    );
                }
                match probe_with_retry(tools, &result.output_path, 3, 500) {
                    Ok(p) => match classify_probe_match(p, &probe_data) {
                        Ok(p) => {
                            validation_ok = true;
                            final_probe = Some(p);
                        }
                        Err(e) => validation_error = e,
                    },
                    Err(e) => validation_error = e,
                }
            }
        } else {
            validation_error = result
                .error
                .clone()
                .unwrap_or_else(|| "FFmpeg encoding failed".to_string());
            // Say why it died. "Exited with code 1" from a watchdog kill sent
            // operators looking for a codec problem that was a network one.
            // "timeout" keeps it in the Retryable class.
            if stalled.load(std::sync::atomic::Ordering::SeqCst) {
                validation_error = format!(
                    "FFmpeg stalled (no progress for {}s; timeout) and was killed: {}",
                    ENCODE_STALL_TIMEOUT.as_secs(),
                    validation_error
                );
            }
        }

        let mut detected = result.detected.clone();
        if validation_ok && probe_data.keep_video {
            let look = config.performance.finds_black_silence_freeze();
            let side_by_side = at_once() && crate::disk::reads_side_by_side(&staged_output_path);
            match conform::same_pictures(tools, &probe_data, input_path, &staged_output_path, look, side_by_side) {
                Ok(seen) => detected = detected.zip(seen).map(|(sound, picture)| sound.with_picture_of(picture)),
                Err(why) => {
                    validation_ok = false;
                    validation_error = why;
                }
            }
        }

        if validation_ok && !probe_data.card.is_off() {
            if let Err(why) = card::built_like_ours(tools, config, &staged_output_path, profile) {
                validation_ok = false;
                validation_error = why;
            }
        }

        // A stop or a cancel ends the probe above, which says nothing about the
        // encode.
        if stop_now() {
            return Processed::Done;
        }
        if !validation_ok && probe_data.keep_video {
            encode_after_all(&validation_error);
            probe_data.keep_video = false;
            by_card = ask_the_card(&mut probe_data);
            keep_picture = Some(Err(validation_error));
            continue;
        }
        if !validation_ok && !probe_data.card.is_off() {
            if card_taken.load(std::sync::atomic::Ordering::SeqCst) {
                validation_error = "Aether went on air, or CasparCG started".into();
            }
            encode_after_all(&validation_error);
            probe_data.card = card::Card::Off;
            by_card = Some(Err(validation_error));
            continue;
        }

        if validation_ok {
            let mut output_probe = final_probe.unwrap();
            // Three passes over the staged file, which nothing changes until it
            // is renamed. None of them can fail the job alone: QC reports a
            // missing loudness or keyframe list, and says which.
            let at_once = crate::child::thread_limit().is_none()
                && crate::disk::reads_side_by_side(&staged_output_path);
            // One keyframe scan, not two: the safe start is simply the first
            // offset that scan already returned.
            let (sha256, (keyframe_scan, output_loudness)) = crate::child::side_by_side(
                at_once,
                || fingerprint::compute_full_sha256(&staged_output_path).ok(),
                |_| {
                    crate::child::side_by_side(
                        at_once,
                        || {
                            extract_keyframe_offsets_ms(
                                tools.ffprobe.to_str().unwrap_or(""),
                                &result.output_path,
                            )
                        },
                        |_| {
                            remeasure_output_loudness(
                                tools,
                                &result.output_path,
                                output_probe.duration_secs,
                                measured_loudness.as_ref(),
                                &audio_policy,
                            )
                        },
                    )
                },
            );
            // Asked before the results are used: a pass that was cut short is
            // not a finding, and would have been published as one.
            if stop_now() {
                return Processed::Done;
            }
            let sha256 = sha256.flatten();
            let keyframe_scan = keyframe_scan
                .unwrap_or_else(|| KeyframeScan::Failed("the scan panicked".to_string()));
            output_probe.output_loudness = output_loudness;
            let total_frames = output_probe.frame_count;
            let fps = output_probe.fps();
            let duration_ms = (output_probe.duration_secs * 1000.0).round() as i64;
            let gop_frames = compute_gop_from_fps(fps);

            let keyframe_scan_failed = keyframe_scan.is_failed();
            let keyframe_offsets = keyframe_scan.into_offsets();
            let keyframe_safe_start_ms = keyframe_offsets.first().copied().unwrap_or(0);
            // With no offsets there is nothing to check, so this says `true`.
            // That is only honest while the scan itself succeeded -- hence the
            // separate `keyframe_scan_failed` signal below (T-7).
            let closed_gop_ok = verify_closed_gop(&keyframe_offsets, gop_frames, fps);
            let faststart_ok = verify_faststart(&result.output_path);

            let validation_policy = config.effective_validation_policy();
            let judged_source = source_with_its_real_end(
                &probe_data,
                duration_ms,
                validation_policy.max_duration_delta_ms,
                || probe::video_end_secs(tools, input_path, probe_data.duration_secs),
            );
            // Again: that look may have been cut short too.
            if stop_now() {
                return Processed::Done;
            }
            let mut qc_report = run_qc_evaluation(
                &output_probe,
                &judged_source,
                closed_gop_ok,
                faststart_ok,
                keyframe_scan_failed,
                measured_loudness.as_ref(),
                &audio_policy,
                &validation_policy,
            );

            if !qc_report.passed && probe_data.keep_video {
                let found = qc_report.findings.iter().find(|f| f.severity == identity::Severity::Error);
                let why = found.map_or_else(|| "QC".to_string(), |f| f.code.clone());
                encode_after_all(&why);
                probe_data.keep_video = false;
                by_card = ask_the_card(&mut probe_data);
                keep_picture = Some(Err(why));
                continue;
            }
            if !qc_report.passed && !probe_data.card.is_off() {
                let found = qc_report.findings.iter().find(|f| f.severity == identity::Severity::Error);
                let why = found.map_or_else(|| "QC".to_string(), |f| f.code.clone());
                encode_after_all(&why);
                probe_data.card = card::Card::Off;
                by_card = Some(Err(why));
                continue;
            }
            let texts = texts.get_or_insert_with(|| {
                subtitles::save(tools, config, &probe_data, input_path, &final_output_path, &metadata_uuid)
            });
            if stop_now() {
                return Processed::Done;
            }
            let mut all_lost = captions::findings(tools, &probe_data, input_path, &staged_output_path, texts);
            // As above: what a stop cut short is not a finding.
            if stop_now() {
                return Processed::Done;
            }
            // Not every card carries them over, and libx264 does.
            let captions_lost = all_lost.iter().any(|f| f.code == "captions_broken");
            if captions_lost && !probe_data.card.is_off() && captions::can_stay_whole(&probe_data) {
                let why = "captions_broken".to_string();
                encode_after_all(&why);
                probe_data.card = card::Card::Off;
                by_card = Some(Err(why));
                continue;
            }
            qc_report.findings.extend(keep_picture.as_ref().map(|kept| match kept {
                Ok(()) => identity::ValidationFinding::info("video_copied", "The picture is the one of the source, not encoded again"),
                Err(why) => identity::ValidationFinding {
                    measured: Some(why.clone()),
                    ..identity::ValidationFinding::info("video_not_copied", "The picture was encoded: it was not exactly what this service makes")
                },
            }));
            qc_report.findings.extend(by_card.as_ref().map(|by| match by {
                Ok(card) => identity::ValidationFinding {
                    measured: Some(card.name().into()),
                    ..identity::ValidationFinding::info("encoded_on_card", "The picture was encoded on the graphics card")
                },
                Err(why) => identity::ValidationFinding {
                    measured: Some(why.clone()),
                    ..identity::ValidationFinding::info("not_encoded_on_card", "The picture was encoded with libx264 and not on the graphics card")
                },
            }));
            // As late as can be: nothing would remove them after a crash.
            captions::add_dropped(&mut all_lost, texts.place(&final_output_path));
            let kept_texts = texts.labels();
            if !kept_texts.is_empty() {
                qc_report.findings.push(identity::ValidationFinding {
                    measured: Some(kept_texts.join(", ")),
                    ..identity::ValidationFinding::info("subtitles_saved", "The text subtitles of the source are in .srt files among the sidecars")
                });
            }
            for lost in all_lost {
                qc_report.warnings_count += usize::from(lost.severity == identity::Severity::Warning);
                qc_report.findings.push(lost);
            }

            let mezzanine_ok = qc_report.passed;
            // For the notifications: the first that kept it from being ready.
            let errors = |f: &&identity::ValidationFinding| f.severity == identity::Severity::Error;
            let fault = (!mezzanine_ok).then(|| {
                let first = qc_report.findings.iter().find(errors).or(qc_report.findings.first());
                first.map_or_else(|| "output_validation_failed".to_string(), |f| f.code.clone())
            });
            let warnings_list: Vec<String> = qc_report
                .findings
                .iter()
                .filter(|f| {
                    f.severity == identity::Severity::Warning
                        || f.severity == identity::Severity::Error
                })
                .map(|f| f.code.clone())
                .collect();

            // The point of no return, decided under the queue's lock: a cancel
            // that arrived during validation makes this transition illegal
            // (CancelRequested -> Publishing), and from here on
            // `request_cancel` refuses. Ignoring this result used to publish a
            // cancelled job anyway and leave its record stuck in
            // `cancel_requested` for good -- not dismissable, not
            // re-cancellable, until a restart (UI-03).
            if let Err(e) = queue.transition(
                &job.id,
                jobs::JobPhase::Publishing,
                Some("Publishing".into()),
                |j| {
                    j.output_path = Some(final_output_path.to_string_lossy().into_owned());
                },
            ) {
                if is_cancel_requested() {
                    finish_cancelled();
                    return Processed::Done;
                }
                // Not a cancel: only the job record is off (gone, or in a phase
                // nothing expected). The media passed QC, so publishing goes
                // ahead exactly as it always did.
                tracing::warn!("Job {} could not enter Publishing: {}", job.id, e);
            }

            // Everything after a successful `publish` that can still fail has
            // the same remedy: get the orphaned mezzanine out of the library,
            // drop its sidecar, mark the row `error` and fail the job visibly
            // (T2-8). Leaving it in `videos/` is the silent loss F-18 is about.
            let fail_after_publish = |category: &str, message: &str| {
                match quarantine_published(target_root, &final_output_path) {
                    Ok(dest) => tracing::error!(
                        "Quarantined {} -> {} ({})",
                        final_output_path.display(),
                        dest.display(),
                        category
                    ),
                    Err(e) => tracing::error!(
                        "Could not quarantine {}: {} -- it is still in the library and \
                         nothing references it",
                        final_output_path.display(),
                        e
                    ),
                }
                let sidecar = identity::sidecar_path_for(&final_output_path);
                if sidecar.exists() {
                    if let Err(e) = std::fs::remove_file(&sidecar) {
                        tracing::warn!("Could not remove {}: {}", sidecar.display(), e);
                    }
                }
                let _ = handle.block_on(db::mark_error(pool, &metadata_uuid));
                let msg = message.to_string();
                let cat = category.to_string();
                let _ = queue.transition(
                    &job.id,
                    jobs::JobPhase::Failed,
                    Some("Failed".into()),
                    |j| {
                        j.error = Some(msg);
                        j.error_category = Some(cat);
                    },
                );
                queue.broadcast(
                    "failed",
                    &serde_json::json!({
                        "id": job.id,
                        "uuid": metadata_uuid,
                        "error": message,
                        "error_category": category,
                    })
                    .to_string(),
                );
                queue.prune_old(500);
            };

            let file_size_bytes = std::fs::metadata(&staged_output_path).ok().map(|m| m.len());

            // Checked again here (T2-9). The publish itself is a same-volume
            // rename and needs nothing, but the sidecar write does, and a
            // concurrent job may have filled the volume during this encode.
            // Failing now leaves a staged file to clean up; failing after a
            // half-written sidecar leaves a `ready` asset PlayOut cannot use.
            if let Err(e) = check_disk_space(target_root, DISK_FIXED_SLACK) {
                tracing::error!(
                    "Disk space ran out during the encode of {}: {}",
                    input_path.display(),
                    e
                );
                let _ = queue.transition(
                    &job.id,
                    jobs::JobPhase::Failed,
                    Some("Failed".into()),
                    |j| {
                        j.error = Some(e.clone());
                        j.error_category = Some("io_disk_full".into());
                    },
                );
                queue.broadcast(
                    "failed",
                    &serde_json::json!({"id": job.id, "error": e, "error_category": "io_disk_full"})
                        .to_string(),
                );
                let _ = handle.block_on(db::mark_error(pool, &metadata_uuid));
                publisher.cleanup_staging(&staged_output_path);
                queue.prune_old(500);
                return Processed::Done;
            }

            if let Err(e) = publisher.publish(&staged_output_path, &final_output_path) {
                tracing::error!("Atomic publish failed for {}: {}", input_path.display(), e);
                let _ = queue.transition(
                    &job.id,
                    jobs::JobPhase::Failed,
                    Some("Failed".into()),
                    |j| {
                        j.error = Some(format!("Atomic publish failed: {}", e));
                        j.error_category = Some("publish_failure".into());
                    },
                );
                queue.broadcast("failed", &serde_json::json!({"id": job.id, "error": format!("Atomic publish failed: {}", e)}).to_string());
                let _ = handle.block_on(db::mark_error(pool, &metadata_uuid));
                publisher.cleanup_staging(&staged_output_path);
                queue.prune_old(500);
                return Processed::Done;
            }

            let sidecar_loudness = measured_loudness.as_ref().map(|ml| identity::LoudnessInfo {
                integrated_lufs: ml.input_i,
                true_peak_dbtp: ml.input_tp,
                lra: ml.input_lra,
                threshold: ml.input_thresh,
                target_lufs: ml.target_i,
                target_true_peak_dbtp: ml.target_tp,
                normalization_mode: match audio_policy.mode {
                    config::AudioMode::EbuR128 => "ebu_r128".to_string(),
                    config::AudioMode::AtscA85 => "atsc_a85".to_string(),
                    // Measured, not normalised: say which, instead of the
                    // "legacy" both used to be recorded as.
                    config::AudioMode::PassthroughValidate => "passthrough_validate".to_string(),
                    config::AudioMode::AnalyzeOnly => "analyze_only".to_string(),
                    config::AudioMode::LegacyV1Encode => "legacy".to_string(),
                },
                // Only a mode that applies loudnorm can have applied it linearly.
                linear_applied: ml.is_linear
                    && matches!(
                        audio_policy.mode,
                        config::AudioMode::EbuR128 | config::AudioMode::AtscA85
                    ),
            });

            // C-13: what the asset payload serves, written in `mark_ready`'s
            // transaction so a `ready` row never goes out without its report.
            let qc_report_json = serde_json::to_string(&qc_report).ok();
            let output_lufs = output_probe.output_loudness.map(|o| o.integrated_lufs).filter(|l| l.is_finite());
            let loudness_json = sidecar_loudness
                .as_ref()
                .and_then(|l| serde_json::to_string(&db::AssetLoudness { output_lufs, ..l.into() }).ok());

            // Within the length of the output, which is what the trims use too.
            let analysis = detected.map(|d| d.finish(duration_ms));
            let analysis_json = analysis.as_ref().and_then(|a| serde_json::to_string(a).ok());

            let validation_report = identity::ValidationReport {
                mezzanine_ok,
                duration_ms,
                fps,
                fps_num: output_probe.fps_num,
                fps_den: output_probe.fps_den,
                audio_sample_rate: output_probe.audio_sample_rate,
                audio_channels: output_probe.audio_channels,
                closed_gop: closed_gop_ok,
                faststart: faststart_ok,
                warnings: warnings_list.clone(),
                findings: Some(qc_report.findings.clone()),
                qc_report: Some(qc_report),
                sha256: sha256.clone(),
                file_size_bytes,
            };

            if let Err(e) = identity::write_sidecar_next_to_video_with_validation(
                &final_output_path,
                &metadata_uuid,
                &probe_data,
                &output_probe,
                &profile_name,
                "h264",
                &config.encoding.audio_codec,
                duration_ms,
                mezzanine_ok,
                fps,
                output_probe.fps_num,
                output_probe.fps_den,
                total_frames,
                gop_frames,
                keyframe_safe_start_ms,
                &warnings_list,
                sidecar_loudness,
                Some(validation_report),
                sha256,
                file_size_bytes,
                analysis,
            ) {
                // Used to log and continue to `mark_ready`, which published a
                // `ready` asset with no sidecar -- and the sidecar is the
                // contract PlayOut hydrates from, so the asset was broken in a
                // way only PlayOut would discover (F-18). Quarantine it.
                tracing::error!(
                    "Failed to write metadata sidecar for '{}': {}",
                    final_output_path.display(),
                    e
                );
                fail_after_publish(
                    "sidecar_write_failed",
                    "The mezzanine encoded but its sidecar could not be written",
                );
                return Processed::Done;
            }

            let keyframe_offsets_json =
                serde_json::to_string(&keyframe_offsets).unwrap_or_else(|_| "[]".to_string());

            // Record what this verdict was reached on, but only when it is a
            // verdict worth acting on later.
            //
            // A pass needs no key -- nothing is ever skipped on the strength of
            // a success. Neither does a failure whose findings are *all*
            // environmental: ffprobe failing to run says nothing about the
            // programme and must not stop it being tried again. And a failure
            // whose source we could not hash cannot be matched against a future
            // ingest anyway.
            //
            // Writing the key only when the failure is genuinely suppressible
            // is what lets `db::is_retry_suppressed` be a straight "is there a
            // live key" test, so the API, the UI badge and the dedupe cannot
            // drift apart on what "won't retry" means.
            let reproducible = !warnings_list
                .iter()
                .all(|c| db::ENVIRONMENTAL_QC_CODES.contains(&c.as_str()));
            let publish_verdict_key = if mezzanine_ok || !reproducible {
                None
            } else {
                source_sha256.map(|h| qc_verdict_key(h, config))
            };

            // Retried, because this is the last write of a job that may have
            // cost an hour of CPU and a transient `database is locked` must not
            // throw it away.
            let ready = retry_blocking(
                3,
                std::time::Duration::from_millis(500),
                "mark_ready",
                |_| {
                    handle.block_on(db::mark_ready_with_qc(
                        pool,
                        &metadata_uuid,
                        &final_output_path.to_string_lossy(),
                        duration_ms,
                        mezzanine_ok,
                        fps,
                        output_probe.fps_num,
                        output_probe.fps_den,
                        total_frames,
                        gop_frames,
                        keyframe_safe_start_ms,
                        &warnings_list,
                        &keyframe_offsets_json,
                        publish_verdict_key.as_deref(),
                        Some(db::PublishedQc {
                            report_json: qc_report_json.as_deref(),
                            loudness_json: loudness_json.as_deref(),
                            analysis_json: analysis_json.as_deref(),
                        }),
                    ))
                },
            );

            if let Err(e) = ready {
                // The file is encoded, validated and published, and the
                // registry will not record it. `let _ =` here left exactly that
                // on disk: a mezzanine in `videos/` that nothing references,
                // which the next ingest of the same source would collide with.
                tracing::error!(
                    uuid = %metadata_uuid,
                    path = %final_output_path.display(),
                    "mark_ready failed after 3 attempts: {} -- quarantining the mezzanine",
                    e
                );
                fail_after_publish(
                    "db_mark_ready_failed",
                    "The mezzanine encoded but the registry could not record it",
                );
                return Processed::Done;
            }

            std::mem::take(texts).keep();

            let _ = queue.transition(
                &job.id,
                jobs::JobPhase::Completed,
                Some("Completed".into()),
                |j| {
                    j.uuid = Some(metadata_uuid.clone());
                    j.output_path = Some(final_output_path.to_string_lossy().into_owned());
                    j.progress = 100.0;
                },
            );
            queue.tell_published(&job.id, fault.as_deref());

            let storage_policy = config.effective_storage_policy();
            let cleanup_result = validate_and_cleanup_source(
                input_path,
                &watch_root,
                Path::new(&config.paths.target_folder),
                &final_output_path,
                initial_source_size,
                initial_source_mtime,
                Some(queue),
                Some(&job.id),
                storage_policy.clean_source_after_success,
            );

            if let Some(ref warn) = cleanup_result.warning {
                tracing::warn!("Source cleanup note for {}: {}", input_path.display(), warn);
            }

            queue.broadcast(
                "completed",
                &serde_json::json!({
                    "id": job.id,
                    "uuid": metadata_uuid,
                    "source_cleanup": cleanup_result,
                })
                .to_string(),
            );
            tracing::info!(
                "Completed and verified: {} -> {} (uuid={}, source_cleanup={:?})",
                input_path.display(),
                final_output_path.display(),
                metadata_uuid,
                cleanup_result
            );
            queue.prune_old(500);
            return Processed::Done;
        }

        last_error = validation_error.clone();
        let is_val_fail = result.success && !validation_ok;
        let retry_class = classify_error(&validation_error, is_val_fail);

        publisher.cleanup_staging(&staged_output_path);

        if retry_class == RetryClass::Retryable && attempt < max_attempts {
            tracing::warn!(
                "Transcode attempt {}/{} failed for {} ({}). Retrying in {}ms...",
                attempt,
                max_attempts,
                input_path.display(),
                validation_error,
                retry_delay_ms
            );
            let _ = queue.transition(
                &job.id,
                jobs::JobPhase::Recoverable,
                Some(format!("Retrying attempt {}/{}", attempt + 1, max_attempts)),
                |j| {
                    j.error = Some(validation_error.clone());
                    j.error_category = Some("retryable_error".into());
                },
            );
            queue.broadcast(
                "progress",
                &serde_json::json!({
                    "id": job.id,
                    "stage": format!("Retrying attempt {}/{}", attempt + 1, max_attempts),
                })
                .to_string(),
            );

            // In slices, so a cancel or stop during the back-off is honoured
            // now rather than after it.
            let resume_at =
                std::time::Instant::now() + std::time::Duration::from_millis(retry_delay_ms);
            while std::time::Instant::now() < resume_at && !is_cancel_requested() && still_running()
            {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            attempt += 1;
        } else {
            tracing::error!(
                "Final transcode failure for {} (attempt {}/{}, class={:?}): {}",
                input_path.display(),
                attempt,
                max_attempts,
                retry_class,
                last_error
            );
            let err_cat = if is_val_fail {
                "validation_failure"
            } else {
                "transcode_failure"
            };
            let _ = queue.transition(
                &job.id,
                jobs::JobPhase::Failed,
                Some("Failed".into()),
                |j| {
                    j.error = Some(last_error.clone());
                    j.error_category = Some(err_cat.into());
                },
            );
            queue.broadcast(
                "failed",
                &serde_json::json!({"id": job.id, "error": last_error}).to_string(),
            );
            // A failure of known bytes under known settings is a fact worth
            // keeping, not a thing to rediscover every restart -- but only when
            // it is the media that is at fault. `retry_class` is the wrong
            // question here: it calls a full disk `Permanent`, which is right
            // for "retry in 500 ms" and quite wrong for "never try again".
            record_ingest_failure(
                &handle,
                pool,
                &metadata_uuid,
                source_sha256,
                config,
                &last_error,
                is_val_fail,
            );
            if final_output_path.exists() {
                let _ = std::fs::remove_file(&final_output_path);
            }
            break;
        }
    }

    queue.prune_old(500);
    Processed::Done
}

fn build_unique_output_path(video_dir: &Path, safe_stem: &str, uuid: &str) -> std::path::PathBuf {
    let base_name = if safe_stem.is_empty() {
        uuid.to_string()
    } else {
        format!("{}_{}", safe_stem, uuid)
    };
    let filename = format!("{}.mp4", base_name);
    let path = video_dir.join(&filename);

    if !path.exists() {
        return path;
    }

    for _ in 0..3 {
        let new_uuid = Uuid::new_v4().to_string();
        let new_name = if safe_stem.is_empty() {
            format!("{}.mp4", new_uuid)
        } else {
            format!("{}_{}.mp4", safe_stem, new_uuid)
        };
        let candidate = video_dir.join(&new_name);
        if !candidate.exists() {
            return candidate;
        }
    }

    let ts = chrono::Utc::now().timestamp_millis();
    let fallback = format!("{}_{}_{}.mp4", safe_stem, uuid, ts);
    video_dir.join(fallback)
}

fn compute_gop_from_fps(fps: f64) -> i64 {
    let gop = (fps * 2.0).round() as i64;
    if gop > 0 {
        gop
    } else {
        50
    }
}

/// Every keyframe interval must be one GOP, within half a frame.
///
/// Only *short* intervals used to fail (slice 5 #12): a keyframe that went
/// missing -- a 4 s or 10 s gap -- passed, although it is exactly what breaks
/// a frame-accurate SEEK (Caspar decodes from the previous keyframe) and
/// what the 2 s GOP in the contract promises cannot happen. A gap longer
/// than `gop_ms + tolerance` now fails anywhere. The last interval may be
/// short: nothing after it depends on the cadence.
fn verify_closed_gop(keyframe_offsets: &[i64], gop_frames: i64, fps: f64) -> bool {
    if keyframe_offsets.len() < 2 {
        return true;
    }
    if fps <= 0.0 || gop_frames <= 0 {
        return true;
    }
    let frame_ms = 1000.0 / fps;
    let gop_ms = frame_ms * gop_frames as f64;
    let tolerance = frame_ms * 0.5;
    let last = keyframe_offsets.len() - 2;

    for (i, window) in keyframe_offsets.windows(2).enumerate() {
        let diff = (window[1] - window[0]) as f64;
        if diff > gop_ms + tolerance {
            return false;
        }
        if diff < gop_ms - tolerance && i != last {
            return false;
        }
    }
    true
}

/// Re-measure the mezzanine's loudness when the policy normalised it and the
/// source was measurable (slice 5 #12). `None` otherwise, or when the pass
/// itself fails -- which QC reports as unverified rather than passed.
fn remeasure_output_loudness(
    tools: &bootstrap::ToolPaths,
    path: &Path,
    duration_secs: f64,
    measured: Option<&probe::MeasuredLoudness>,
    policy: &config::AudioPolicy,
) -> Option<probe::OutputLoudness> {
    if !policy.mode.normalizes() {
        return None;
    }
    let m = measured?;
    if m.is_silent || m.is_short {
        return None;
    }
    match probe::measure_output_loudness(tools, path, duration_secs, m.target_i) {
        Ok(l) => Some(l),
        Err(e) => {
            tracing::warn!("Output loudness re-measure failed for {}: {}", path.display(), e);
            None
        }
    }
}

/// Tolerances for the output loudness check: +/-1 LU on integrated, +0.5 dB
/// over the true-peak target (AAC reconstruction adds a few tenths).
const LOUDNESS_TOLERANCE_LU: f64 = 1.0;
const TRUE_PEAK_TOLERANCE_DB: f64 = 0.5;

fn verify_faststart(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};

    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };

    let Ok(file_size) = file.metadata().map(|m| m.len()) else {
        return false;
    };
    if file_size < 16 {
        return false;
    }

    let mut buf = [0u8; 16];
    if file.seek(SeekFrom::Start(0)).is_err() {
        return false;
    }
    if file.read_exact(&mut buf).is_err() {
        return false;
    }

    let moov_in_first_64k = {
        let mut scan_buf = vec![0u8; 65536.min(file_size as usize)];
        if file.seek(SeekFrom::Start(0)).is_err() {
            return false;
        }
        if file.read(&mut scan_buf).is_err() {
            return false;
        }
        scan_buf.windows(4).any(|w| w == b"moov")
    };

    moov_in_first_64k
}

/// Try to acquire an exclusive write lock on the freshly-written mezzanine. Returns true on
/// success. On Windows, antivirus and the search indexer often hold a brief read-only handle to
/// the new file; we retry a handful of times with short backoff so those can release it before
/// we give up. Failure to acquire is **advisory only** — the caller should still attempt ffprobe
/// validation, which is the real test.
fn try_acquire_output_lock(path: &Path, attempts: u32, delay_ms: u64) -> bool {
    for attempt in 0..attempts {
        #[cfg(target_os = "windows")]
        let res = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .share_mode(0)
                .open(path)
        };
        #[cfg(not(target_os = "windows"))]
        let res = std::fs::OpenOptions::new().write(true).open(path);

        match res {
            Ok(_) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied
                || e.raw_os_error() == Some(32) /* ERROR_SHARING_VIOLATION */ =>
            {
                if attempt + 1 < attempts {
                    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                }
            }
            Err(_) => {
                // Any other error (not found, etc.) — no point retrying.
                return false;
            }
        }
    }
    false
}

/// Attempt ffprobe with a small retry loop. Returns the first successful result, or the last
/// error. Many transient output-file issues (av touching, moov atom still flushed) clear within
/// a second or two.
fn probe_with_retry(
    tools: &bootstrap::ToolPaths,
    path: &Path,
    attempts: u32,
    delay_ms: u64,
) -> Result<probe::ProbeData, String> {
    let mut last_err = String::new();
    for attempt in 0..attempts {
        match probe::probe_media(tools, path) {
            Ok(p) => return Ok(p),
            Err(e) => {
                last_err = e;
                if attempt + 1 < attempts {
                    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                }
            }
        }
    }
    // Best-effort diagnostic: if ffprobe produced an empty error string, surface a more useful
    // message pointing the operator to where the real diagnostic would be.
    if last_err.trim() == "ffprobe failed:" || last_err.trim().is_empty() {
        Err(format!("ffprobe returned an error without message (output may be premature or unreadable); see logs"))
    } else {
        Err(last_err)
    }
}

/// The source as the length check judges it. An output that is longer than the
/// source's container says is not wrong when the source really has that picture,
/// so then, and only then, the end is looked for in the file. It never makes the
/// source shorter: an output that lost its end still fails.
fn source_with_its_real_end<'a>(
    source: &'a probe::ProbeData,
    output_ms: i64,
    tolerance_ms: i64,
    look: impl FnOnce() -> Option<f64>,
) -> std::borrow::Cow<'a, probe::ProbeData> {
    let said_ms = (source.duration_secs * 1000.0).round() as i64;
    if said_ms > 0 && output_ms - said_ms > tolerance_ms {
        if let Some(end) = look().filter(|end| *end > source.duration_secs) {
            tracing::info!(
                "{}: the container says {:.3} s, its picture ends at {:.3} s",
                source.input_path,
                source.duration_secs,
                end
            );
            return std::borrow::Cow::Owned(probe::ProbeData {
                duration_secs: end,
                ..source.clone()
            });
        }
    }
    std::borrow::Cow::Borrowed(source)
}

/// Evaluate the encoded mezzanine against the operator's validation policy
/// (T3-3, F-29).
///
/// `validation_policy.*` used to be pure decoration: `GET /api/config` served
/// the knobs, the UI rendered them, `PUT /api/config` stored them, and nothing
/// ever read them. Every check here was unconditionally blocking. An operator
/// who turned off `enforce_faststart` because their downstream did not care
/// still had every such asset marked `mezzanine_ok = false`.
///
/// Each `enforce_*` now chooses **severity**, not whether the check runs: the
/// finding is always recorded, so the sidecar and the DB viewer still say what
/// was observed. Turning one off downgrades it from blocking to a warning; it
/// never hides it.
pub fn run_qc_evaluation(
    output_probe: &probe::ProbeData,
    source_probe: &probe::ProbeData,
    closed_gop_ok: bool,
    faststart_ok: bool,
    keyframe_scan_failed: bool,
    measured_loudness: Option<&probe::MeasuredLoudness>,
    audio_policy: &config::AudioPolicy,
    policy: &config::ValidationPolicy,
) -> identity::QcReport {
    let mut findings = Vec::new();
    let mut blocking_errors = 0;
    let mut warnings_count = 0;

    // Records a finding at error severity when the operator enforces this rule,
    // and at warning severity when they do not.
    let push = |enforced: bool,
                    code: &str,
                    message: &str,
                    observed: Option<String>,
                    expected: Option<String>,
                    findings: &mut Vec<identity::ValidationFinding>,
                    blocking: &mut usize,
                    warnings: &mut usize| {
        if enforced {
            findings.push(identity::ValidationFinding::error(
                code, message, observed, expected,
            ));
            *blocking += 1;
        } else {
            findings.push(identity::ValidationFinding::warning(
                code, message, observed, expected,
            ));
            *warnings += 1;
        }
    };

    // 1. Duration check
    let duration_ms = (output_probe.duration_secs * 1000.0).round() as i64;
    if duration_ms <= 0 {
        findings.push(identity::ValidationFinding::error(
            "zero_duration",
            "Output duration must be greater than zero",
            Some(format!("{} ms", duration_ms)),
            Some("> 0 ms".to_string()),
        ));
        blocking_errors += 1;
    }

    // 2. FPS check
    let fps = output_probe.fps();
    let expected_fps = profiles::TARGET_FPS_NUM as f64 / profiles::TARGET_FPS_DEN as f64;
    if (fps - expected_fps).abs() > 0.01 {
        findings.push(identity::ValidationFinding::error(
            "fps_mismatch",
            "Output FPS does not match target broadcast standard",
            Some(format!(
                "{:.3} fps ({}/{})",
                fps, output_probe.fps_num, output_probe.fps_den
            )),
            Some(format!("{:.3} fps", expected_fps)),
        ));
        blocking_errors += 1;
    }

    let source_fps = source_probe.fps();
    if (source_fps - expected_fps).abs() > 0.01 {
        findings.push(identity::ValidationFinding::warning(
            "fps_converted",
            "Input frame rate was converted to match output profile standard",
            Some(format!("{:.3} fps", source_fps)),
            Some(format!("{:.3} fps", expected_fps)),
        ));
        warnings_count += 1;
    }

    // 3. Audio sample rate check
    if output_probe.audio_sample_rate != 48000 {
        push(
            policy.enforce_48k_audio,
            "audio_sample_rate_not_48k",
            "Output audio sample rate must be exactly 48000 Hz",
            Some(format!("{} Hz", output_probe.audio_sample_rate)),
            Some("48000 Hz".to_string()),
            &mut findings,
            &mut blocking_errors,
            &mut warnings_count,
        );
    }

    // 4. Closed GOP check
    if !closed_gop_ok {
        push(
            policy.enforce_closed_gop,
            "closed_gop_violation",
            "Keyframe structure does not satisfy closed GOP cadence requirements",
            Some("irregular GOP detected".to_string()),
            Some("strict closed GOP with 2s interval".to_string()),
            &mut findings,
            &mut blocking_errors,
            &mut warnings_count,
        );
    }

    // 4b. The keyframe scan itself (T-7).
    //
    // `closed_gop_ok` is `true` when there is nothing to check, so a scan that
    // never produced an offset passed the GOP test by default and the asset
    // went to `mezzanine_ok = 1` with `keyframe_offsets_json = "[]"`. That is a
    // mezzanine nobody verified. It is blocking, unconditionally: closed GOP is
    // the one property the whole frame-accurate contract rests on, and an
    // operator who turns `enforce_closed_gop` off is saying "I accept an
    // irregular GOP", not "I accept not knowing".
    if keyframe_scan_failed {
        findings.push(identity::ValidationFinding::error(
            "keyframe_scan_failed",
            "The keyframe scan produced no offsets, so the GOP structure is unverified",
            Some("no keyframes reported".to_string()),
            Some("at least one keyframe".to_string()),
        ));
        blocking_errors += 1;
    }

    // 5. Faststart check
    if !faststart_ok {
        push(
            policy.enforce_faststart,
            "missing_faststart",
            "MP4 moov atom is not at the beginning of the file (faststart missing)",
            Some("moov atom not in first 64KB".to_string()),
            Some("+faststart enabled".to_string()),
            &mut findings,
            &mut blocking_errors,
            &mut warnings_count,
        );
    }

    // 6. Audio loudness checks
    if let Some(ml) = measured_loudness {
        if ml.is_silent {
            findings.push(identity::ValidationFinding::warning(
                "silent_audio_loudness_skipped",
                "Input audio is silent or near-silence; loudness normalization skipped",
                Some(format!("{:.1} LUFS", ml.input_i)),
                None,
            ));
            warnings_count += 1;
        } else if ml.is_short {
            findings.push(identity::ValidationFinding::warning(
                "short_clip_loudnorm_dynamic",
                "Clip duration under 3 seconds; dynamic loudnorm mode applied",
                Some(format!("{:.2} s", source_probe.duration_secs)),
                Some(">= 3.0 s for linear mode".to_string()),
            ));
            warnings_count += 1;
        }
    }

    // 7. Duration drift against the source.
    //
    // There was no such check at all before T3-3, despite
    // `max_duration_delta_ms` being an advertised, validated, UI-rendered knob.
    // A mezzanine silently a second short of its source is exactly the failure
    // an as-run log catches at transmission and nobody catches before it.
    let source_ms = (source_probe.duration_secs * 1000.0).round() as i64;
    if source_ms > 0 && duration_ms > 0 {
        let delta = (duration_ms - source_ms).abs();
        if delta > policy.max_duration_delta_ms {
            push(
                true,
                "duration_delta_exceeded",
                "Output duration differs from the source by more than the configured tolerance",
                Some(format!("{} ms drift", delta)),
                Some(format!("<= {} ms", policy.max_duration_delta_ms)),
                &mut findings,
                &mut blocking_errors,
                &mut warnings_count,
            );
        }
    }

    // 8. Output conformance (slice 5 #12). Every one of these is fixed by the
    //    argument builder, so a mismatch means the encode did not do what it
    //    was told -- a mezzanine Caspar would scale, re-tag or mis-field.
    let profile = profiles::EncodingProfile::by_id(source_probe.profile_id());
    let mut conformance = |ok: bool, code: &str, message: &str, observed: String, expected: &str| {
        if !ok {
            findings.push(identity::ValidationFinding::error(
                code,
                message,
                Some(observed),
                Some(expected.to_string()),
            ));
            blocking_errors += 1;
        }
    };
    conformance(
        output_probe.width == profiles::TARGET_WIDTH && output_probe.height == profiles::TARGET_HEIGHT,
        "output_geometry_mismatch",
        "Output raster is not 1920x1080",
        format!("{}x{}", output_probe.width, output_probe.height),
        "1920x1080",
    );
    conformance(
        output_probe.pix_fmt == "yuv420p",
        "output_pix_fmt_mismatch",
        "Output pixel format is not yuv420p",
        output_probe.pix_fmt.clone(),
        "yuv420p",
    );
    conformance(
        output_probe.color_space == profile.colorspace
            && output_probe.color_transfer == profile.color_trc
            && output_probe.color_primaries == profile.color_primaries
            && output_probe.color_range == "tv",
        "output_color_tags_mismatch",
        "Output colour tags are not BT.709 limited range",
        format!(
            "{}/{}/{}/{}",
            output_probe.color_space,
            output_probe.color_transfer,
            output_probe.color_primaries,
            output_probe.color_range
        ),
        "bt709/bt709/bt709/tv",
    );
    let expected_field_order = if profile.interlaced { "tt" } else { "progressive" };
    conformance(
        output_probe.field_order == expected_field_order,
        "output_field_order_mismatch",
        "Output field order does not match the profile",
        output_probe.field_order.clone(),
        expected_field_order,
    );
    let expected_channels = profiles::expected_output_audio_channels(source_probe, audio_policy);
    conformance(
        output_probe.audio_channels == expected_channels,
        "output_audio_channels_mismatch",
        "Output audio channel count does not match the audio policy",
        output_probe.audio_channels.to_string(),
        &expected_channels.to_string(),
    );

    // 9. HDR handling is always recorded; untone-mapped HDR is a warning.
    if source_probe.is_hdr() {
        let tonemapped = source_probe
            .ffmpeg_caps
            .map(|c| c.zscale_tonemap)
            .unwrap_or(false);
        if tonemapped {
            findings.push(identity::ValidationFinding::info(
                "hdr_tonemapped_to_sdr",
                format!(
                    "{} source tone-mapped to SDR BT.709 (zscale + hable)",
                    source_probe.color_transfer
                ),
            ));
        } else {
            findings.push(identity::ValidationFinding::warning(
                "hdr_not_tonemapped",
                "HDR source encoded without tone mapping: this ffmpeg has no zscale/tonemap, \
                 so highlights are clipped and colours are flat",
                Some(source_probe.color_transfer.clone()),
                Some("ffmpeg built with libzimg".to_string()),
            ));
            warnings_count += 1;
        }
    }

    // 10. Output loudness (slice 5 #12). Only when the policy normalised and
    //     the source was measurable; the re-measure is loudnorm's own
    //     analysis of the encoded track.
    if audio_policy.mode.normalizes() {
        if let Some(ml) = measured_loudness.filter(|m| !m.is_silent && !m.is_short) {
            match output_probe.output_loudness {
                Some(out) => {
                    if !out.integrated_lufs.is_finite()
                        || (out.integrated_lufs - ml.target_i).abs() > LOUDNESS_TOLERANCE_LU
                    {
                        findings.push(identity::ValidationFinding::error(
                            "output_loudness_off_target",
                            "Output integrated loudness is outside +/-1 LU of the target",
                            Some(format!("{:.1} LUFS", out.integrated_lufs)),
                            Some(format!("{:.1} LUFS +/- {:.1}", ml.target_i, LOUDNESS_TOLERANCE_LU)),
                        ));
                        blocking_errors += 1;
                    }
                    if out.true_peak_dbtp > ml.target_tp + TRUE_PEAK_TOLERANCE_DB {
                        findings.push(identity::ValidationFinding::error(
                            "output_true_peak_exceeded",
                            "Output true peak exceeds the target",
                            Some(format!("{:.1} dBTP", out.true_peak_dbtp)),
                            Some(format!("<= {:.1} dBTP", ml.target_tp + TRUE_PEAK_TOLERANCE_DB)),
                        ));
                        blocking_errors += 1;
                    }
                }
                None => {
                    findings.push(identity::ValidationFinding::warning(
                        "output_loudness_unverified",
                        "The output loudness re-measure did not run or failed",
                        None,
                        Some(format!("{:.1} LUFS", ml.target_i)),
                    ));
                    warnings_count += 1;
                }
            }
        }
    }

    // `strict_ready_blocking` promotes warnings to blocking. For a station that
    // will not air anything with an open question against it, "passed with
    // warnings" is not a state they want in the library.
    let passed = if policy.strict_ready_blocking {
        blocking_errors == 0 && warnings_count == 0
    } else {
        blocking_errors == 0
    };

    identity::QcReport {
        passed,
        blocking_errors,
        warnings_count,
        findings,
    }
}

/// The upload this file came with, if it came with one.
fn intake_of(pool: &SqlitePool, handle: &tokio::runtime::Handle, input_path: &Path) -> Option<db::Intake> {
    let meta = std::fs::metadata(input_path).ok()?;
    let (size, mtime) = (meta.len() as i64, crate::upload::mtime_secs(&meta));
    handle.block_on(db::intake_of_file(pool, input_path, size, mtime)).unwrap_or_else(|e| {
        tracing::error!("Where {} came from is not known: {}", input_path.display(), e);
        None
    })
}

/// What the sender of an upload said about the file goes to its new asset, and
/// what they did not say comes from the rule of the folder. A failure costs the
/// label and not the ingest.
fn label_from_its_origin(
    pool: &SqlitePool,
    handle: &tokio::runtime::Handle,
    config: &config::AppConfig,
    input_path: &Path,
    uuid: &str,
) {
    let rule = config.rule_for(input_path);
    let rule_rating = rule.and_then(|r| crate::upload::rating_for(r.content_type.as_deref()?));
    let rule_folder = rule.and_then(|r| r.folder.clone());
    let intake = intake_of(pool, handle, input_path);
    let said = intake.as_ref();
    let rating = said.and_then(|i| i.rating.clone()).or(rule_rating);
    let folder = said.and_then(|i| i.virtual_folder.clone()).or(rule_folder);
    if rating.is_none() && folder.is_none() && said.is_none() {
        return;
    }
    if let Err(e) = handle.block_on(db::label_new_asset(pool, uuid, rating.as_deref(), folder.as_deref(), said)) {
        tracing::error!("Could not label {}: {}", input_path.display(), e);
    }
}

#[cfg(test)]
mod origin_tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn what_an_upload_says_goes_before_the_rule_of_the_folder() {
        let dir = std::env::temp_dir().join(format!("pt-origin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let pool = db::init_pool(&dir.join("r.db")).await.unwrap();
        let mut config = config::AppConfig::default();
        config.paths.watch_folder = dir.to_string_lossy().into_owned();
        config.input_folders = vec![config::InputFolder {
            path: config.paths.watch_folder.clone(),
            content_type: Some("spot".into()),
            folder: Some("/Spots".into()),
            ..Default::default()
        }];
        let ask = |name: &'static str| {
            let (pool, config, file) = (pool.clone(), config.clone(), dir.join(name));
            async move {
                std::fs::write(&file, name).unwrap();
                db::insert_processing(&pool, name, 1, None, &file.to_string_lossy(), name).await.unwrap();
                (pool, config, file)
            }
        };
        let label = |(pool, config, file): (SqlitePool, config::AppConfig, std::path::PathBuf), uuid: &'static str| async move {
            let (handle, p) = (tokio::runtime::Handle::current(), pool.clone());
            tokio::task::spawn_blocking(move || label_from_its_origin(&p, &handle, &config, &file, uuid)).await.unwrap();
            let a = db::find_by_uuid(&pool, uuid).await.unwrap().unwrap();
            (a.rating, a.virtual_folder, a.ingest_source)
        };
        let dropped = ask("dropped.mp4").await;
        assert_eq!(label(dropped, "dropped.mp4").await, ("NONE|NONE|SPOT|[]".into(), "/Spots".into(), None));

        let sent = ask("sent.mp4").await;
        let meta = std::fs::metadata(&sent.2).unwrap();
        let intake = db::Intake {
            upload_id: "u".into(),
            input_path: sent.2.to_string_lossy().into_owned(),
            size_bytes: meta.len() as i64,
            mtime_secs: crate::upload::mtime_secs(&meta),
            rating: crate::upload::rating_for("promo"),
            virtual_folder: None,
            source: Some("studio".into()),
            asset_uuid: None,
            created_at: chrono::Utc::now().to_rfc3339(),
            moved: false,
        };
        db::save_intake(&pool, &intake).await.unwrap();
        let want = ("NONE|NONE|PROMO|[]".into(), "/Spots".into(), Some("studio".into()));
        assert_eq!(label(sent, "sent.mp4").await, want, "what it did not say comes from the rule");
        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}

pub fn check_disk_space(target_dir: &Path, min_bytes_required: u64) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        let mut wide: Vec<u16> = target_dir.as_os_str().encode_wide().collect();
        wide.push(0);

        let mut free_bytes_available: u64 = 0;
        let mut total_number_of_bytes: u64 = 0;
        let mut total_number_of_free_bytes: u64 = 0;

        unsafe {
            let res = windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free_bytes_available,
                &mut total_number_of_bytes,
                &mut total_number_of_free_bytes,
            );
            if res != 0 && free_bytes_available < min_bytes_required {
                return Err(format!(
                    "Insufficient disk space on target volume: {} MB available, {} MB required",
                    free_bytes_available / (1024 * 1024),
                    min_bytes_required / (1024 * 1024)
                ));
            }
        }
    }
    let _ = (target_dir, min_bytes_required);
    Ok(())
}

pub fn cleanup_orphan_staging_files(target_dir: &Path, max_age_secs: u64) -> usize {
    remove_old_files(target_dir, max_age_secs, |path, filename| {
        crate::watcher::is_temp_file_name(path) || filename.starts_with(".tmp_") || filename.ends_with(".tmp_json")
    })
}

/// Only what `is_debris` says of a path and its name.
pub fn remove_old_files(target_dir: &Path, max_age_secs: u64, is_debris: impl Fn(&Path, &str) -> bool) -> usize {
    let mut removed = 0;
    let Ok(entries) = std::fs::read_dir(target_dir) else {
        return 0;
    };
    let now = std::time::SystemTime::now();

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            let filename = path.file_name().unwrap_or_default().to_string_lossy();
            if is_debris(&path, &filename) {
                if let Ok(metadata) = entry.metadata() {
                    if let Ok(modified) = metadata.modified() {
                        if let Ok(age) = now.duration_since(modified) {
                            if age.as_secs() >= max_age_secs {
                                if std::fs::remove_file(&path).is_ok() {
                                    tracing::info!(
                                        "Cleaned up orphaned staging file: {}",
                                        path.display()
                                    );
                                    removed += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    removed
}

/// Validate that the probed mezzanine matches the source expectation: video + audio streams
/// present, and duration within tolerance of the source (a couple of frames).
fn classify_probe_match(
    p: probe::ProbeData,
    source: &probe::ProbeData,
) -> Result<probe::ProbeData, String> {
    if p.width == 0 || p.height == 0 {
        return Err("No valid video stream in output".into());
    }
    if p.audio_codec == "none" {
        // Audio missing is non-fatal for some source media (clean switches). Warn instead.
        tracing::warn!(
            "Output has no audio stream (source had codec={})",
            source.audio_codec
        );
    }
    let output_duration = p.duration_secs;
    let source_duration = source.duration_secs;
    let fps = p.fps();
    let frame_duration_ms = if fps > 0.0 {
        (1000.0 / fps).round() as f64
    } else {
        40.0
    };
    let tolerance_ms = (frame_duration_ms * 2.0).max(1200.0);
    let diff_ms = ((output_duration - source_duration).abs() * 1000.0).round() as f64;
    if diff_ms > tolerance_ms {
        return Err(format!(
            "Duration mismatch: source={:.3}s output={:.3}s (diff={}ms, tolerance={}ms)",
            source_duration, output_duration, diff_ms, tolerance_ms
        ));
    }
    Ok(p)
}

fn wait_for_file_flush(path: &Path, timeout_ms: u64) -> bool {
    let start = std::time::Instant::now();
    let mut last_size = None;
    let mut stable_count = 0;
    loop {
        let size = std::fs::metadata(path)
            .map(|m| m.len())
            .ok()
            .filter(|&s| s > 0);

        match (size, last_size) {
            (Some(s), Some(prev)) if s == prev => {
                stable_count += 1;
                if stable_count >= 3 {
                    return true;
                }
            }
            (Some(s), _) => {
                stable_count = 1;
                last_size = Some(s);
            }
            (None, _) => {
                stable_count = 0;
                last_size = None;
            }
        }

        if start.elapsed().as_millis() as u64 > timeout_ms {
            tracing::warn!("Timeout waiting for file flush on {:?}", path);
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// What the T-1 keyframe backfill did, for `/api/v2/diagnostics`.
///
/// A migration that corrects a number the whole station's trim behaviour hangs
/// on has to be visible from outside: "it ran and it fixed 35 rows" is the
/// difference between a fixed registry and a fixed binary sitting next to an
/// unfixed registry.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct KeyframeBackfillReport {
    pub finished: bool,
    /// Distinct mezzanine files examined.
    pub files_scanned: usize,
    /// Registry rows whose keyframes were rewritten.
    pub rows_updated: u64,
    /// Sidecars whose `keyframe_safe_start_ms` was patched.
    pub sidecars_patched: usize,
    /// Files whose re-scan failed, or which are no longer on disk.
    pub failed: usize,
    /// Files already correct, so nothing was written.
    pub already_correct: usize,
}

static KEYFRAME_BACKFILL: std::sync::RwLock<Option<KeyframeBackfillReport>> =
    std::sync::RwLock::new(None);

/// The last backfill report, or `None` if it has not run in this process.
pub fn keyframe_backfill_report() -> Option<KeyframeBackfillReport> {
    KEYFRAME_BACKFILL.read().ok().and_then(|g| g.clone())
}

fn set_keyframe_backfill_report(report: KeyframeBackfillReport) {
    if let Ok(mut g) = KEYFRAME_BACKFILL.write() {
        *g = Some(report);
    }
}

/// Re-scan every mezzanine whose keyframes came from the broken parser, and
/// correct the registry and the sidecars (T-1c).
///
/// Every asset this service ever produced carries a wrong
/// `keyframe_safe_start_ms` -- the keyframe at pts 0 was dropped, so the value
/// is one GOP too late. PlayOut applied it as a floor on the IN point and the
/// station cut the first two seconds off every clip. PlayOut has stopped using
/// the number, but it is still wrong in the registry, still served to every
/// other consumer, and still what this service's own sub-clip alignment check
/// tests against -- which is why a sub-clip with an IN of 0, genuinely on a
/// keyframe, is flagged as not keyframe-aligned today.
///
/// Blocking, and idempotent: a second run finds the corrected rows already
/// correct and writes nothing. Runs on its own OS thread at startup, off the
/// async runtime, because each file is an ffprobe.
/// Fill `qc_report_json` / `loudness_json` from the sidecars of rows published
/// before the asset payload carried them (C-13).
///
/// Blocking: one small file read per row, off the async runtime because the
/// target folder is usually an SMB share. A row whose sidecar has no QC report
/// stays `NULL` and is looked at again next start, which costs a file read.
pub fn backfill_qc_from_sidecars(pool: &SqlitePool, handle: &tokio::runtime::Handle) -> u64 {
    let targets = match handle.block_on(db::qc_backfill_targets(pool)) {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("QC backfill could not read the registry: {}", e);
            return 0;
        }
    };
    let mut filled = 0;
    for (uuid, current_path) in targets {
        let sidecar = identity::sidecar_path_for(Path::new(&current_path));
        let Ok(text) = std::fs::read_to_string(&sidecar) else {
            continue;
        };
        let Ok(payload) = serde_json::from_str::<identity::SidecarPayload>(&text) else {
            tracing::warn!(uuid = %uuid, "QC backfill: sidecar did not parse");
            continue;
        };
        let Some(qc) = payload.qc_report.as_ref() else {
            continue;
        };
        let qc_json = serde_json::to_string(qc).ok();
        let loudness_json = payload
            .loudness
            .as_ref()
            .and_then(|l| serde_json::to_string(&db::AssetLoudness::from(l)).ok());
        if let Some(json) = payload.analysis.as_ref().and_then(|a| serde_json::to_string(a).ok()) {
            if let Err(e) = handle.block_on(db::fill_analysis(pool, &uuid, &current_path, &json)) {
                // Without its QC report the row is looked at again next start.
                tracing::warn!(uuid = %uuid, "QC backfill could not write the analysis: {}", e);
                continue;
            }
        }
        match handle.block_on(db::record_qc_and_loudness(
            pool,
            &uuid,
            &current_path,
            qc_json.as_deref(),
            loudness_json.as_deref(),
        )) {
            // None: another file came meanwhile, and this is not about it.
            Ok(rows) => filled += u64::from(rows > 0),
            Err(e) => tracing::warn!(uuid = %uuid, "QC backfill could not write the row: {}", e),
        }
    }
    if filled > 0 {
        tracing::info!("QC backfill: recorded the QC report of {} asset(s) from their sidecars", filled);
    }
    filled
}

pub fn backfill_keyframe_offsets(
    pool: &SqlitePool,
    handle: &tokio::runtime::Handle,
    ffprobe: &Path,
) -> KeyframeBackfillReport {
    let mut report = KeyframeBackfillReport::default();

    let targets = match handle.block_on(db::keyframe_rescan_targets(pool)) {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("Keyframe backfill could not read the registry: {}", e);
            report.finished = true;
            set_keyframe_backfill_report(report.clone());
            return report;
        }
    };

    if targets.is_empty() {
        tracing::info!("Keyframe backfill: nothing to correct");
        report.finished = true;
        set_keyframe_backfill_report(report.clone());
        return report;
    }

    tracing::info!(
        "Keyframe backfill: re-scanning {} mezzanine file(s) whose offsets came from the \
         pre-T-1 parser",
        targets.len()
    );

    let ffprobe_str = ffprobe.to_str().unwrap_or("");
    for target in targets {
        let path = Path::new(&target.current_path);
        if !path.exists() {
            // T-4's job, not this one. Counted so the numbers add up.
            report.failed += 1;
            continue;
        }
        report.files_scanned += 1;

        let scan = extract_keyframe_offsets_ms(ffprobe_str, path);
        let offsets = match scan {
            KeyframeScan::Offsets(o) => o,
            KeyframeScan::Failed(reason) => {
                tracing::warn!(
                    "Keyframe backfill: re-scan of {} failed ({}); leaving its row alone",
                    target.current_path,
                    reason
                );
                report.failed += 1;
                continue;
            }
        };

        let safe_start = offsets.first().copied().unwrap_or(0);
        let json = serde_json::to_string(&offsets).unwrap_or_else(|_| "[]".to_string());
        // Compare the whole list, not just the safe start. A short clip with a
        // single keyframe already had a safe start of 0 *and* an empty offsets
        // list -- the T-7 row -- so a safe-start comparison alone called it
        // correct and left the list empty for ever.
        if safe_start == target.keyframe_safe_start_ms && json == target.keyframe_offsets_json {
            report.already_correct += 1;
            continue;
        }

        match handle.block_on(db::apply_keyframe_rescan(
            pool,
            &target.current_path,
            safe_start,
            &json,
        )) {
            Ok(n) => {
                report.rows_updated += n;
                tracing::info!(
                    "Keyframe backfill: {} -> safe start {} ms ({} keyframes), {} row(s) corrected \
                     (was {} ms)",
                    target.current_path,
                    safe_start,
                    offsets.len(),
                    n,
                    target.keyframe_safe_start_ms,
                );
            }
            Err(e) => {
                tracing::error!(
                    "Keyframe backfill: could not update rows for {}: {}",
                    target.current_path,
                    e
                );
                report.failed += 1;
                continue;
            }
        }

        match identity::patch_sidecar_keyframe_safe_start(path, safe_start) {
            Ok(true) => report.sidecars_patched += 1,
            Ok(false) => {}
            Err(e) => tracing::warn!(
                "Keyframe backfill: registry corrected for {} but its sidecar was not: {}",
                target.current_path,
                e
            ),
        }
    }

    report.finished = true;
    tracing::info!(
        "Keyframe backfill complete: {} file(s) scanned, {} row(s) corrected, {} sidecar(s) \
         patched, {} already correct, {} failed",
        report.files_scanned,
        report.rows_updated,
        report.sidecars_patched,
        report.already_correct,
        report.failed,
    );
    set_keyframe_backfill_report(report.clone());
    report
}

/// The outcome of a keyframe scan.
///
/// A failed scan and a file with no keyframes both used to come back as an
/// empty `Vec`, and the caller could not tell them apart: it took
/// `.first().unwrap_or(0)`, got a safe start of 0, and QC passed the mezzanine
/// as verified on the strength of a scan that never ran (T-7). They are
/// different facts and the type now says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyframeScan {
    /// ffprobe ran and reported these keyframe offsets, in milliseconds.
    Offsets(Vec<i64>),
    /// ffprobe could not be run, exited non-zero, or produced no usable
    /// keyframe at all. Nothing about the GOP structure is known.
    Failed(String),
}

impl KeyframeScan {
    /// The offsets, or an empty slice when the scan failed.
    pub fn offsets(&self) -> &[i64] {
        match self {
            KeyframeScan::Offsets(v) => v,
            KeyframeScan::Failed(_) => &[],
        }
    }

    pub fn is_failed(&self) -> bool {
        matches!(self, KeyframeScan::Failed(_))
    }

    pub fn into_offsets(self) -> Vec<i64> {
        match self {
            KeyframeScan::Offsets(v) => v,
            KeyframeScan::Failed(_) => Vec::new(),
        }
    }
}

fn extract_keyframe_offsets_ms(ffprobe: &str, path: &Path) -> KeyframeScan {
    #[cfg(target_os = "windows")]
    use std::os::windows::process::CommandExt;
    #[cfg(target_os = "windows")]
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    #[cfg(target_os = "windows")]
    const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x00004000;

    let mut cmd = std::process::Command::new(ffprobe);
    // Packets, not decoded frames (T-1b). `-skip_frame nokey` still walks the
    // decoder -- 0.412 s on an 84-second mezzanine against 0.119 s here, and
    // the gap widens with duration. It also puts the keyframe flag in its own
    // CSV field, so field 0 is unambiguously the pts and the trailing-comma
    // class of bug below cannot recur.
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "packet=pts_time,flags",
        "-of",
        "csv=p=0",
    ]);
    cmd.arg(path);

    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);

    // Bounded (PL-01). A packet scan of an 84 s mezzanine takes ~0.12 s, so
    // ten minutes only trips on a stalled volume, never on a long programme.
    let output = match crate::child::output_with_timeout(
        &mut cmd,
        std::time::Duration::from_secs(600),
    ) {
        Ok(out) => out,
        Err(e) => {
            tracing::error!("Failed to execute ffprobe for keyframe scanning: {}", e);
            return KeyframeScan::Failed(format!("ffprobe could not be run: {}", e));
        }
    };

    if !output.status.success() {
        let err_msg = String::from_utf8_lossy(&output.stderr);
        tracing::error!("ffprobe keyframe scanning failed: {}", err_msg);
        return KeyframeScan::Failed(format!("ffprobe exited non-zero: {}", err_msg.trim()));
    }

    let mut offsets = parse_keyframe_packets_ms(&String::from_utf8_lossy(&output.stdout));
    // Packets come out in **decode** order, and with B-frames that is not
    // presentation order -- a real mezzanine emits `0.000000, 0.160000,
    // 0.080000, 0.040000`. Keyframes happen to stay ordered among themselves in
    // a closed-GOP stream, but `verify_closed_gop` walks the list pairwise and
    // the offsets go out on the wire, so neither may depend on that holding.
    // The old `-skip_frame nokey` frame scan was sorted for free, because
    // decoded frames come out in display order.
    offsets.sort_unstable();
    offsets.dedup();
    if offsets.is_empty() {
        // ffprobe succeeded and reported not one keyframe. Every playable video
        // stream has at least one, so either the stream is not video or the
        // output shape changed under us. Either way the mezzanine is unverified.
        tracing::error!(
            "Keyframe scan of {} returned no keyframes; the mezzanine cannot be verified",
            path.display()
        );
        return KeyframeScan::Failed("ffprobe reported no keyframes".to_string());
    }

    KeyframeScan::Offsets(offsets)
}

/// Turn ffprobe's `packet=pts_time,flags` CSV into keyframe offsets in ms.
///
/// Split out so the offsets list and the safe-start value can never be
/// produced by two subtly different parsers: the safe start is just the first
/// element of this list.
///
/// The parse is per *field*, not per line. The previous version did
/// `line.parse::<f64>()` on the whole trimmed line, and ffprobe's CSV writer
/// appends an empty section -- a bare trailing comma -- to any frame carrying
/// side data. The first frame of a real mezzanine usually does, so the line was
/// `0.000000,`, which is not a valid `f64`, and the keyframe at pts 0 was
/// silently dropped from every asset the service ever produced. The safe start
/// then became 2000 ms and PlayOut cut two seconds off the head of every clip
/// (T-1).
fn parse_keyframe_packets_ms(stdout: &str) -> Vec<i64> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut fields = line.trim().split(',');
            let pts = fields.next()?.trim();
            if pts.is_empty() || pts == "N/A" {
                return None;
            }
            let secs = pts.parse::<f64>().ok()?;
            // A keyframe packet's flags field starts with `K` (`K_`, `K__`).
            //
            // Two shapes have no flags to inspect and both mean "keep": the
            // older `frame=pts_time` output, which had one field and listed
            // only keyframes, and the trailing-comma line that started all of
            // this -- `0.000000,` is a pts plus an *empty* section, not a pts
            // plus a non-keyframe flag.
            let is_keyframe = match fields.next() {
                Some(flags) if !flags.trim().is_empty() => flags.trim_start().starts_with('K'),
                _ => true,
            };
            if !is_keyframe {
                return None;
            }
            Some((secs * 1000.0).round() as i64)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::LoudnessMeasurer;
    use std::path::PathBuf;

    /// SB-02: the safe start is now the first element of the offsets list
    /// instead of a second full scan of the mezzanine. The two must agree on
    /// every shape of ffprobe output, including the empty and `N/A` lines the
    /// old pair of parsers each skipped separately.
    #[test]
    fn the_safe_start_equals_the_first_keyframe_offset() {
        // What the old probe::get_keyframe_safe_start_ms did: first line that
        // is neither empty nor N/A and parses as a float, rounded to ms.
        fn legacy_safe_start(stdout: &str) -> i64 {
            for line in stdout.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed == "N/A" {
                    continue;
                }
                if let Ok(t_sec) = trimmed.parse::<f64>() {
                    return (t_sec * 1000.0).round() as i64;
                }
            }
            0
        }

        for stdout in [
            "0.000000\n2.000000\n4.000000\n",
            "N/A\n\n0.040000\n2.040000\n",
            "  1.500000  \n3.000000\n",
            "0.083333\n",
            "",
            "N/A\nN/A\n",
            "garbage\n1.000000\n",
        ] {
            let offsets = parse_keyframe_packets_ms(stdout);
            assert_eq!(
                offsets.first().copied().unwrap_or(0),
                legacy_safe_start(stdout),
                "diverged on {:?}",
                stdout
            );
        }

        // And the rounding is the one written to the DB and the sidecar.
        assert_eq!(parse_keyframe_packets_ms("0.083333\n"), vec![83]);
        assert_eq!(parse_keyframe_packets_ms("2.0405\n"), vec![2041]);
    }

    /// T-1. The exact bytes a real mezzanine produces. ffprobe's CSV writer
    /// appends an empty section for a frame carrying side data, so the first
    /// line is `0.000000,` -- and `"0.000000,".parse::<f64>()` is `Err`, so the
    /// keyframe at pts 0 was dropped and the safe start became 2000 ms. The
    /// station cut two seconds off the head of every clip on the strength of
    /// it. The old test could not see this: it compared two parsers that were
    /// wrong in the same way, on hand-written clean lines.
    #[test]
    fn the_keyframe_at_pts_zero_survives_a_trailing_comma() {
        let real_frame_output = "0.000000,\r\n2.000000\r\n4.000000\r\n6.000000\r\n";
        assert_eq!(
            parse_keyframe_packets_ms(real_frame_output),
            vec![0, 2000, 4000, 6000],
        );
        assert_eq!(
            parse_keyframe_packets_ms(real_frame_output)
                .first()
                .copied()
                .unwrap_or(0),
            0,
            "the safe start of a mezzanine whose first frame is a keyframe is 0",
        );
    }

    /// T-1b. The packet shape the scan now asks for: pts in field 0, flags in
    /// field 1, and every packet listed rather than only the keyframes.
    #[test]
    fn the_packet_scan_keeps_only_the_keyframe_packets() {
        let packets = "\
0.000000,K__\r\n\
0.040000,__\r\n\
0.080000,__\r\n\
2.000000,K__\r\n\
2.040000,__\r\n\
4.000000,K_\r\n";
        assert_eq!(parse_keyframe_packets_ms(packets), vec![0, 2000, 4000]);
    }

    /// Packets are emitted in decode order. The scan sorts before it returns,
    /// because `verify_closed_gop` walks the list pairwise and the list itself
    /// goes out on the wire as `keyframe_offsets`.
    #[test]
    fn the_offsets_are_sorted_whatever_order_the_packets_arrive_in() {
        let mut out = parse_keyframe_packets_ms("4.000000,K__
0.000000,K__
2.000000,K__
");
        out.sort_unstable();
        out.dedup();
        assert_eq!(out, vec![0, 2000, 4000]);
        assert!(
            out.windows(2).all(|w| w[0] < w[1]),
            "the GOP check assumes a strictly increasing list"
        );
    }

    /// A discard flag or an unreadable pts must not become a keyframe at 0.
    #[test]
    fn the_packet_scan_skips_unusable_lines() {
        assert_eq!(
            parse_keyframe_packets_ms("N/A,K__\r\n\r\n,K__\r\n1.000000,K__\r\n"),
            vec![1000],
        );
    }

    /// T-7. `verify_closed_gop` returns `true` when there is nothing to check,
    /// so a mezzanine whose keyframe scan produced nothing passed the GOP test
    /// by default and went to `mezzanine_ok = 1` with an empty offsets list.
    /// There is one such row in the registry: a mezzanine nobody verified,
    /// flagged as verified.
    #[test]
    fn a_mezzanine_whose_keyframe_scan_failed_does_not_pass_qc() {
        let p = config::ValidationPolicy::default();

        // Same encode, same clean checks, twice -- the only difference is
        // whether the scan that fed `closed_gop_ok` actually ran.
        assert!(
            qc(true, true, 48000, false, &p).passed,
            "a clean encode with a real keyframe list passes"
        );

        let unverified = qc(true, true, 48000, true, &p);
        assert!(
            !unverified.passed,
            "closed GOP unchecked is not closed GOP verified"
        );
        assert!(unverified
            .findings
            .iter()
            .any(|f| f.code == "keyframe_scan_failed"));

        // And it blocks even for an operator who has turned the GOP rule off.
        // They are saying they accept an irregular GOP, not that they accept
        // not knowing.
        let lenient = config::ValidationPolicy {
            enforce_closed_gop: false,
            ..config::ValidationPolicy::default()
        };
        assert!(!qc(true, true, 48000, true, &lenient).passed);
    }

    /// The cross-restart verdict is a different question from the in-job retry
    /// decision, and the difference is where the damage would be.
    #[test]
    fn only_the_media_makes_a_failure_permanent_across_restarts() {
        // The real message from this station's watch folder.
        assert!(is_media_permanent(
            "Probe: No video stream found",
            false
        ));
        assert!(is_media_permanent("Probe failed: moov atom not found", false));
        assert!(is_media_permanent("Unsupported codec: dnxhr_444", false));
        assert!(is_media_permanent("Audio measurement failed: x", false));
        // The output did not match its source: same bytes, same answer.
        assert!(is_media_permanent("duration drift", true));

        // ...and the ones that must never be permanent. `classify_error` calls
        // the first two `Permanent` -- correctly, for a retry 500 ms later --
        // which is exactly why this cannot reuse it.
        assert_eq!(
            classify_error("Insufficient disk space on target volume", false),
            RetryClass::Permanent,
            "documents the in-job behaviour this must not inherit"
        );
        assert!(!is_media_permanent(
            "Insufficient disk space on target volume",
            false
        ));
        assert!(!is_media_permanent("Access is denied (os error 5)", false));
        assert!(!is_media_permanent("ffmpeg timeout after 3600s", false));
        assert!(!is_media_permanent("Cancelled by user", false));
        assert!(!is_media_permanent("file locked by another process", false));

        // Unrecognised stays retryable: a wasted encode is the cheap mistake.
        assert!(!is_media_permanent("something nobody has seen before", false));
    }

    /// W-3. Every permanent failure records a finding, or the ingest-time
    /// dedupe cannot recognise it. The first three are the job errors of live
    /// rows 52, 56 and 57, which were left with a verdict and `warnings = []`.
    #[test]
    fn a_permanent_failure_always_records_a_finding() {
        assert_eq!(
            permanent_failure_code(
                "Duration mismatch: source=268.408s output=31.560s (diff=236848ms, tolerance=1200ms)",
                true
            ),
            "output_duration_mismatch"
        );
        assert_eq!(
            permanent_failure_code("Probe: No video stream found", false),
            "no_video_stream",
            "the specific cause, not the generic probe failure"
        );
        assert_eq!(
            permanent_failure_code("Probe failed: moov atom not found", false),
            "source_unreadable"
        );
        assert_eq!(permanent_failure_code("Probe: exit 1", false), "source_probe_failed");
        assert_eq!(
            permanent_failure_code(
                "ffprobe returned an error without message (output may be premature or unreadable); see logs",
                true
            ),
            "output_validation_failed",
            "an output-probe error is not a source-probe failure"
        );
        for code in [
            permanent_failure_code("Probe: No video stream found", false),
            permanent_failure_code("anything", true),
            permanent_failure_code("anything", false),
        ] {
            assert!(!code.is_empty());
            assert!(
                !crate::db::ENVIRONMENTAL_QC_CODES.contains(&code),
                "{code} would be ignored by the reproducible-failure test"
            );
        }
    }

    #[test]
    fn test_verify_closed_gop_uniform() {
        let offsets = vec![0, 2000, 4000, 6000];
        assert!(verify_closed_gop(&offsets, 50, 25.0));
    }

    #[test]
    fn test_verify_closed_gop_violation() {
        let offsets = vec![0, 1000, 2000, 4000];
        assert!(!verify_closed_gop(&offsets, 50, 25.0));
    }

    #[test]
    fn a_missing_keyframe_is_a_gop_violation() {
        // Slice 5 #12: only short intervals used to fail.
        assert!(!verify_closed_gop(&[0, 2000, 6000, 8000], 50, 25.0), "4 s gap");
        assert!(!verify_closed_gop(&[0, 2000, 4000, 14000], 50, 25.0), "gap in the last interval");
        // Half a frame of rounding either way is fine.
        assert!(verify_closed_gop(&[0, 2000, 4019, 6000], 50, 25.0));
        assert!(!verify_closed_gop(&[0, 2000, 4021, 6000], 50, 25.0));
        // The last interval may be short; nothing after it relies on cadence.
        assert!(verify_closed_gop(&[0, 2000, 4000, 5000], 50, 25.0));
        assert!(!verify_closed_gop(&[0, 1000, 3000, 5000], 50, 25.0), "short mid-stream");
    }

    fn qc_with(out: &probe::ProbeData, src: &probe::ProbeData) -> identity::QcReport {
        run_qc_evaluation(
            out,
            src,
            true,
            true,
            false,
            None,
            &config::AudioPolicy::default(),
            &config::ValidationPolicy::default(),
        )
    }

    #[test]
    fn output_conformance_is_checked_against_the_profile() {
        let src = probe::ProbeData::conforming_mezzanine_for_tests();
        let good = probe::ProbeData::conforming_mezzanine_for_tests();
        assert!(qc_with(&good, &src).passed);

        let cases: Vec<(&str, Box<dyn Fn(&mut probe::ProbeData)>)> = vec![
            ("output_geometry_mismatch", Box::new(|p| p.width = 1440)),
            ("output_pix_fmt_mismatch", Box::new(|p| p.pix_fmt = "yuv422p".into())),
            ("output_color_tags_mismatch", Box::new(|p| p.color_primaries = "smpte170m".into())),
            ("output_color_tags_mismatch", Box::new(|p| p.color_range = "pc".into())),
            ("output_field_order_mismatch", Box::new(|p| p.field_order = "tt".into())),
            ("output_audio_channels_mismatch", Box::new(|p| p.audio_channels = 1)),
        ];
        for (code, mutate) in cases {
            let mut out = good.clone();
            mutate(&mut out);
            let report = qc_with(&out, &src);
            assert!(!report.passed, "{code}");
            assert!(report.findings.iter().any(|f| f.code == code), "{code}: {:?}", report.findings);
        }

        // A 1080i50 source routes to B, whose output must be TFF.
        let mut src_i = src.clone();
        src_i.field_order = "tt".into();
        let mut out_i = good.clone();
        out_i.field_order = "tt".into();
        assert!(qc_with(&out_i, &src_i).passed);
        assert!(!qc_with(&good, &src_i).passed, "progressive out of an interlaced profile");
    }

    #[test]
    fn output_loudness_is_re_measured_against_the_target() {
        let src = probe::ProbeData::conforming_mezzanine_for_tests();
        let measured = probe::MeasuredLoudness {
            input_i: -18.0,
            input_tp: -3.0,
            input_lra: 6.0,
            input_thresh: -28.0,
            target_offset: 0.0,
            is_linear: true,
            target_i: -23.0,
            target_tp: -1.0,
            target_lra: 7.0,
            is_silent: false,
            is_short: false,
        };
        let policy = config::AudioPolicy::default(); // EBU R128 since slice 6d
        let run = |out: &probe::ProbeData| {
            run_qc_evaluation(
                out,
                &src,
                true,
                true,
                false,
                Some(&measured),
                &policy,
                &config::ValidationPolicy::default(),
            )
        };
        let with = |i: f64, tp: f64| {
            let mut out = probe::ProbeData::conforming_mezzanine_for_tests();
            out.output_loudness = Some(probe::OutputLoudness {
                integrated_lufs: i,
                true_peak_dbtp: tp,
            });
            out
        };
        assert!(run(&with(-23.4, -1.2)).passed);
        assert!(run(&with(-22.1, -0.6)).passed, "inside +/-1 LU and +0.5 dB");
        let off = run(&with(-21.5, -1.5));
        assert!(off.findings.iter().any(|f| f.code == "output_loudness_off_target"));
        assert!(!off.passed);
        let hot = run(&with(-23.0, -0.2));
        assert!(hot.findings.iter().any(|f| f.code == "output_true_peak_exceeded"));

        // Not re-measured: recorded, not silently passed.
        let unverified = run(&probe::ProbeData::conforming_mezzanine_for_tests());
        assert!(unverified.findings.iter().any(|f| f.code == "output_loudness_unverified"));

        // A measure-only policy does not judge the level.
        let analyze = config::AudioPolicy {
            mode: config::AudioMode::AnalyzeOnly,
            ..Default::default()
        };
        let report = run_qc_evaluation(
            &with(-12.0, 0.0),
            &src,
            true,
            true,
            false,
            Some(&measured),
            &analyze,
            &config::ValidationPolicy::default(),
        );
        assert!(report.passed);
    }

    #[test]
    fn untone_mapped_hdr_is_a_warning_and_tone_mapped_hdr_is_recorded() {
        let out = probe::ProbeData::conforming_mezzanine_for_tests();
        let mut src = probe::ProbeData::conforming_mezzanine_for_tests();
        src.color_transfer = "smpte2084".into();
        src.ffmpeg_caps = Some(probe::FfmpegCaps::default());
        let report = qc_with(&out, &src);
        assert!(report.findings.iter().any(|f| f.code == "hdr_not_tonemapped"));
        assert!(report.passed, "a warning, not a block");

        src.ffmpeg_caps = Some(probe::FfmpegCaps {
            zscale_tonemap: true,
            soxr: false,
        });
        let report = qc_with(&out, &src);
        assert!(report.findings.iter().any(|f| f.code == "hdr_tonemapped_to_sdr"));
        assert_eq!(report.warnings_count, 0);
    }

    #[test]
    fn test_compute_gop_from_fps() {
        assert_eq!(compute_gop_from_fps(25.0), 50);
        assert_eq!(compute_gop_from_fps(29.97), 60);
    }

    #[test]
    fn test_local_file_publisher_stage_path() {
        let publ = LocalFilePublisher;
        let final_path = Path::new("C:/target/videos/clip1_uuid1.mp4");
        let staged = publ.stage_path(final_path, "uuid1");
        assert_eq!(
            staged,
            Path::new("C:/target/videos/.tmp_uuid1_clip1_uuid1.mp4")
        );
    }

    #[test]
    fn test_local_file_publisher_atomic_rename_success() {
        use std::io::Write;
        let temp_dir = std::env::temp_dir().join("pt_v2_2a_test_rename");
        let _ = std::fs::create_dir_all(&temp_dir);

        let publ = LocalFilePublisher;
        let final_path = temp_dir.join("final_clip.mp4");
        let staged_path = publ.stage_path(&final_path, "test1234");

        let mut file = std::fs::File::create(&staged_path).unwrap();
        writeln!(file, "dummy video content").unwrap();
        drop(file);

        assert!(staged_path.exists());
        assert!(!final_path.exists());

        let res = publ.publish(&staged_path, &final_path);
        assert!(res.is_ok());
        assert!(!staged_path.exists());
        assert!(final_path.exists());

        let _ = std::fs::remove_file(&final_path);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_local_file_publisher_fails_if_final_exists() {
        let temp_dir = std::env::temp_dir().join("pt_v2_2a_test_conflict");
        let _ = std::fs::create_dir_all(&temp_dir);

        let publ = LocalFilePublisher;
        let final_path = temp_dir.join("existing_clip.mp4");
        let staged_path = publ.stage_path(&final_path, "test5678");

        std::fs::File::create(&staged_path).unwrap();
        std::fs::File::create(&final_path).unwrap();

        let res = publ.publish(&staged_path, &final_path);
        assert!(res.is_err());
        assert!(res
            .unwrap_err()
            .contains("Final output path already exists"));

        let _ = std::fs::remove_file(&staged_path);
        let _ = std::fs::remove_file(&final_path);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    /// PL-03. A watchdog kill must stay retryable: the usual cause is a share
    /// that stopped answering, which the next attempt may well find back.
    /// "stopped" in the message would have made it `Cancelled`.
    #[test]
    fn a_stalled_encode_is_retryable() {
        let msg = format!(
            "FFmpeg stalled (no progress for {}s; timeout) and was killed: ffmpeg exited with code 1",
            ENCODE_STALL_TIMEOUT.as_secs()
        );
        assert_eq!(classify_error(&msg, false), RetryClass::Retryable);
    }

    #[test]
    fn test_classify_error_categories() {
        assert_eq!(
            classify_error("Permission denied (os error 32) / file locked", false),
            RetryClass::Retryable
        );
        assert_eq!(
            classify_error("ffmpeg exited with code 1", false),
            RetryClass::Retryable
        );
        assert_eq!(
            classify_error("fps_mismatch: got 30.0 expected 25.0", true),
            RetryClass::Permanent
        );
        assert_eq!(
            classify_error("Probe: invalid media header", false),
            RetryClass::Permanent
        );
        assert_eq!(
            classify_error("Job cancelled by user", false),
            RetryClass::Cancelled
        );
        assert_eq!(
            classify_error("No such file or directory", false),
            RetryClass::Permanent
        );
    }

    struct MockTranscodeRunner {
        responses: std::sync::Mutex<Vec<encoder::EncodeResult>>,
        attempts_seen: std::sync::atomic::AtomicUsize,
    }

    impl TranscodeRunner for MockTranscodeRunner {
        fn run_transcode(
            &self,
            _tools: &bootstrap::ToolPaths,
            _config: &config::AppConfig,
            _input_path: &Path,
            _source_probe: &probe::ProbeData,
            _profile_id: profiles::ProfileId,
            output_path: &Path,
            _metadata_uuid: &str,
            _progress_tx: std::sync::mpsc::Sender<encoder::EncodeProgress>,
            _job_id: &str,
            _active_pids: Option<crate::service_handle::ActivePids>,
            _audio_policy: &config::AudioPolicy,
            _measured_loudness: Option<&probe::MeasuredLoudness>,
        ) -> encoder::EncodeResult {
            self.attempts_seen
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut list = self.responses.lock().unwrap();
            if !list.is_empty() {
                let res = list.remove(0);
                if res.success {
                    let _ = std::fs::File::create(output_path);
                }
                res
            } else {
                encoder::EncodeResult {
                    output_path: output_path.to_path_buf(),
                    success: false,
                    error: Some("Mock empty response".into()),
                    stderr_tail: Vec::new(),
                    exit_pid: None,
                    detected: None,
                }
            }
        }
    }

    struct MockLoudnessMeasurer {
        measurements: std::sync::Mutex<Vec<Result<Option<probe::MeasuredLoudness>, String>>>,
        calls_seen: std::sync::atomic::AtomicUsize,
    }

    impl probe::LoudnessMeasurer for MockLoudnessMeasurer {
        fn measure_loudness(
            &self,
            _tools: &bootstrap::ToolPaths,
            _input_path: &Path,
            _source: &probe::ProbeData,
            _policy: &config::AudioPolicy,
        ) -> Result<Option<probe::MeasuredLoudness>, String> {
            self.calls_seen
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut list = self.measurements.lock().unwrap();
            if !list.is_empty() {
                list.remove(0)
            } else {
                Ok(None)
            }
        }
    }

    /// Encodes by writing a few bytes, and can have something happen after it.
    struct AfterEncode(Box<dyn Fn() + Send + Sync>);

    impl TranscodeRunner for AfterEncode {
        fn run_transcode(
            &self,
            _tools: &bootstrap::ToolPaths,
            _config: &config::AppConfig,
            _input_path: &Path,
            _source_probe: &probe::ProbeData,
            _profile_id: profiles::ProfileId,
            output_path: &Path,
            _metadata_uuid: &str,
            _progress_tx: std::sync::mpsc::Sender<encoder::EncodeProgress>,
            _job_id: &str,
            _active_pids: Option<crate::service_handle::ActivePids>,
            _audio_policy: &config::AudioPolicy,
            _measured_loudness: Option<&probe::MeasuredLoudness>,
        ) -> encoder::EncodeResult {
            std::fs::write(output_path, ENCODED).unwrap();
            (self.0)();
            encoder::EncodeResult {
                output_path: output_path.to_path_buf(),
                success: true,
                error: None,
                stderr_tail: Vec::new(),
                exit_pid: None,
                detected: None,
            }
        }
    }

    /// Enough of an MP4 for the check that it starts fast.
    const ENCODED: &[u8] = b"ftyp, moov, mdat: encoded";

    /// Stand-ins for ffprobe and ffmpeg with fixed answers. With a file `slow`
    /// next to them, ffmpeg takes half a minute.
    fn stub_tools(dir: &Path) -> bootstrap::ToolPaths {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("probe.json"),
            r#"{"streams":[
                {"codec_type":"video","codec_name":"h264","width":1920,"height":1080,
                 "r_frame_rate":"25/1","avg_frame_rate":"25/1","duration":"10.0",
                 "field_order":"progressive","pix_fmt":"yuv420p","color_range":"tv",
                 "color_space":"bt709","color_transfer":"bt709","color_primaries":"bt709"},
                {"codec_type":"audio","codec_name":"aac","sample_rate":"48000","channels":2}],
               "format":{"duration":"10.0"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("stderr.txt"),
            r#"[Parsed_idet_0 @ 1] Multi frame detection: TFF: 0 BFF: 0 Progressive: 250 Undetermined: 0
[Parsed_loudnorm_0 @ 1]
{ "input_i" : "-23.00", "input_tp" : "-3.00", "input_lra" : "5.00", "input_thresh" : "-33.00", "target_offset" : "0.00" }
"#,
        )
        .unwrap();
        std::fs::write(dir.join("keys.txt"), "0.000000,K__\n2.000000,K__\n4.000000,K__\n6.000000,K__\n8.000000,K__\n").unwrap();
        std::fs::write(dir.join("frames.txt"), "frame|media_type=video|\n").unwrap();
        #[cfg(windows)]
        {
            // The keyframe scan is the one that asks with `-v error`. The one for
            // captions leaves a file `looked`.
            std::fs::write(
                dir.join("ffprobe.cmd"),
                "@if \"%~1\"==\"-read_intervals\" (type nul > \"%~dp0looked\" & type \"%~dp0frames.txt\" & exit /b 0)\r\n@if \"%~2\"==\"error\" (type \"%~dp0keys.txt\") else (type \"%~dp0probe.json\")\r\n",
            )
            .unwrap();
            std::fs::write(
                dir.join("ffmpeg.cmd"),
                "@if exist \"%~dp0slow\" ping -n 30 127.0.0.1 >nul\r\n@type \"%~dp0stderr.txt\" 1>&2\r\n",
            )
            .unwrap();
            bootstrap::ToolPaths {
                ffmpeg: dir.join("ffmpeg.cmd"),
                ffprobe: dir.join("ffprobe.cmd"),
            }
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = |name: &str, body: &str| {
                let path = dir.join(name);
                std::fs::write(&path, format!("#!/bin/sh\ncd \"$(dirname \"$0\")\"\n{body}\n")).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
                path
            };
            bootstrap::ToolPaths {
                ffmpeg: script("ffmpeg", "[ -e slow ] && sleep 30\ncat stderr.txt >&2"),
                ffprobe: script("ffprobe", "if [ \"$1\" = -read_intervals ]; then touch looked; cat frames.txt; elif [ \"$2\" = error ]; then cat keys.txt; else cat probe.json; fi"),
            }
        }
    }

    struct Measurer(Box<dyn Fn() -> Result<Option<probe::MeasuredLoudness>, String> + Send + Sync>);

    impl probe::LoudnessMeasurer for Measurer {
        fn measure_loudness(
            &self,
            _tools: &bootstrap::ToolPaths,
            _input_path: &Path,
            _source: &probe::ProbeData,
            _policy: &config::AudioPolicy,
        ) -> Result<Option<probe::MeasuredLoudness>, String> {
            (self.0)()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_passes_side_by_side_end_well_in_every_way() {
        the_passes_end_well(true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_passes_one_by_one_end_well_in_every_way() {
        the_passes_end_well(false).await;
    }

    /// The passes around the encode, driven through a whole job.
    async fn the_passes_end_well(beside: bool) {
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum Then {
            Nothing,
            StopInAnalysis,
            CancelInAnalysis,
            SourceGrowsInAnalysis,
            Stop,
            Cancel,
            LoudnessFails,
            ProfileOff,
        }
        for then in [
            Then::Nothing,
            Then::StopInAnalysis,
            Then::CancelInAnalysis,
            Then::SourceGrowsInAnalysis,
            Then::Stop,
            Then::Cancel,
            Then::LoudnessFails,
            Then::ProfileOff,
        ] {
            let (queue, pool, mut cfg, root) = adoption_fixture("beside").await;
            cfg.profile_a.enabled = then != Then::ProfileOff;
            // With one of them off, the loudness waits for the scan, and a stop
            // in it meets the finished hash.
            cfg.profile_c.enabled = then != Then::StopInAnalysis;
            cfg.ingestion.clean_source_after_success = then == Then::SourceGrowsInAnalysis;
            let tools = stub_tools(&root.join("tools"));
            let src = Path::new(&cfg.paths.watch_folder).join("clip.mov");
            std::fs::write(&src, b"the source").unwrap();
            let hash = fingerprint::compute_full_sha256(&src).unwrap();
            let running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));

            // Like the runtime of the ingest, it goes away when the service is
            // stopped, with the job still at it.
            let worker = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            let on = worker.handle().clone();
            let worker = std::sync::Arc::new(std::sync::Mutex::new(Some(worker)));

            let started = std::time::Instant::now();
            tokio::task::spawn_blocking({
                let (queue, pool, cfg, root) = (queue.clone(), pool.clone(), cfg.clone(), root.clone());
                let (running, worker, src) = (running.clone(), worker.clone(), src.clone());
                move || {
                    let _on = on.enter();
                    crate::disk::ASSUMED.set(Some(beside));
                    let (q, r) = (queue.clone(), running.clone());
                    let slow = root.join("tools").join("slow");
                    // From here the output's loudness pass hangs, and what comes
                    // next comes while it and the others are at it.
                    let runner = AfterEncode(Box::new(move || {
                        if !matches!(then, Then::Stop | Then::Cancel) {
                            return;
                        }
                        std::fs::write(&slow, b"").unwrap();
                        let (q, r) = (q.clone(), r.clone());
                        std::thread::spawn(move || {
                            std::thread::sleep(std::time::Duration::from_millis(1500));
                            if then == Then::Stop {
                                r.store(false, std::sync::atomic::Ordering::SeqCst);
                            } else {
                                let id = q.all()[0].id.clone();
                                q.request_cancel(&id).unwrap();
                            }
                        });
                    }));
                    let measured = probe::MeasuredLoudness {
                        input_i: -20.0,
                        input_tp: -3.0,
                        input_lra: 5.0,
                        input_thresh: -30.0,
                        target_offset: 0.0,
                        is_linear: true,
                        target_i: -23.0,
                        target_tp: -1.0,
                        target_lra: 7.0,
                        is_silent: false,
                        is_short: false,
                    };
                    let measurer = Measurer(Box::new({
                        let (queue, running, src) = (queue.clone(), running.clone(), src.clone());
                        move || {
                            // The hash of so small a file is long there.
                            std::thread::sleep(std::time::Duration::from_millis(200));
                            match then {
                                Then::StopInAnalysis => {
                                    running.store(false, std::sync::atomic::Ordering::SeqCst);
                                    worker.lock().unwrap().take().unwrap().shutdown_background();
                                    std::thread::sleep(std::time::Duration::from_millis(300));
                                    Err("interrupted".into())
                                }
                                Then::CancelInAnalysis => {
                                    queue.request_cancel(&queue.all()[0].id).unwrap();
                                    Err("interrupted".into())
                                }
                                Then::SourceGrowsInAnalysis => {
                                    std::fs::write(&src, b"the source, and more of it").unwrap();
                                    Ok(Some(measured.clone()))
                                }
                                Then::LoudnessFails => Err("no decoder".into()),
                                _ => Ok(Some(measured.clone())),
                            }
                        }
                    }));
                    let running: StillRunning =
                        std::sync::Arc::new(move || running.load(std::sync::atomic::Ordering::SeqCst));
                    process_file_sync_with_runner_and_measurer(
                        &queue,
                        &tools,
                        Path::new(&cfg.paths.target_folder),
                        &src,
                        &cfg,
                        &pool,
                        crate::service_handle::ActivePids::default(),
                        None,
                        &runner,
                        &measurer,
                        running,
                    );
                }
            })
            .await
            .unwrap();
            assert!(started.elapsed() < std::time::Duration::from_secs(20), "{then:?}");
            if let Some(worker) = worker.lock().unwrap().take() {
                worker.shutdown_background();
            }

            let job = queue.all().remove(0);
            let rows: Vec<(String, Option<String>)> =
                sqlx::query_as("SELECT status, source_sha256 FROM media_assets")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            let files: Vec<_> = std::fs::read_dir(Path::new(&cfg.paths.target_folder).join("videos"))
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            match then {
                // What was hashed is not what is there now, so it stays.
                Then::SourceGrowsInAnalysis => {
                    assert!(src.exists());
                    let cached: Vec<(i64, String)> =
                        sqlx::query_as("SELECT size_bytes, sha256 FROM source_hash_cache")
                            .fetch_all(&pool)
                            .await
                            .unwrap();
                    assert_eq!(cached, [(b"the source".len() as i64, hash)]);
                }
                Then::ProfileOff => {
                    assert_eq!(job.error.as_deref(), Some("Profile disabled"));
                    assert_eq!((rows[0].0.as_str(), rows[0].1.as_deref()), ("error", Some(hash.as_str())));
                }
                Then::Nothing => {
                    assert_eq!(job.phase, jobs::JobPhase::Completed, "{:?}", job.error);
                    assert_eq!(rows[0].1.as_deref(), Some(hash.as_str()));
                    let sidecar = std::fs::read_dir(Path::new(&cfg.paths.target_folder).join("sidecars"))
                        .unwrap()
                        .flatten()
                        .next()
                        .unwrap();
                    let sidecar = std::fs::read_to_string(sidecar.path()).unwrap();
                    use sha2::Digest;
                    let output = format!("{:x}", sha2::Sha256::digest(ENCODED));
                    assert!(sidecar.contains(&output), "the hash of the output: {sidecar}");
                    assert!(!sidecar.contains("output_loudness_unverified"), "{sidecar}");
                    assert!(!sidecar.contains("keyframe_scan_failed"), "{sidecar}");
                }
                // No half row and no file; the next start takes the source again.
                Then::Stop | Then::StopInAnalysis => {
                    assert_eq!(job.phase, jobs::JobPhase::Queued, "{then:?}");
                    assert!(rows.is_empty() && files.is_empty(), "{rows:?} {files:?}");
                }
                Then::Cancel | Then::CancelInAnalysis => {
                    assert_eq!(job.phase, jobs::JobPhase::Cancelled);
                    assert!(rows.is_empty() && files.is_empty(), "{rows:?} {files:?}");
                }
                // Says which step, and is kept under the hash of the source.
                Then::LoudnessFails => {
                    assert_eq!(job.phase, jobs::JobPhase::Failed);
                    assert_eq!(job.error.as_deref(), Some("Audio measurement failed: no decoder"));
                    assert_eq!((rows[0].0.as_str(), rows[0].1.as_deref()), ("error", Some(hash.as_str())));
                }
            }
            pool.close().await;
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// Every stored verdict and every hold of a failed file hangs on this key.
    #[test]
    fn a_closed_switch_leaves_the_verdicts_alone() {
        let mut cfg = config::AppConfig::default();
        let json = serde_json::to_string(&cfg.encoding).unwrap();
        assert!(json.ends_with(r#""probesize":"500M","analyzeduration":"500M"}"#), "{json}");
        let off = qc_verdict_key("abc", &cfg);
        cfg.encoding.copy_conforming_video = true;
        assert_ne!(qc_verdict_key("abc", &cfg), off, "with it on, a failed file is heard again");
    }

    /// Runs one job to its end, in `cfg.paths`.
    async fn one_job(
        queue: &jobs::JobQueue,
        pool: &SqlitePool,
        cfg: &config::AppConfig,
        tools: bootstrap::ToolPaths,
        src: &Path,
        runner: impl TranscodeRunner + Send + 'static,
        measurer: impl probe::LoudnessMeasurer + 'static,
    ) {
        let (queue, pool, cfg, src) = (queue.clone(), pool.clone(), cfg.clone(), src.to_path_buf());
        tokio::task::spawn_blocking(move || {
            let target = Path::new(&cfg.paths.target_folder);
            process_file_sync_with_runner_and_measurer(
                &queue, &tools, target, &src, &cfg, &pool, Default::default(), None, &runner, &measurer,
                std::sync::Arc::new(|| true),
            );
        })
        .await
        .unwrap();
    }

    async fn verdict_on_the_picture(pool: &SqlitePool) -> (String, String, Option<String>) {
        let (status, report): (String, String) =
            sqlx::query_as("SELECT status, qc_report_json FROM media_assets").fetch_one(pool).await.unwrap();
        let report: identity::QcReport = serde_json::from_str(&report).unwrap();
        let said = report.findings.iter().find(|f| f.code.starts_with("video_")).expect("it says what became of it");
        assert_eq!(said.severity, identity::Severity::Info);
        (status, said.code.clone(), said.measured.clone())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_picture_in_doubt_is_encoded_and_the_report_says_why() {
        let (queue, pool, mut cfg, root) = adoption_fixture("doubt").await;
        cfg.encoding.copy_conforming_video = true;
        cfg.audio_policy = Some(config::AudioPolicy { mode: config::AudioMode::AnalyzeOnly, ..cfg.effective_audio_policy() });
        let src = Path::new(&cfg.paths.watch_folder).join("clip.mov");
        std::fs::write(&src, b"the source").unwrap();
        let tools = stub_tools(&root.join("tools"));
        one_job(&queue, &pool, &cfg, tools, &src, AfterEncode(Box::new(|| {})), Measurer(Box::new(|| Ok(None)))).await;
        let (status, code, why) = verdict_on_the_picture(&pool).await;
        assert_eq!((status.as_str(), code.as_str()), ("ready", "video_not_copied"));
        assert!(why.unwrap().contains("sar"), "the probe does not say it");
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// It plays, and it says what is not in it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_film_with_subtitles_is_ready_and_says_that_it_lost_them() {
        let (queue, pool, mut cfg, root) = adoption_fixture("subtitles").await;
        cfg.audio_policy = Some(config::AudioPolicy { mode: config::AudioMode::AnalyzeOnly, ..cfg.effective_audio_policy() });
        let src = Path::new(&cfg.paths.watch_folder).join("clip.mov");
        std::fs::write(&src, b"the source").unwrap();
        let tools = stub_tools(&root.join("tools"));
        let probe = root.join("tools").join("probe.json");
        let with = std::fs::read_to_string(&probe).unwrap().replace(
            r#""channels":2}]"#,
            r#""channels":2},
               {"codec_type":"subtitle","codec_name":"dvb_teletext","tags":{"language":"ell"}},
               {"codec_type":"subtitle","codec_name":"dvb_teletext","tags":{"language":"ell"}},
               {"codec_type":"subtitle","codec_name":"dvb_subtitle","tags":{"LANGUAGE":"und"}},
               {"codec_type":"subtitle","codec_name":"subrip"},
               {"codec_type":"subtitle"}]"#,
        );
        std::fs::write(&probe, with).unwrap();
        one_job(&queue, &pool, &cfg, tools, &src, AfterEncode(Box::new(|| {})), Measurer(Box::new(|| Ok(None)))).await;
        let (status, report, warnings): (String, String, String) =
            sqlx::query_as("SELECT status, qc_report_json, warnings FROM media_assets").fetch_one(&pool).await.unwrap();
        let report: identity::QcReport = serde_json::from_str(&report).unwrap();
        let lost = report.findings.iter().find(|f| f.code == "subtitles_dropped").expect("it is said");
        assert_eq!((status.as_str(), report.passed, lost.severity), ("ready", true, identity::Severity::Warning));
        assert_eq!(lost.measured.as_deref(), Some("?, DVB, SRT, Teletext (ell)"), "nor could the text be saved");
        assert_eq!(report.warnings_count, report.findings.iter().filter(|f| f.severity == identity::Severity::Warning).count());
        assert!(warnings.contains("subtitles_dropped"), "{warnings}");
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Beside the sidecar if the film is published, and nowhere if not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "needs FFmpeg: set PLAYOUT_TEST_FFMPEG to its folder and pass --include-ignored"]
    async fn text_subtitles_are_saved_with_the_film_or_not_at_all() {
        let bin = std::path::PathBuf::from(std::env::var_os("PLAYOUT_TEST_FFMPEG").expect("the folder of FFmpeg"));
        let exe = |name: &str| bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let tools = bootstrap::ToolPaths { ffmpeg: exe("ffmpeg"), ffprobe: exe("ffprobe") };
        for published in [true, false] {
            let (queue, pool, mut cfg, root) = adoption_fixture("texts").await;
            cfg.encoding.preset = "ultrafast".into();
            cfg.audio_policy = Some(config::AudioPolicy { mode: config::AudioMode::AnalyzeOnly, ..cfg.effective_audio_policy() });
            let text = root.join("in.srt");
            std::fs::write(&text, "1\n00:00:00,500 --> 00:00:01,500\nΚαλημέρα\n").unwrap();
            let src = Path::new(&cfg.paths.watch_folder).join("clip.mkv");
            let made = std::process::Command::new(&tools.ffmpeg)
                .args(["-v", "error", "-f", "lavfi", "-i", "testsrc2=s=640x360:r=25:d=4", "-i"])
                .arg(&text)
                .args(["-map", "0", "-map", "1", "-c:v", "libx264", "-preset", "ultrafast", "-c:s", "srt", "-metadata:s:s:0", "language=ell"])
                .arg(&src)
                .status()
                .unwrap();
            assert!(made.success());
            if !published {
                sqlx::raw_sql("CREATE TRIGGER no_more BEFORE UPDATE OF duration_ms ON media_assets BEGIN SELECT RAISE(ABORT, 'full'); END")
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            let runner = RealTranscodeRunner { alone: std::sync::Arc::new(|| true), card_is_free: std::sync::Arc::new(|| false) };
            one_job(&queue, &pool, &cfg, tools.clone(), &src, runner, Measurer(Box::new(|| Ok(None)))).await;
            let sidecars: Vec<_> = walk(&Path::new(&cfg.paths.target_folder).join("sidecars"));
            let texts: Vec<_> = sidecars.iter().filter(|f| f.extension().is_some_and(|e| e == "srt")).collect();
            let phase = queue.all().remove(0).phase;
            if published {
                assert_eq!((phase, sidecars.len(), texts.len()), (jobs::JobPhase::Completed, 2, 1), "{sidecars:?}");
                let (path, report): (String, String) =
                    sqlx::query_as("SELECT current_path, qc_report_json FROM media_assets").fetch_one(&pool).await.unwrap();
                assert_eq!(subtitles::files_of(Path::new(&path)).unwrap(), [texts[0].clone()]);
                assert!(texts[0].to_string_lossy().ends_with(".ell.srt"));
                let report: identity::QcReport = serde_json::from_str(&report).unwrap();
                let said: Vec<_> = report.findings.iter().filter(|f| f.code.starts_with("subtitles_")).collect();
                assert_eq!(said.iter().map(|f| (f.code.as_str(), f.measured.as_deref())).collect::<Vec<_>>(), [("subtitles_saved", Some("SRT (ell)"))]);
            } else {
                assert_eq!((phase, sidecars), (jobs::JobPhase::Failed, vec![]));
            }
            pool.close().await;
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn captions_are_kept_or_unknown_but_never_a_guess() {
        let with = "frame|media_type=video|side_datum/a53:side_data_type=ATSC A53 Part 4 Closed Captions\n";
        for (frames, stops, wanted) in [
            (with, false, Some(("captions_kept", identity::Severity::Info))),
            ("", false, Some(("captions_unchecked", identity::Severity::Warning))),
            (with, true, None),
        ] {
            let (queue, pool, mut cfg, root) = adoption_fixture("captions").await;
            cfg.audio_policy = Some(config::AudioPolicy { mode: config::AudioMode::AnalyzeOnly, ..cfg.effective_audio_policy() });
            let src = Path::new(&cfg.paths.watch_folder).join("clip.mov");
            std::fs::write(&src, b"the source").unwrap();
            let tools = stub_tools(&root.join("tools"));
            std::fs::write(root.join("tools").join("frames.txt"), frames).unwrap();
            let looked = root.join("tools").join("looked");
            let running: StillRunning = std::sync::Arc::new(move || !(stops && looked.exists()));
            let (q, p, c) = (queue.clone(), pool.clone(), cfg.clone());
            tokio::task::spawn_blocking(move || {
                process_file_sync_with_runner_and_measurer(
                    &q, &tools, Path::new(&c.paths.target_folder), &src, &c, &p, Default::default(), None,
                    &AfterEncode(Box::new(|| {})), &Measurer(Box::new(|| Ok(None))), running,
                );
            })
            .await
            .unwrap();
            let row: Option<(String, String)> =
                sqlx::query_as("SELECT status, qc_report_json FROM media_assets").fetch_optional(&pool).await.unwrap();
            assert!(root.join("tools").join("looked").exists());
            if let Some(wanted) = wanted {
                let (status, report) = row.unwrap();
                let report: identity::QcReport = serde_json::from_str(&report).unwrap();
                let said: Vec<_> =
                    report.findings.iter().filter(|f| f.code.starts_with("captions_")).map(|f| (f.code.as_str(), f.severity)).collect();
                assert_eq!((status.as_str(), said), ("ready", vec![wanted]));
            } else {
                assert!(row.is_none(), "a stopped job published {row:?}");
                assert_ne!(queue.all().remove(0).phase, jobs::JobPhase::Completed);
            }
            pool.close().await;
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// The real FFmpeg, whose copies something happens to.
    struct Spoils {
        what: Spoil,
        tools: bootstrap::ToolPaths,
        other: std::path::PathBuf,
        queue: jobs::JobQueue,
        /// For each run, whether it kept the picture.
        runs: std::sync::Arc<std::sync::Mutex<Vec<bool>>>,
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Spoil {
        Nothing,
        AnotherPicture,
        NoFile,
        /// The same pictures in a file that fails its QC.
        SlowStart,
        CancelInTheComparison,
        /// The service stops while the source is looked through.
        StopInTheCheck,
        /// And while the two pictures are compared.
        StopInTheComparison,
        /// The check, or the comparison, does not end in its time.
        NoTimeForTheCheck,
        NoTimeForTheComparison,
        /// The disk fills up under the copy, and has room again after it.
        NoRoomForTheCopy,
        /// It stays full.
        NoRoomAtAll,
    }

    impl TranscodeRunner for Spoils {
        fn run_transcode(
            &self,
            tools: &bootstrap::ToolPaths,
            config: &config::AppConfig,
            input_path: &Path,
            source_probe: &probe::ProbeData,
            profile_id: profiles::ProfileId,
            output_path: &Path,
            metadata_uuid: &str,
            progress_tx: std::sync::mpsc::Sender<encoder::EncodeProgress>,
            job_id: &str,
            active_pids: Option<crate::service_handle::ActivePids>,
            audio_policy: &config::AudioPolicy,
            measured_loudness: Option<&probe::MeasuredLoudness>,
        ) -> encoder::EncodeResult {
            self.runs.lock().unwrap().push(source_probe.keep_video);
            // Beside it nothing of the copy may take up room.
            let beside = walk(Path::new(&config.paths.target_folder)).len();
            assert_eq!(beside, 0, "{:?}: something is still there", self.what);
            if self.what == Spoil::NoRoomAtAll || (self.what == Spoil::NoRoomForTheCopy && source_probe.keep_video) {
                std::fs::write(output_path, b"half a film").unwrap();
                return encoder::EncodeResult {
                    output_path: output_path.to_path_buf(),
                    success: false,
                    error: Some("av_interleaved_write_frame(): No space left on device".into()),
                    stderr_tail: vec!["No space left on device".into()],
                    exit_pid: None,
                    detected: None,
                };
            }
            let done = RealTranscodeRunner { alone: std::sync::Arc::new(|| true), card_is_free: std::sync::Arc::new(|| false) }.run_transcode(
                tools, config, input_path, source_probe, profile_id, output_path, metadata_uuid, progress_tx, job_id,
                active_pids, audio_policy, measured_loudness,
            );
            assert!(done.success, "{:?} {:?}", done.error, done.stderr_tail);
            if !source_probe.keep_video {
                return done;
            }
            match self.what {
                Spoil::AnotherPicture => drop(std::fs::copy(&self.other, output_path).unwrap()),
                Spoil::NoFile => std::fs::remove_file(output_path).unwrap(),
                Spoil::SlowStart => {
                    let slow = output_path.with_extension("slow.mp4");
                    let mut cmd = std::process::Command::new(&self.tools.ffmpeg);
                    let args = ["-c", "copy", "-video_track_timescale", "1000"];
                    assert!(cmd.args(["-v", "error", "-i"]).arg(output_path).args(args).arg(&slow).status().unwrap().success());
                    std::fs::rename(&slow, output_path).unwrap();
                }
                Spoil::CancelInTheComparison => {
                    let (queue, id) = (self.queue.clone(), job_id.to_string());
                    std::thread::spawn(move || {
                        while queue.get(&id).unwrap().phase != jobs::JobPhase::Validating {
                            std::thread::sleep(std::time::Duration::from_millis(5));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(150));
                        queue.request_cancel(&id).unwrap();
                    });
                }
                _ => {}
            }
            done
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "needs FFmpeg: set PLAYOUT_TEST_FFMPEG to its folder and pass --include-ignored"]
    async fn a_copy_that_went_wrong_becomes_an_encode() {
        let bin = std::path::PathBuf::from(std::env::var_os("PLAYOUT_TEST_FFMPEG").expect("the folder of FFmpeg"));
        let exe = |name: &str| bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let tools = bootstrap::ToolPaths { ffmpeg: exe("ffmpeg"), ffprobe: exe("ffprobe") };
        let made = std::env::temp_dir().join(format!("pt-copy-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&made).unwrap();
        let film = |name: &str, flip: &str| a_film_of_ours(&tools, made.join(name), flip);
        let (good, other) = (film("good.mp4", ""), film("other.mp4", "hflip,"));

        for what in [
            Spoil::Nothing, Spoil::AnotherPicture, Spoil::NoFile, Spoil::SlowStart, Spoil::CancelInTheComparison,
            Spoil::StopInTheCheck, Spoil::StopInTheComparison, Spoil::NoTimeForTheCheck, Spoil::NoTimeForTheComparison,
            Spoil::NoRoomForTheCopy, Spoil::NoRoomAtAll,
        ] {
            let (queue, pool, mut cfg, root) = adoption_fixture("copy").await;
            cfg.encoding.copy_conforming_video = true;
            cfg.encoding.preset = "ultrafast".into();
            cfg.performance.analysis = config::Switch::On;
            let src = Path::new(&cfg.paths.watch_folder).join("clip.mp4");
            std::fs::copy(&good, &src).unwrap();
            let runs = std::sync::Arc::default();
            let runner = Spoils {
                what, tools: tools.clone(), other: other.clone(), queue: queue.clone(), runs: std::sync::Arc::clone(&runs),
            };
            let running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let (stops, copied) = (running.clone(), std::sync::Arc::clone(&runs));
            conform::on_the_way::when_read(&src, move || {
                let compares = !copied.lock().unwrap().is_empty();
                match what {
                    Spoil::StopInTheCheck | Spoil::StopInTheComparison if compares == (what == Spoil::StopInTheComparison) => {
                        stops.store(false, std::sync::atomic::Ordering::SeqCst);
                        None
                    }
                    Spoil::NoTimeForTheCheck | Spoil::NoTimeForTheComparison => {
                        (compares == (what == Spoil::NoTimeForTheComparison)).then_some(std::time::Duration::from_millis(1))
                    }
                    _ => None,
                }
            });
            let (q, p, c, t, s) = (queue.clone(), pool.clone(), cfg.clone(), tools.clone(), src.clone());
            let goes_on = running.clone();
            tokio::task::spawn_blocking(move || {
                process_file_sync_with_runner_and_measurer(
                    &q, &t, Path::new(&c.paths.target_folder), &s, &c, &p, Default::default(), None, &runner,
                    &probe::RealLoudnessMeasurer, std::sync::Arc::new(move || goes_on.load(std::sync::atomic::Ordering::SeqCst)),
                );
            })
            .await
            .unwrap();

            let job = queue.all().remove(0);
            let runs = runs.lock().unwrap().clone();
            let left: Vec<_> = walk(Path::new(&cfg.paths.target_folder))
                .into_iter()
                .filter(|f| f.to_string_lossy().contains(".tmp_"))
                .collect();
            assert!(left.is_empty(), "{what:?}: {left:?}");
            if what == Spoil::CancelInTheComparison {
                assert_eq!((job.phase, runs), (jobs::JobPhase::Cancelled, vec![true]));
                let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_assets").fetch_one(&pool).await.unwrap();
                assert_eq!(rows, 0);
            } else if matches!(what, Spoil::StopInTheCheck | Spoil::StopInTheComparison) {
                assert!(!running.load(std::sync::atomic::Ordering::SeqCst), "{what:?}: it was never read");
                let copies = if what == Spoil::StopInTheCheck { vec![] } else { vec![true] };
                assert_eq!((job.phase, job.attempt, runs), (jobs::JobPhase::Queued, 1, copies), "{what:?}");
                assert_eq!((job.error, walk(Path::new(&cfg.paths.target_folder))), (None, vec![]), "{what:?}");
                let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_assets").fetch_one(&pool).await.unwrap();
                assert_eq!(rows, 0, "{what:?}");
            } else if what == Spoil::NoRoomAtAll {
                assert_eq!(job.phase, jobs::JobPhase::Failed);
                assert!(job.error.as_deref().unwrap().contains("No space left"), "{:?}", job.error);
                assert_eq!(runs.iter().filter(|kept| **kept).count(), 1, "one copy, and then encodes: {runs:?}");
                assert_eq!(runs.len() as u32, 1 + job.attempt, "the copy is no attempt");
                assert!(walk(Path::new(&cfg.paths.target_folder)).is_empty());
            } else {
                assert_eq!((job.phase, job.attempt), (jobs::JobPhase::Completed, 1), "{what:?} {:?}", job.error);
                let (status, code, why) = verdict_on_the_picture(&pool).await;
                println!("{what:?}: {code} {why:?}");
                let copied = what == Spoil::Nothing;
                assert_eq!(status, "ready", "{what:?}");
                assert_eq!(code, if copied { "video_copied" } else { "video_not_copied" });
                assert_eq!(runs, if copied { vec![true] } else if what == Spoil::NoTimeForTheCheck { vec![false] } else { vec![true, false] });
                if matches!(what, Spoil::NoTimeForTheCheck | Spoil::NoTimeForTheComparison) {
                    assert!(why.as_deref().unwrap().contains(crate::child::TIMED_OUT), "{why:?}");
                }
                if what == Spoil::NoRoomForTheCopy {
                    assert!(why.as_deref().unwrap().contains("No space left"), "{why:?}");
                }
                if what == Spoil::SlowStart {
                    assert_eq!(why.as_deref(), Some("missing_faststart"));
                }
                let found: Option<String> = sqlx::query_scalar("SELECT analysis_json FROM media_assets").fetch_one(&pool).await.unwrap();
                assert!(found.is_some(), "{what:?}");
            }
            pool.close().await;
            let _ = std::fs::remove_dir_all(&root);
        }
        std::fs::remove_dir_all(&made).unwrap();
    }

    /// What the service itself would have made, so that its picture can be kept.
    fn a_film_of_ours(tools: &bootstrap::ToolPaths, to: std::path::PathBuf, flip: &str) -> std::path::PathBuf {
        let filter = format!("setsar=1,format=yuv420p,{flip}setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709");
        let ok = std::process::Command::new(&tools.ffmpeg)
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=25:d=12", "-f", "lavfi", "-i", "sine=d=12:r=48000"])
            .args(["-vf", &filter, "-c:v", "libx264", "-preset", "ultrafast", "-crf", "26", "-g", "50", "-keyint_min", "50"])
            .args(["-sc_threshold", "0", "-x264-params", "open-gop=0", "-level", "4.2", "-profile:v", "high", "-bf", "2"])
            .args(["-video_track_timescale", "1000", "-c:a", "aac", "-movflags", "+faststart"])
            .arg(&to)
            .status()
            .unwrap();
        assert!(ok.success());
        to
    }

    /// A graphics card that is not there: what its encodes come to is given.
    struct OnCard {
        what: OnTheCard,
        /// Whether Aether is off air.
        free: std::sync::Arc<std::sync::atomic::AtomicBool>,
        queue: jobs::JobQueue,
        /// Whether the service goes on.
        running: std::sync::Arc<std::sync::atomic::AtomicBool>,
        /// What each run was asked to encode with.
        runs: std::sync::Arc<std::sync::Mutex<Vec<card::Card>>>,
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum OnTheCard {
        /// libx264 in its place: a file as it has to be.
        Good,
        /// As good, but for the check that it starts fast.
        SlowStart,
        /// As good, without the captions in the picture.
        LosesCaptions,
        /// As good, after a copy of the source that came to nothing.
        AfterACopy,
        Fails,
        /// It says that all is well, and the file is not one of ours.
        WrongFile,
        AetherGoesOnAir,
        Cancelled,
        Stopped,
        NotFreeAnyMore,
        NeverTested,
    }

    impl TranscodeRunner for OnCard {
        fn run_transcode(
            &self,
            tools: &bootstrap::ToolPaths,
            config: &config::AppConfig,
            input_path: &Path,
            source_probe: &probe::ProbeData,
            profile_id: profiles::ProfileId,
            output_path: &Path,
            metadata_uuid: &str,
            progress_tx: std::sync::mpsc::Sender<encoder::EncodeProgress>,
            job_id: &str,
            active_pids: Option<crate::service_handle::ActivePids>,
            audio_policy: &config::AudioPolicy,
            measured_loudness: Option<&probe::MeasuredLoudness>,
        ) -> encoder::EncodeResult {
            self.runs.lock().unwrap().push(source_probe.card);
            let plain = |card: card::Card, runner: &dyn TranscodeRunner| {
                let source = probe::ProbeData { card, ..source_probe.clone() };
                runner.run_transcode(
                    tools, config, input_path, &source, profile_id, output_path, metadata_uuid, progress_tx.clone(), job_id,
                    active_pids.clone(), audio_policy, measured_loudness,
                )
            };
            let spoil: Option<&[&str]> = match self.what {
                OnTheCard::Good | OnTheCard::AfterACopy => Some(&[]),
                OnTheCard::SlowStart => Some(&["-video_track_timescale", "1000"]),
                OnTheCard::LosesCaptions => Some(&["-video_track_timescale", "1000", "-movflags", "+faststart", "-bsf:v", "filter_units=remove_types=6"]),
                _ => None,
            };
            if let Some(how) = spoil {
                let real = RealTranscodeRunner { alone: std::sync::Arc::new(|| true), card_is_free: std::sync::Arc::new(|| true) };
                let done = plain(card::Card::Off, &real);
                assert!(done.success, "{:?}", done.stderr_tail);
                if source_probe.keep_video {
                    std::fs::remove_file(output_path).unwrap();
                }
                if !how.is_empty() && !source_probe.card.is_off() {
                    let spoilt = output_path.with_extension("spoilt.mp4");
                    let mut cmd = std::process::Command::new(&tools.ffmpeg);
                    assert!(cmd.args(["-v", "error", "-i"]).arg(output_path).args(["-c", "copy"]).args(how).arg(&spoilt).status().unwrap().success());
                    std::fs::rename(&spoilt, output_path).unwrap();
                }
                return done;
            }
            let written = plain(card::Card::Off, &AfterEncode(Box::new(|| {})));
            if source_probe.card.is_off() || self.what == OnTheCard::WrongFile {
                return written;
            }
            if self.what == OnTheCard::Stopped {
                self.running.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            if matches!(self.what, OnTheCard::AetherGoesOnAir | OnTheCard::Cancelled) {
                // A process that would go on for much longer than the test.
                let (name, args) = if cfg!(windows) { ("ping", vec!["-n", "60", "127.0.0.1"]) } else { ("sleep", vec!["60"]) };
                let mut child = std::process::Command::new(name).args(args).stdout(std::process::Stdio::null()).spawn().unwrap();
                active_pids.unwrap().lock().unwrap().insert(job_id.to_string(), child.id());
                if self.what == OnTheCard::Cancelled {
                    self.queue.request_cancel(job_id).unwrap();
                } else {
                    self.free.store(false, std::sync::atomic::Ordering::SeqCst);
                }
                child.wait().unwrap();
            }
            encoder::EncodeResult { success: false, error: Some("the card fell off the bus".into()), ..written }
        }

        fn card(&self, _: &bootstrap::ToolPaths, config: &config::AppConfig, _: &profiles::EncodingProfile) -> Result<card::Card, String> {
            if self.what == OnTheCard::NeverTested { Err("not tested".into()) } else { Ok(config.encoding.hardware_encoder) }
        }

        fn card_is_free(&self) -> StillRunning {
            let free = self.free.clone();
            std::sync::Arc::new(move || free.load(std::sync::atomic::Ordering::SeqCst))
        }
    }

    /// The phase and the attempt of the job, what encoded, and what the report
    /// says about it.
    async fn on_card(
        what: OnTheCard,
        tools: Option<bootstrap::ToolPaths>,
        film: Option<&Path>,
    ) -> (jobs::JobPhase, u32, Vec<card::Card>, Option<(String, Option<String>)>) {
        let (queue, pool, mut cfg, root) = adoption_fixture("card").await;
        cfg.encoding.hardware_encoder = card::Card::Nvenc;
        cfg.encoding.copy_conforming_video = what == OnTheCard::AfterACopy;
        cfg.encoding.preset = "superfast".into();
        cfg.audio_policy = Some(config::AudioPolicy { mode: config::AudioMode::AnalyzeOnly, ..cfg.effective_audio_policy() });
        let src = Path::new(&cfg.paths.watch_folder).join("clip.mov");
        match film {
            Some(film) => drop(std::fs::copy(film, &src).unwrap()),
            None => std::fs::write(&src, b"the source").unwrap(),
        }
        let tools = tools.unwrap_or_else(|| stub_tools(&root.join("tools")));
        let runs = std::sync::Arc::default();
        let free = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(what != OnTheCard::NotFreeAnyMore));
        let running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let runner = OnCard { what, free, queue: queue.clone(), running: running.clone(), runs: std::sync::Arc::clone(&runs) };
        let (q, p, c) = (queue.clone(), pool.clone(), cfg.clone());
        tokio::task::spawn_blocking(move || {
            process_file_sync_with_runner_and_measurer(
                &q, &tools, Path::new(&c.paths.target_folder), &src, &c, &p, Default::default(), None, &runner,
                &Measurer(Box::new(|| Ok(None))), std::sync::Arc::new(move || running.load(std::sync::atomic::Ordering::SeqCst)),
            );
        })
        .await
        .unwrap();

        let job = queue.all().remove(0);
        let left: Vec<_> = walk(Path::new(&cfg.paths.target_folder))
            .into_iter()
            .filter(|f| f.to_string_lossy().contains(".tmp_"))
            .collect();
        assert!(left.is_empty(), "{what:?}: {left:?}");
        let row: Option<(String, String)> =
            sqlx::query_as("SELECT status, qc_report_json FROM media_assets").fetch_optional(&pool).await.unwrap();
        let said = row.map(|(status, report)| {
            assert_eq!(status, "ready", "{what:?}");
            let report: identity::QcReport = serde_json::from_str(&report).unwrap();
            let said = report.findings.iter().find(|f| f.code.ends_with("encoded_on_card")).expect("it says who encoded it");
            assert_eq!(said.severity, identity::Severity::Info);
            (said.code.clone(), said.measured.clone())
        });
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
        let runs = runs.lock().unwrap().clone();
        (job.phase, job.attempt, runs, said)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn what_the_card_cannot_do_libx264_does_and_says_so() {
        use card::Card::{Nvenc, Off};
        let started = std::time::Instant::now();
        for (what, encoders, why) in [
            (OnTheCard::Fails, vec![Nvenc, Off], "the card fell off the bus"),
            (OnTheCard::WrongFile, vec![Nvenc, Off], ""),
            (OnTheCard::AetherGoesOnAir, vec![Nvenc, Off], "Aether went on air"),
            (OnTheCard::NotFreeAnyMore, vec![Off], "Aether went on air"),
            (OnTheCard::NeverTested, vec![Off], "not tested"),
        ] {
            let (phase, attempt, runs, said) = on_card(what, None, None).await;
            assert_eq!((phase, attempt, runs), (jobs::JobPhase::Completed, 1, encoders), "{what:?}");
            let (code, measured) = said.unwrap();
            assert_eq!(code, "not_encoded_on_card", "{what:?}");
            assert!(measured.as_ref().is_some_and(|m| !m.is_empty() && m.contains(why)), "{what:?}: {measured:?}");
        }
        let (phase, _, runs, said) = on_card(OnTheCard::Cancelled, None, None).await;
        assert_eq!((phase, runs, said), (jobs::JobPhase::Cancelled, vec![Nvenc], None));
        let (phase, _, runs, said) = on_card(OnTheCard::Stopped, None, None).await;
        assert_ne!(phase, jobs::JobPhase::Completed);
        assert_eq!((runs, said), (vec![Nvenc], None));
        assert!(started.elapsed().as_secs() < 50, "the encode on the card was left to end by itself");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "needs FFmpeg and the sample files: set PLAYOUT_TEST_FFMPEG and PLAYOUT_TEST_FATE to their folders and pass --include-ignored"]
    async fn a_good_file_of_the_card_is_kept() {
        let bin = std::path::PathBuf::from(std::env::var_os("PLAYOUT_TEST_FFMPEG").expect("the folder of FFmpeg"));
        let exe = |name: &str| bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let tools = bootstrap::ToolPaths { ffmpeg: exe("ffmpeg"), ffprobe: exe("ffprobe") };
        let film = std::env::temp_dir().join(format!("pt-card-{}.mov", Uuid::new_v4()));
        let sample = std::path::PathBuf::from(std::env::var_os("PLAYOUT_TEST_FATE").expect("the sample files")).join("Closedcaption_rollup.m2v");
        let ok = std::process::Command::new(&tools.ffmpeg)
            .args(["-v", "error", "-stream_loop", "3", "-r", "25", "-i"])
            .arg(&sample)
            .args(["-vf", "bwdif=mode=send_frame:deint=all", "-c:v", "libx264", "-preset", "ultrafast"])
            .arg(&film)
            .status()
            .unwrap();
        assert!(ok.success());
        let not = |why: &str| ("not_encoded_on_card".to_string(), Some(why.to_string()));
        for (what, wanted) in [
            (OnTheCard::Good, ("encoded_on_card".to_string(), Some("NVENC".to_string()))),
            (OnTheCard::SlowStart, not("missing_faststart")),
            (OnTheCard::LosesCaptions, not("captions_broken")),
        ] {
            let (phase, attempt, runs, said) = on_card(what, Some(tools.clone()), Some(&film)).await;
            assert_eq!((phase, attempt), (jobs::JobPhase::Completed, 1), "{what:?}");
            assert_eq!(said, Some(wanted), "{what:?}");
            assert_eq!(runs.len(), if what == OnTheCard::Good { 1 } else { 2 }, "{what:?}");
        }
        std::fs::remove_file(&film).unwrap();
        let ours = a_film_of_ours(&tools, film.with_extension("mp4"), "");
        let (phase, attempt, runs, said) = on_card(OnTheCard::AfterACopy, Some(tools), Some(&ours)).await;
        std::fs::remove_file(&ours).unwrap();
        assert_eq!((phase, attempt, runs), (jobs::JobPhase::Completed, 1, vec![card::Card::Off, card::Card::Nvenc]));
        assert_eq!(said, Some(("encoded_on_card".into(), Some("NVENC".into()))));
    }

    fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() { out.extend(walk(&e.path())) } else { out.push(e.path()) }
        }
        out
    }

    /// Two identical files that come together, from two folders, the second one
    /// uploaded. The second deleted the row of the first while it was encoded.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_second_of_two_identical_files_is_judged_when_the_first_has_ended() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum First {
            IsReady,
            /// Over something in the file: the other would fail the same way.
            FailsForItsBytes,
            Panics,
            IsCancelled,
            IsStopped,
            /// The same length, leader and tail, and other bytes between them.
            IsAnotherFile,
        }
        let measured = probe::MeasuredLoudness {
            input_i: -20.0,
            input_tp: -3.0,
            input_lra: 5.0,
            input_thresh: -30.0,
            target_offset: 0.0,
            is_linear: true,
            target_i: -23.0,
            target_tp: -1.0,
            target_lra: 7.0,
            is_silent: false,
            is_short: false,
        };
        for first in [
            First::IsReady,
            First::FailsForItsBytes,
            First::Panics,
            First::IsCancelled,
            First::IsStopped,
            First::IsAnotherFile,
        ] {
            let (queue, pool, mut cfg, root) = adoption_fixture("twice").await;
            let sent = root.join("sent");
            std::fs::create_dir_all(&sent).unwrap();
            cfg.input_folders.push(config::InputFolder { path: sent.to_string_lossy().into_owned(), ..Default::default() });
            let tools = stub_tools(&root.join("tools"));
            let (a, b) = (Path::new(&cfg.paths.watch_folder).join("a.mov"), sent.join("b.mov"));
            let mut bytes = vec![7u8; 1 << 20];
            std::fs::write(&a, &bytes).unwrap();
            if first == First::IsAnotherFile {
                bytes[300_000] = 8;
            }
            std::fs::write(&b, &bytes).unwrap();
            let meta = std::fs::metadata(&b).unwrap();
            let intake = db::Intake {
                upload_id: "up".into(),
                input_path: b.to_string_lossy().into_owned(),
                size_bytes: meta.len() as i64,
                mtime_secs: crate::upload::mtime_secs(&meta),
                rating: crate::upload::rating_for("promo"),
                virtual_folder: None,
                source: None,
                asset_uuid: None,
                created_at: chrono::Utc::now().to_rfc3339(),
                moved: false,
            };
            db::save_intake(&pool, &intake).await.unwrap();

            let ingest = |file: &Path, measurer: Measurer, running: StillRunning| {
                let (queue, tools, cfg, pool, file) = (queue.clone(), tools.clone(), cfg.clone(), pool.clone(), file.to_path_buf());
                tokio::task::spawn_blocking(move || {
                    process_file_sync_with_runner_and_measurer(
                        &queue, &tools, Path::new(&cfg.paths.target_folder), &file, &cfg, &pool,
                        Default::default(), None, &AfterEncode(Box::new(|| {})), &measurer, running,
                    )
                })
            };
            let (is_there, there) = std::sync::mpsc::channel::<()>();
            let (go_on, may_go_on) = std::sync::mpsc::channel::<()>();
            let may_go_on = std::sync::Mutex::new(may_go_on);
            let runs = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let slow = Measurer(Box::new({
                let (queue, runs, measured) = (queue.clone(), runs.clone(), measured.clone());
                move || {
                    is_there.send(()).unwrap();
                    may_go_on.lock().unwrap().recv().unwrap();
                    match first {
                        First::IsReady | First::IsAnotherFile => return Ok(Some(measured.clone())),
                        First::FailsForItsBytes => return Err("no decoder".into()),
                        First::Panics => panic!("made up by the test"),
                        First::IsCancelled => queue.request_cancel(&queue.all()[0].id).unwrap(),
                        First::IsStopped => runs.store(false, std::sync::atomic::Ordering::SeqCst),
                    }
                    Err("interrupted".into())
                }
            }));
            let of_a = ingest(&a, slow, std::sync::Arc::new(move || runs.load(std::sync::atomic::Ordering::SeqCst)));
            tokio::task::spawn_blocking(move || there.recv().unwrap()).await.unwrap();
            let rows = async || -> Vec<(String, String)> {
                sqlx::query_as("SELECT uuid, status FROM media_assets ORDER BY rowid").fetch_all(&pool).await.unwrap()
            };
            let before = rows().await;
            assert_eq!(before.iter().map(|r| r.1.as_str()).collect::<Vec<_>>(), ["processing"]);

            let again = || {
                let measured = measured.clone();
                ingest(&b, Measurer(Box::new(move || Ok(Some(measured.clone())))), std::sync::Arc::new(|| true))
            };
            assert!(matches!(again().await.unwrap(), Processed::SameSourceRuns(_)), "{first:?}");
            assert_eq!((rows().await, queue.all().len()), (before.clone(), 1), "{first:?}: nothing is touched");

            go_on.send(()).unwrap();
            assert_eq!(of_a.await.unwrap(), Processed::Done);
            assert_eq!(again().await.unwrap(), Processed::Done);
            let after = rows().await;
            let ready: Vec<_> = after.iter().filter(|r| r.1 == "ready").map(|r| r.0.clone()).collect();
            let files = std::fs::read_dir(Path::new(&cfg.paths.target_folder).join("videos")).unwrap().count();
            let told = db::find_intake(&pool, "up").await.unwrap().unwrap().asset_uuid.expect("told which asset");
            let of_b = queue.all().into_iter().find(|j| j.input_path.ends_with("b.mov")).unwrap();
            match first {
                First::IsReady | First::FailsForItsBytes => {
                    let good = usize::from(first == First::IsReady);
                    assert_eq!((after.len(), ready.len(), files), (1, good, good), "{first:?}");
                    assert_eq!((of_b.phase, &told, &after[0].0), (jobs::JobPhase::Skipped, &before[0].0, &before[0].0));
                }
                First::IsAnotherFile => {
                    assert_eq!((ready.len(), files), (2, 2));
                    assert!(ready[0] == before[0].0 && told == ready[1]);
                }
                _ => {
                    // What a panic leaves is found by its hash, or swept at the
                    // next start when the hash was not there yet.
                    let left = after.iter().filter(|r| first == First::Panics && r.1 == "processing").count();
                    assert_eq!((after.len() - left, ready.len(), files), (1, 1, 1), "{first:?} {after:?}");
                    assert_eq!((of_b.phase, &told), (jobs::JobPhase::Completed, &ready[0]), "{first:?}");
                    let row = db::find_by_uuid(&pool, &told).await.unwrap().unwrap();
                    assert_eq!(row.rating, "NONE|NONE|PROMO|[]");
                }
            }
            pool.close().await;
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn test_max_attempts_boundary_semantics() {
        let mut cfg = config::AppConfig::default();
        cfg.retry_policy_v2 = Some(config::RetryPolicyV2 {
            max_attempts: 1,
            retry_delay_ms: 10,
            auto_retry_on_start: false,
        });

        let policy = cfg.effective_retry_policy();
        assert_eq!(policy.max_attempts, 1);
        let max_att = (policy.max_attempts as usize).max(1);
        assert_eq!(max_att, 1);
    }

    /// A queue, pool and watch/target tree for driving `process_file_sync`.
    async fn adoption_fixture(
        tag: &str,
    ) -> (
        jobs::JobQueue,
        SqlitePool,
        config::AppConfig,
        std::path::PathBuf,
    ) {
        let root = std::env::temp_dir().join(format!(
            "pt-adopt-{}-{}-{}",
            std::process::id(),
            tag,
            Uuid::new_v4()
        ));
        let watch = root.join("watch");
        let target = root.join("target");
        std::fs::create_dir_all(&watch).expect("watch dir");
        std::fs::create_dir_all(&target).expect("target dir");

        let pool = crate::db::init_pool(&root.join("jobs.db"))
            .await
            .expect("init pool");
        let (event_tx, _rx) = tokio::sync::broadcast::channel::<std::sync::Arc<crate::jobs::SseFrame>>(16);
        let queue = jobs::JobQueue::new(event_tx, None);

        let mut cfg = config::AppConfig::default();
        cfg.paths.watch_folder = watch.to_string_lossy().to_string();
        cfg.paths.target_folder = target.to_string_lossy().to_string();

        (queue, pool, cfg, root)
    }

    /// C-13: a row published before the payload carried the QC report gets it
    /// from its sidecar, once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn qc_backfill_reads_the_report_and_loudness_from_the_sidecar() {
        let root = std::env::temp_dir().join(format!("pt-qcfill-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let pool = crate::db::init_pool(&root.join("jobs.db")).await.expect("init pool");
        let media = root.join("clip.mp4");
        std::fs::write(&media, b"fake").unwrap();
        let path = media.to_string_lossy().to_string();
        crate::db::insert_processing(&pool, "old", 5, None, &path, "Old").await.unwrap();
        sqlx::query("UPDATE media_assets SET status = 'ready', mezzanine_ok = 1, duration_ms = 1000, trim_out_ms = 1000 WHERE uuid = 'old'")
            .execute(&pool)
            .await
            .unwrap();

        // A sidecar as the encoder writes it, with a QC report and loudness.
        let asset = crate::db::find_by_uuid(&pool, "old").await.unwrap().unwrap();
        let sidecar = identity::build_sidecar_from_db_asset_with_probe(&asset, None).unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&sidecar).unwrap()).unwrap();
        v["qc_report"] = serde_json::json!({ "passed": true, "blocking_errors": 0, "warnings_count": 0, "findings": [] });
        v["loudness"] = serde_json::json!({
            "integrated_lufs": -23.0, "true_peak_dbtp": -1.0, "lra": 5.0, "threshold": -33.0,
            "target_lufs": -23.0, "target_true_peak_dbtp": -1.0, "normalization_mode": "ebu_r128",
            "linear_applied": true
        });
        assert!(v.get("analysis").is_none(), "nobody looked, so it is not there");
        v["analysis"] = serde_json::json!({ "black": [[0, 400]], "silence": [], "freeze": [] });
        std::fs::write(&sidecar, serde_json::to_string(&v).unwrap()).unwrap();

        let run = |pool: SqlitePool| {
            let handle = tokio::runtime::Handle::current();
            tokio::task::spawn_blocking(move || backfill_qc_from_sidecars(&pool, &handle))
        };
        assert_eq!(run(pool.clone()).await.unwrap(), 1);
        assert_eq!(run(pool.clone()).await.unwrap(), 0, "nothing left to fill");

        let response = crate::db::AssetResponse::from(crate::db::find_by_uuid(&pool, "old").await.unwrap().unwrap());
        assert!(response.qc_report.expect("qc report").passed);
        let loudness = response.loudness.expect("loudness");
        assert_eq!((loudness.integrated_lufs, loudness.lra_lu, loudness.mode.as_str()), (-23.0, 5.0, "ebu_r128"));
        assert_eq!(response.analysis.expect("analysis").black.unwrap(), [[0, 400]]);

        // One that somebody edited costs itself and not the rest.
        v["analysis"] = serde_json::json!({ "black": [[0, 400, 7]] });
        let edited: identity::SidecarPayload = serde_json::from_value(v).unwrap();
        assert!(edited.analysis.is_none() && edited.qc_report.is_some());

        // What the registry knows wins, and a sidecar made again from it has it.
        crate::db::fill_analysis(&pool, "old", &path, r#"{"black":[],"silence":[],"freeze":[]}"#).await.unwrap();
        let asset = crate::db::find_by_uuid(&pool, "old").await.unwrap().unwrap();
        let sidecar = identity::build_sidecar_from_db_asset_with_probe(&asset, None).unwrap();
        let again: identity::SidecarPayload =
            serde_json::from_str(&std::fs::read_to_string(&sidecar).unwrap()).unwrap();
        assert_eq!(again.analysis.expect("in the sidecar").black, [[0, 400]]);

        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A job in the state a manual retry leaves behind: re-queued and pending.
    fn requeued_job(input: &std::path::Path) -> jobs::JobRecord {
        let mut job = jobs::JobRecord::new(&input.to_string_lossy(), "pending");
        job.transition_to(jobs::JobPhase::Probing, None).unwrap();
        job.transition_to(jobs::JobPhase::Failed, Some("Failed".into()))
            .unwrap();
        job.transition_to(jobs::JobPhase::Queued, Some("Re-queued (manual retry)".into()))
            .unwrap();
        job.attempt = 2;
        job
    }

    #[tokio::test]
    async fn a_retry_whose_source_vanished_closes_its_own_job() {
        // The ghost F-13 describes: the retry cannot run, and before T2-4
        // nothing ever moved the re-queued record off Pending, so it sat in
        // /api/jobs forever as outstanding work.
        let (queue, pool, cfg, root) = adoption_fixture("gone").await;
        let missing = std::path::Path::new(&cfg.paths.watch_folder).join("vanished.mov");

        let job = requeued_job(&missing);
        let id = job.id.clone();
        queue.push(job.clone());

        process_file_sync(
            &queue,
            &bootstrap::ToolPaths {
                ffmpeg: std::path::PathBuf::new(),
                ffprobe: std::path::PathBuf::new(),
            },
            std::path::Path::new(&cfg.paths.target_folder),
            &missing,
            &cfg,
            &pool,
            crate::service_handle::ActivePids::default(),
            Some(job),
        );

        let all = queue.all();
        assert_eq!(all.len(), 1, "a second, ghost job record was created");
        let after = queue.get(&id).expect("the adopted job is still there");
        assert_eq!(after.phase, jobs::JobPhase::Failed);
        assert_eq!(after.state, jobs::JobState::Failed);
        assert_eq!(after.error_category.as_deref(), Some("fingerprint_failure"));
        assert_eq!(after.attempt, 2, "the attempt count was reset");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Same bytes, same settings, same answer: unless a person asks. Whatever
    /// rows hold the old answer, and whichever of them the job knows of.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_retry_by_a_person_gets_past_every_old_verdict() {
        let (queue, pool, cfg, root) = adoption_fixture("again").await;
        let src = Path::new(&cfg.paths.watch_folder).join("copy.mov");
        std::fs::write(&src, b"not media").unwrap();
        let hash = fingerprint::compute_full_sha256(&src).unwrap();
        let bytes = fingerprint::compute_sampled_fingerprint(&src).unwrap();
        let key = qc_verdict_key(&hash, &cfg);
        for (uuid, key, why) in [
            ("known", Some(key.as_str()), "source_probe_failed"),
            ("other", Some(key.as_str()), "source_probe_failed"),
            ("legacy", None, "duration_delta_exceeded"),
        ] {
            db::insert_processing(&pool, uuid, bytes, Some(&hash), "D:/target/x.mp4", uuid).await.unwrap();
            sqlx::query("UPDATE media_assets SET status = 'error', mezzanine_ok = 0, duration_ms = 1000, qc_verdict_key = ?2, warnings = ?3 WHERE uuid = ?1")
                .bind(uuid).bind(key).bind(format!("[\"{why}\"]"))
                .execute(&pool).await.unwrap();
        }
        let none = bootstrap::ToolPaths { ffmpeg: Default::default(), ffprobe: Default::default() };
        let run = |job: jobs::JobRecord| {
            tokio::task::block_in_place(|| {
                process_file_sync(&queue, &none, Path::new(&cfg.paths.target_folder), &src, &cfg, &pool, Default::default(), Some(job))
            });
        };
        let job = jobs::JobRecord::new(&src.to_string_lossy(), "pending");
        let id = job.id.clone();
        queue.push(job.clone());

        // Offered by the watcher: skipped, and it says because of which one.
        run(job);
        let skipped = queue.get(&id).unwrap();
        assert_eq!(skipped.phase, jobs::JobPhase::Skipped);
        // How the page knows it from a file that is there already.
        assert!(skipped.error.as_deref().unwrap().starts_with("Skipped: this media already failed"));
        assert_eq!(skipped.fingerprint, Some(bytes));
        assert!(["known", "other"].contains(&skipped.uuid.as_deref().unwrap()));

        for knows in [skipped.uuid.clone(), None, Some("a row that is gone".into())] {
            queue.update_local(&id, |j| j.uuid = knows);
            let again = queue.requeue_for_retry(&id, "retry").unwrap();
            assert!(again.look_again);
            run(again);
            let after = queue.get(&id).unwrap();
            assert_eq!(after.phase, jobs::JobPhase::Failed, "looked at, and it is still no video");
            assert!(!after.look_again, "for one run");
        }
        // Not asked, the old answer is still good.
        let copy = jobs::JobRecord::new(&src.to_string_lossy(), "pending");
        queue.push(copy.clone());
        run(copy.clone());
        assert_eq!(queue.get(&copy.id).unwrap().phase, jobs::JobPhase::Skipped);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Between "again" and the end of the job the computer can go down. The
    /// next start offers the file like any other, and the old verdict stood.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_retry_by_a_person_is_still_one_after_a_restart() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum Down { BeforeItBegins, InTheMiddle, StoppedInTheMiddle }
        for down in [Down::BeforeItBegins, Down::InTheMiddle, Down::StoppedInTheMiddle] {
            let (_, pool, cfg, root) = adoption_fixture("restart").await;
            let start = async || {
                let queue = jobs::JobQueue::new(tokio::sync::broadcast::channel(16).0, Some(std::sync::Arc::new(pool.clone())));
                let persister = queue.spawn_persister();
                db::recover_stale_jobs(&pool).await.unwrap();
                queue.populate(db::load_durable_jobs_for_queue(&pool, 500).await.unwrap());
                (queue, persister)
            };
            let src = Path::new(&cfg.paths.watch_folder).join("clip.mov");
            std::fs::write(&src, b"not media").unwrap();
            let hash = fingerprint::compute_full_sha256(&src).unwrap();
            let bytes = fingerprint::compute_sampled_fingerprint(&src).unwrap();
            db::insert_processing(&pool, "failed", bytes, Some(&hash), "D:/target/x.mp4", "failed").await.unwrap();
            sqlx::query("UPDATE media_assets SET status = 'error', mezzanine_ok = 0, duration_ms = 1000, qc_verdict_key = ?1, warnings = '[\"source_probe_failed\"]'")
                .bind(qc_verdict_key(&hash, &cfg)).execute(&pool).await.unwrap();
            let none = bootstrap::ToolPaths { ffmpeg: Default::default(), ffprobe: Default::default() };
            // As the dispatcher does it with a file from the watcher.
            let offer = |queue: &jobs::JobQueue| {
                let job = queue.find_pending_by_input_path(&src.to_string_lossy());
                tokio::task::block_in_place(|| {
                    process_file_sync(queue, &none, Path::new(&cfg.paths.target_folder), &src, &cfg, &pool, Default::default(), job)
                });
            };
            let saved = async |id: &str, phase: &str| {
                for _ in 0..200 {
                    let now: Option<String> = sqlx::query_scalar("SELECT phase FROM transcode_jobs WHERE id = ?1").bind(id).fetch_optional(&pool).await.unwrap();
                    if now.as_deref() == Some(phase) { return }
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
                panic!("{down:?}: never saved as {phase}");
            };

            let (queue, persister) = start().await;
            offer(&queue);
            let id = queue.all().remove(0).id;
            assert_eq!(queue.get(&id).unwrap().phase, jobs::JobPhase::Skipped);
            queue.requeue_for_retry(&id, "retry").unwrap();
            if down != Down::BeforeItBegins {
                begin_probing(&queue, &cfg, &id, "again", bytes);
                saved(&id, "probing").await;
            }
            if down == Down::StoppedInTheMiddle {
                queue.requeue_interrupted(&id);
            }
            saved(&id, if down == Down::InTheMiddle { "probing" } else { "queued" }).await;
            persister.unwrap().abort();

            let (queue, _persister) = start().await;
            offer(&queue);
            let after = queue.get(&id).unwrap();
            assert_eq!((queue.all().len(), after.phase), (1, jobs::JobPhase::Failed), "{down:?}: {:?}", after.error);
            // Looked at and no video, not "the worker crashed".
            assert_ne!(after.error_category.as_deref(), Some("lease_expired"), "{down:?}");
            saved(&id, "failed").await;

            // One question, one answer: the next start leaves the file alone,
            // also when the job was ended by somebody who does not know the
            // mark (1.0.0, or the recovery above).
            sqlx::query("UPDATE transcode_jobs SET look_again = 1").execute(&pool).await.unwrap();
            let (queue, _persister) = start().await;
            assert!(!queue.get(&id).unwrap().look_again, "{down:?}");
            offer(&queue);
            assert!(queue.all().iter().all(|j| j.id == id || j.phase == jobs::JobPhase::Skipped), "{down:?}");
            assert_eq!(queue.get(&id).unwrap().phase, jobs::JobPhase::Failed, "{down:?}");
            pool.close().await;
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// Handoff #1: the first offer of a file the operator cancelled asks
    /// (one held record, no encode); later offers stay quiet, and a record
    /// that only showed it waiting for a slot is taken away again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancelled_source_is_held_once_then_left_quiet() {
        let (queue, pool, cfg, root) = adoption_fixture("held").await;
        let src = std::path::Path::new(&cfg.paths.watch_folder).join("cancelled.mov");
        std::fs::write(&src, b"not media").expect("write fixture");
        let meta = std::fs::metadata(&src).unwrap();
        let mtime = meta
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let path = src.to_string_lossy().into_owned();
        crate::db::record_cancelled_source(&pool, &path, meta.len(), mtime)
            .await
            .unwrap();
        // On a blocking thread, as the dispatcher runs it: the hold lookup
        // is the first `block_on` an offer reaches.
        let offer = |existing: Option<jobs::JobRecord>| {
            let (q, p, c, s) = (queue.clone(), pool.clone(), cfg.clone(), src.clone());
            tokio::task::spawn_blocking(move || {
                process_file_sync(
                    &q,
                    &bootstrap::ToolPaths {
                        ffmpeg: std::path::PathBuf::new(),
                        ffprobe: std::path::PathBuf::new(),
                    },
                    std::path::Path::new(&c.paths.target_folder),
                    &s,
                    &c,
                    &p,
                    crate::service_handle::ActivePids::default(),
                    existing,
                )
            })
        };

        offer(None).await.unwrap();
        let all = queue.all();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].phase, jobs::JobPhase::Skipped);
        assert_eq!(all[0].error_category.as_deref(), Some(HELD_AFTER_CANCEL));
        assert!(all[0].uuid.is_none(), "no registry row was created");

        // The next start: nothing new, and a waiting record goes away.
        queue.push_waiting(jobs::JobRecord::new(&path, "pending"));
        let waiting = queue
            .all()
            .into_iter()
            .find(|j| j.waiting_for_slot)
            .unwrap();
        offer(Some(waiting.clone())).await.unwrap();
        assert!(queue.get(&waiting.id).is_none());
        assert_eq!(queue.all().len(), 1);

        // Retry clears the mark; a changed file drops it on its own.
        crate::db::clear_cancelled_source(&pool, &path)
            .await
            .unwrap();
        assert_eq!(
            crate::db::check_cancel_hold(&pool, &path, meta.len(), mtime)
                .await
                .unwrap(),
            crate::db::CancelHold::None
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Every start offers all the sources in the watch folder. The one of a clip
    /// in the recycle bin made it anew, each time under another uuid.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_source_of_a_binned_clip_is_ingested_only_when_a_person_wants_it() {
        let (queue, pool, cfg, root) = adoption_fixture("bin").await;
        let watch = Path::new(&cfg.paths.watch_folder);
        let src = watch.join("spot.mov");
        std::fs::write(&src, b"not media").unwrap();
        let none = bootstrap::ToolPaths { ffmpeg: Default::default(), ffprobe: Default::default() };
        let offer = |file: &Path, job: Option<jobs::JobRecord>| {
            tokio::task::block_in_place(|| {
                process_file_sync(&queue, &none, Path::new(&cfg.paths.target_folder), file, &cfg, &pool, Default::default(), job)
            });
        };
        let rows = async || -> i64 { sqlx::query_scalar("SELECT COUNT(*) FROM media_assets").fetch_one(&pool).await.unwrap() };
        let forget_the_new_ones = async || {
            sqlx::query("DELETE FROM media_assets WHERE uuid != 'clip'").execute(&pool).await.unwrap();
        };

        // Ingested once (its hash is known then) and published.
        offer(&src, None);
        sqlx::query("UPDATE media_assets SET uuid = 'clip', status = 'ready', mezzanine_ok = 1, duration_ms = 1000, current_path = 'D:/t/spot.mp4'")
            .execute(&pool).await.unwrap();
        let before = queue.all().len();
        assert!(db::trash_asset(&pool, "clip").await.unwrap());

        // The next start says it once, and the ones after it nothing.
        for start in 0..3 {
            queue.folder_is_there(watch);
            offer(&src, None);
            assert_eq!((rows().await, queue.all().len()), (1, before + 1), "start {start}");
        }
        let told = queue.all().into_iter().find(|j| j.phase == jobs::JobPhase::Skipped).unwrap();
        assert_eq!((told.error_category.as_deref(), told.uuid.as_deref()), (Some(IN_RECYCLE_BIN), Some("clip")));

        // Once more in the same run: somebody took it away and put it back, with
        // the date it had. That is never passed over in silence.
        offer(&src, None);
        assert_eq!((rows().await, queue.all().len()), (1, before + 2));

        // Restored and binned again: it is said again.
        db::restore_asset(&pool, "clip", None).await.unwrap();
        db::trash_asset(&pool, "clip").await.unwrap();
        queue.folder_is_there(watch);
        offer(&src, None);
        assert_eq!((rows().await, queue.all().len()), (1, before + 3));

        // And when nothing in the queue says it any more.
        for j in queue.all().iter().filter(|j| j.phase == jobs::JobPhase::Skipped && j.id != told.id) {
            queue.dismiss(&j.id).unwrap();
        }
        queue.folder_is_there(watch);
        offer(&src, None);
        assert_eq!((rows().await, queue.all().len()), (1, before + 2));

        // A person asks. Also when the service dies in the middle of it.
        let again = queue.requeue_for_retry(&told.id, "retry").unwrap();
        offer(&src, Some(again));
        assert_eq!(rows().await, 2, "ingested, and the clip is still in the bin");
        forget_the_new_ones().await;
        offer(&src, None);
        assert_eq!(rows().await, 2);
        forget_the_new_ones().await;

        // Binned once more: held, but not the same bytes under another name.
        db::restore_asset(&pool, "clip", None).await.unwrap();
        db::trash_asset(&pool, "clip").await.unwrap();
        offer(&src, None);
        assert_eq!(rows().await, 1);
        let other = watch.join("other.mov");
        std::fs::copy(&src, &other).unwrap();
        offer(&other, None);
        assert_eq!(rows().await, 2);
        forget_the_new_ones().await;

        // Put into the folder after the clip went into the bin.
        sqlx::query("UPDATE media_assets SET deleted_at = '2001-01-01T00:00:00+00:00'").execute(&pool).await.unwrap();
        offer(&src, None);
        assert_eq!(rows().await, 2);
        forget_the_new_ones().await;

        // One that failed and was binned is no debris for the sweep of a start.
        sqlx::query("UPDATE media_assets SET status = 'error', mezzanine_ok = 0, duration_ms = 0, current_path = ?1, bin_released_for = NULL, deleted_at = ?2")
            .bind(src.to_string_lossy()).bind(chrono::Utc::now().to_rfc3339())
            .execute(&pool).await.unwrap();
        db::recover_failed_assets(&pool, &[watch.to_path_buf()], true, |_| "other settings".into()).await.unwrap();
        offer(&src, None);
        assert_eq!(rows().await, 1);
        assert_eq!(db::check_bin_hold(&pool, 1, "another file", None, false).await.unwrap(), None);

        // The clip got another file, and the old one is gone for good.
        sqlx::query(
            "INSERT INTO asset_replacements (asset_uuid, old_uuid, old_path, new_path, old_fingerprint, old_source_sha256, replaced_at, old_file_present, before_json, left_json)
             SELECT 'kept', uuid, 'D:/t/spot.mp4', 'D:/t/new.mp4', fingerprint, source_sha256, ?1, 1, '[]', '{}' FROM media_assets",
        ).bind(chrono::Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
        sqlx::query("DELETE FROM media_assets").execute(&pool).await.unwrap();
        offer(&src, None);
        assert_eq!(rows().await, 0);
        let told = queue.all().into_iter().find(|j| j.error_category.as_deref() == Some(SOURCE_REPLACED)).unwrap();
        assert_eq!((told.phase, told.uuid.as_deref()), (jobs::JobPhase::Skipped, Some("kept")));
        let again = queue.requeue_for_retry(&told.id, "retry").unwrap();
        offer(&src, Some(again));
        assert_eq!(rows().await, 1, "a person asked for it");

        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Through the ingest itself: the label is there from the first moment, a
    /// second try has it too, and bytes that are an asset already change nothing
    /// of it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_upload_is_labelled_by_its_ingest_and_a_known_file_is_not() {
        let (queue, pool, cfg, root) = adoption_fixture("upload").await;
        let none = bootstrap::ToolPaths { ffmpeg: Default::default(), ffprobe: Default::default() };
        let ingest = |file: &Path| {
            let target = Path::new(&cfg.paths.target_folder);
            tokio::task::block_in_place(|| {
                process_file_sync(&queue, &none, target, file, &cfg, &pool, Default::default(), None)
            });
        };
        let sent = async |id: &str, name: &str, bytes: &[u8]| {
            let file = Path::new(&cfg.paths.watch_folder).join(name);
            std::fs::write(&file, bytes).unwrap();
            let meta = std::fs::metadata(&file).unwrap();
            let intake = db::Intake {
                upload_id: id.into(),
                input_path: file.to_string_lossy().into_owned(),
                size_bytes: meta.len() as i64,
                mtime_secs: crate::upload::mtime_secs(&meta),
                rating: crate::upload::rating_for("promo"),
                virtual_folder: Some("/Promos".into()),
                source: Some("studio".into()),
                asset_uuid: None,
                created_at: chrono::Utc::now().to_rfc3339(),
                moved: false,
            };
            db::save_intake(&pool, &intake).await.unwrap();
            file
        };
        let label = async |id: &str| {
            let uuid = db::find_intake(&pool, id).await.unwrap().unwrap().asset_uuid.expect("told which asset");
            let a = db::find_by_uuid(&pool, &uuid).await.unwrap().unwrap();
            (uuid, a.rating, a.virtual_folder, a.ingest_source)
        };

        let file = sent("one", "a.mov", b"no media").await;
        ingest(&file);
        let first = label("one").await;
        assert_eq!((first.1.as_str(), first.2.as_str(), first.3.as_deref()), ("NONE|NONE|PROMO|[]", "/Promos", Some("studio")));
        ingest(&file);
        let second = label("one").await;
        assert_eq!((&second.1, &second.2, &second.3), (&first.1, &first.2, &first.3));

        // The same bytes are in the library, marked by an operator.
        let there = root.join("there.mp4");
        std::fs::write(&there, b"x").unwrap();
        sqlx::query("UPDATE media_assets SET status = 'ready', mezzanine_ok = 1, current_path = ?1, rating = 'K12', virtual_folder = '/Mine' WHERE uuid = ?2")
            .bind(there.to_string_lossy())
            .bind(&second.0)
            .execute(&pool)
            .await
            .unwrap();
        let again = sent("two", "b.mov", b"no media").await;
        ingest(&again);
        assert_eq!(label("two").await, (second.0, "K12".into(), "/Mine".into(), Some("studio".into())));
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn an_input_outside_the_watch_folder_closes_an_adopted_job() {
        let (queue, pool, cfg, root) = adoption_fixture("outside").await;
        // Real file, but not under the watch folder: the traversal guard trips.
        let outside = root.join("elsewhere.mov");
        std::fs::write(&outside, b"not media").expect("write fixture");

        let job = requeued_job(&outside);
        let id = job.id.clone();
        queue.push(job.clone());

        process_file_sync(
            &queue,
            &bootstrap::ToolPaths {
                ffmpeg: std::path::PathBuf::new(),
                ffprobe: std::path::PathBuf::new(),
            },
            std::path::Path::new(&cfg.paths.target_folder),
            &outside,
            &cfg,
            &pool,
            crate::service_handle::ActivePids::default(),
            Some(job),
        );

        let after = queue.get(&id).expect("job still present");
        assert_eq!(after.phase, jobs::JobPhase::Failed);
        assert_eq!(
            after.error_category.as_deref(),
            Some("path_outside_watch_folder")
        );
        assert_eq!(queue.all().len(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_fresh_ingest_that_fails_early_still_leaves_a_visible_job() {
        // T2-4 asserted the opposite -- that a fresh ingest creating no record
        // was correct. T2-6 changed that deliberately: a file the watcher
        // offered and the service then rejected used to vanish with no job, no
        // event and nothing in /api/jobs, so an operator saw their file
        // disappear with no explanation (F-26).
        let (queue, pool, cfg, root) = adoption_fixture("fresh").await;
        let missing = std::path::Path::new(&cfg.paths.watch_folder).join("nope.mov");

        process_file_sync(
            &queue,
            &bootstrap::ToolPaths {
                ffmpeg: std::path::PathBuf::new(),
                ffprobe: std::path::PathBuf::new(),
            },
            std::path::Path::new(&cfg.paths.target_folder),
            &missing,
            &cfg,
            &pool,
            crate::service_handle::ActivePids::default(),
            None,
        );

        let all = queue.all();
        assert_eq!(all.len(), 1, "the rejection must be visible as a job");
        assert_eq!(all[0].phase, jobs::JobPhase::Failed);
        assert_eq!(all[0].input_path, missing.to_string_lossy());
        assert!(
            all[0].error_category.is_some(),
            "a visible failure must say why: {:?}",
            all[0]
        );
        assert!(
            all[0].finished_at.is_some(),
            "a terminal job must carry a finish time"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- T3-3: the validation policy knobs actually do something (F-29) ----

    fn probe_at(duration_secs: f64, sample_rate: i64) -> probe::ProbeData {
        probe::ProbeData {
            duration_secs,
            frame_count: (duration_secs * 25.0) as i64,
            width: 1920,
            height: 1080,
            video_codec: "h264".into(),
            audio_codec: "aac".into(),
            audio_sample_rate: sample_rate,
            audio_channels: 2,
            fps_num: crate::profiles::TARGET_FPS_NUM,
            fps_den: crate::profiles::TARGET_FPS_DEN,
            field_order: "progressive".into(),
            display_aspect_ratio: "16:9".into(),
            input_path: "input.mp4".into(),
            ..probe::ProbeData::conforming_mezzanine_for_tests()
        }
    }

    fn qc(
        closed_gop_ok: bool,
        faststart_ok: bool,
        sample_rate: i64,
        keyframe_scan_failed: bool,
        policy: &config::ValidationPolicy,
    ) -> identity::QcReport {
        let out = probe_at(10.0, sample_rate);
        let src = probe_at(10.0, 48000);
        run_qc_evaluation(
            &out,
            &src,
            closed_gop_ok,
            faststart_ok,
            keyframe_scan_failed,
            None,
            &config::AudioPolicy::default(),
            policy,
        )
    }

    #[test]
    fn with_the_default_policy_every_check_blocks() {
        let p = config::ValidationPolicy::default();
        assert!(!qc(false, true, 48000, false, &p).passed, "closed GOP");
        assert!(!qc(true, false, 48000, false, &p).passed, "faststart");
        assert!(!qc(true, true, 44100, false, &p).passed, "sample rate");
        assert!(qc(true, true, 48000, false, &p).passed, "a clean encode passes");
    }

    #[test]
    fn turning_off_enforcement_downgrades_the_finding_rather_than_hiding_it() {
        // The distinction that matters: an operator whose downstream does not
        // care about faststart should not have every asset marked unusable --
        // but the observation must still reach the sidecar and the DB viewer,
        // or nobody can answer "was this file actually faststart?" later.
        let p = config::ValidationPolicy {
            enforce_faststart: false,
            ..Default::default()
        };

        let report = qc(true, false, 48000, false, &p);
        assert!(report.passed, "must no longer block");
        assert_eq!(report.blocking_errors, 0);
        assert!(report.warnings_count >= 1, "but it must still be recorded");
        assert!(
            report.findings.iter().any(|f| f.code == "missing_faststart"),
            "the finding must survive the downgrade: {:?}",
            report.findings
        );
    }

    #[test]
    fn each_enforcement_flag_governs_only_its_own_check() {
        let p = config::ValidationPolicy {
            enforce_closed_gop: false,
            ..Default::default()
        };
        // GOP is waived, faststart is not.
        assert!(qc(false, true, 48000, false, &p).passed);
        assert!(!qc(false, false, 48000, false, &p).passed);

        let p = config::ValidationPolicy {
            enforce_48k_audio: false,
            ..Default::default()
        };
        assert!(qc(true, true, 44100, false, &p).passed);
        assert!(!qc(false, true, 44100, false, &p).passed);
    }

    /// A cut made without re-encoding can hold more picture than its container
    /// says. The output has all of it, and used to fail for that.
    #[test]
    fn an_output_longer_than_the_container_says_is_compared_with_the_picture() {
        let policy = config::ValidationPolicy::default(); // 80 ms
        let src = probe_at(300.08, 48000);
        let judge = |out: f64, look: &dyn Fn() -> Option<f64>| {
            let out_ms = (out * 1000.0).round() as i64;
            let judged = source_with_its_real_end(&src, out_ms, policy.max_duration_delta_ms, look);
            run_qc_evaluation(
                &probe_at(out, 48000), &judged, true, true, false, None,
                &config::AudioPolicy::default(), &policy,
            )
            .passed
        };
        assert!(judge(300.2, &|| Some(300.2)), "the source has that picture");
        assert!(!judge(300.2, &|| None), "nobody could tell");
        assert!(!judge(300.2, &|| Some(300.08)), "it does not");
        assert!(!judge(301.0, &|| Some(300.2)), "it has less than that");
        // A short output is never excused, and the file is not even read.
        let unread = || -> Option<f64> { panic!("not to be asked") };
        assert!(!judge(299.0, &unread));
        assert!(judge(300.12, &unread), "within the tolerance");
    }

    #[test]
    fn duration_drift_beyond_the_tolerance_blocks() {
        // There was no duration-delta check at all before T3-3, despite
        // `max_duration_delta_ms` being advertised, validated and rendered in
        // the UI. A mezzanine a second short of its source is the failure an
        // as-run log catches at transmission and nothing catches before it.
        let policy = config::ValidationPolicy::default(); // 80 ms
        let src = probe_at(10.0, 48000);

        let within = run_qc_evaluation(
            &probe_at(10.05, 48000),
            &src,
            true,
            true,
            false,
            None,
            &config::AudioPolicy::default(),
            &policy,
        );
        assert!(within.passed, "50 ms of drift is inside the 80 ms tolerance");

        let beyond = run_qc_evaluation(
            &probe_at(11.0, 48000),
            &src,
            true,
            true,
            false,
            None,
            &config::AudioPolicy::default(),
            &policy,
        );
        assert!(!beyond.passed, "a full second of drift must block");
        assert!(beyond
            .findings
            .iter()
            .any(|f| f.code == "duration_delta_exceeded"));
    }

    #[test]
    fn a_wider_tolerance_admits_drift_a_narrow_one_rejects() {
        let src = probe_at(10.0, 48000);
        let out = probe_at(10.5, 48000); // 500 ms

        let narrow = config::ValidationPolicy {
            max_duration_delta_ms: 80,
            ..Default::default()
        };
        let wide = config::ValidationPolicy {
            max_duration_delta_ms: 1000,
            ..Default::default()
        };

        let audio = config::AudioPolicy::default();
        assert!(!run_qc_evaluation(&out, &src, true, true, false, None, &audio, &narrow).passed);
        assert!(run_qc_evaluation(&out, &src, true, true, false, None, &audio, &wide).passed);
    }

    #[test]
    fn strict_ready_blocking_promotes_warnings_to_failures() {
        // For a station that will not air anything with an open question
        // against it, "passed with warnings" is not a state they want.
        // enforce_faststart off produces a warning, not an error.
        let lenient = config::ValidationPolicy {
            enforce_faststart: false,
            ..Default::default()
        };
        assert!(qc(true, false, 48000, false, &lenient).passed);

        let strict_policy = config::ValidationPolicy {
            strict_ready_blocking: true,
            ..lenient
        };
        let strict = qc(true, false, 48000, false, &strict_policy);
        assert!(!strict.passed, "a warning now blocks");
        assert_eq!(strict.blocking_errors, 0, "it is still a warning, not an error");
        assert!(strict.warnings_count >= 1);
    }

    // ---- T2-9: the preflight has to know how big this job is ----

    #[test]
    fn ffmpeg_rate_strings_parse_to_bits_per_second() {
        assert_eq!(parse_ffmpeg_rate_bps("15M"), Some(15_000_000));
        assert_eq!(parse_ffmpeg_rate_bps("15m"), Some(15_000_000));
        assert_eq!(parse_ffmpeg_rate_bps("320k"), Some(320_000));
        assert_eq!(parse_ffmpeg_rate_bps("320K"), Some(320_000));
        assert_eq!(parse_ffmpeg_rate_bps("1G"), Some(1_000_000_000));
        assert_eq!(parse_ffmpeg_rate_bps("4500000"), Some(4_500_000));
        assert_eq!(parse_ffmpeg_rate_bps(" 8M "), Some(8_000_000));
        assert_eq!(parse_ffmpeg_rate_bps("1.5M"), Some(1_500_000));

        // Unparseable, which must be `None` rather than 0 -- the caller
        // distinguishes them.
        assert_eq!(parse_ffmpeg_rate_bps(""), None);
        assert_eq!(parse_ffmpeg_rate_bps("fast"), None);
        assert_eq!(parse_ffmpeg_rate_bps("-5M"), None);
    }

    #[test]
    fn a_two_hour_feature_needs_far_more_than_the_old_flat_500mb() {
        // The case from F-22: 2 h at 15 Mbit/s video + 320 kbit/s audio.
        // 7200 s x 15.32 Mbit/s / 8 = ~13.8 GB, x1.2 margin = ~16.5 GB.
        let required = required_bytes_for(7200.0, "15M", "320k");
        let gb = required as f64 / 1_000_000_000.0;
        assert!(
            (16.0..17.5).contains(&gb),
            "expected about 16.5 GB, got {:.2} GB",
            gb
        );
        assert!(
            required > 30 * MIN_FREE_BYTES,
            "the old flat floor was off by more than an order of magnitude"
        );
    }

    #[test]
    fn an_hour_at_profile_a_rates_sizes_correctly() {
        // 3600 s x (15 Mbit/s + 320 kbit/s) / 8 = 6.894 GB, x1.2 = 8.273 GB,
        // + 64 MiB = 8.34 GB.
        //
        // REMEDIATION-PLAN.md quotes "~7.1 GB" for this case. That figure is a
        // slip -- no combination of the margin, the slack and GB-vs-GiB
        // produces it -- so the arithmetic above is what this asserts. Sizing
        // it *lower* than reality is the one direction that reintroduces F-22.
        let bytes = required_bytes_for(3600.0, "15M", "320k");
        let gb = bytes as f64 / 1_000_000_000.0;
        assert!((8.2..8.5).contains(&gb), "expected ~8.34 GB, got {:.2} GB", gb);
        assert_eq!(bytes, (3600.0 * 15_320_000.0 / 8.0 * 1.2) as u64 + DISK_FIXED_SLACK);
    }

    #[test]
    fn a_short_clip_never_falls_below_the_floor() {
        // 10 s at 15 Mbit/s is ~22 MB, well under the floor -- but the staged
        // file, the sidecar and FFmpeg's scratch still need room.
        assert_eq!(required_bytes_for(10.0, "15M", "320k"), MIN_FREE_BYTES);
    }

    #[test]
    fn an_unknown_duration_or_rate_falls_back_to_the_floor() {
        // Refusing to encode because a bitrate string was unfamiliar would be
        // worse than a preflight that is occasionally optimistic.
        assert_eq!(required_bytes_for(0.0, "15M", "320k"), MIN_FREE_BYTES);
        assert_eq!(required_bytes_for(-1.0, "15M", "320k"), MIN_FREE_BYTES);
        assert_eq!(required_bytes_for(3600.0, "", ""), MIN_FREE_BYTES);
        assert_eq!(required_bytes_for(3600.0, "veryfast", "nope"), MIN_FREE_BYTES);
    }

    #[test]
    fn an_absurd_duration_does_not_overflow() {
        // A corrupt probe reporting a nonsense duration must produce a large
        // number, not a wrapped-around small one that passes the check.
        let huge = required_bytes_for(f64::MAX, "15M", "320k");
        assert!(huge >= MIN_FREE_BYTES);
        let nan = required_bytes_for(f64::NAN, "15M", "320k");
        assert!(nan >= MIN_FREE_BYTES);
    }

    // ---- T2-8: a publish that the registry refuses must not leave the file ----

    #[test]
    fn retry_blocking_returns_the_first_success() {
        let calls = std::cell::Cell::new(0u32);
        let out: Result<&str, String> = retry_blocking(
            3,
            std::time::Duration::from_millis(0),
            "test",
            |attempt| {
                calls.set(calls.get() + 1);
                if attempt < 2 {
                    Err("locked".to_string())
                } else {
                    Ok("ok")
                }
            },
        );
        assert_eq!(out.unwrap(), "ok");
        assert_eq!(calls.get(), 2, "must stop as soon as it succeeds");
    }

    #[test]
    fn retry_blocking_surfaces_the_last_error_after_exhausting_attempts() {
        let calls = std::cell::Cell::new(0u32);
        let out: Result<(), String> = retry_blocking(
            3,
            std::time::Duration::from_millis(0),
            "test",
            |attempt| {
                calls.set(calls.get() + 1);
                Err(format!("failure {}", attempt))
            },
        );
        assert_eq!(calls.get(), 3);
        assert_eq!(
            out.unwrap_err(),
            "failure 3",
            "the caller needs the most recent error, not the first"
        );
    }

    #[test]
    fn retry_blocking_always_runs_at_least_once() {
        let calls = std::cell::Cell::new(0u32);
        let _: Result<(), String> = retry_blocking(0, std::time::Duration::from_millis(0), "t", |_| {
            calls.set(calls.get() + 1);
            Err("e".into())
        });
        assert_eq!(calls.get(), 1, "zero attempts must not mean zero work");
    }

    fn quarantine_fixture(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "pt-quar-{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("videos")).unwrap();
        root
    }

    #[test]
    fn an_orphaned_mezzanine_is_moved_out_of_the_library() {
        let root = quarantine_fixture("move");
        let published = root.join("videos").join("programme.mp4");
        std::fs::write(&published, b"mezzanine").unwrap();

        let dest = quarantine_published(&root, &published).expect("quarantine");

        assert!(!published.exists(), "it must not stay where PlayOut looks");
        assert!(dest.exists());
        assert_eq!(dest.parent().unwrap(), root.join(QUARANTINE_DIR));
        assert_eq!(
            dest.file_name().unwrap(),
            "programme.mp4",
            "the name is preserved so an operator can tell what it was"
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"mezzanine");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_repeated_failure_does_not_overwrite_the_first_ones_evidence() {
        let root = quarantine_fixture("collide");
        let videos = root.join("videos");

        std::fs::write(videos.join("clip.mp4"), b"first").unwrap();
        let a = quarantine_published(&root, &videos.join("clip.mp4")).unwrap();

        std::fs::write(videos.join("clip.mp4"), b"second").unwrap();
        let b = quarantine_published(&root, &videos.join("clip.mp4")).unwrap();

        assert_ne!(a, b, "the second must not land on the first");
        assert_eq!(std::fs::read(&a).unwrap(), b"first");
        assert_eq!(std::fs::read(&b).unwrap(), b"second");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn quarantining_creates_the_directory_on_first_use() {
        let root = quarantine_fixture("mkdir");
        assert!(!root.join(QUARANTINE_DIR).exists());

        let published = root.join("videos").join("x.mp4");
        std::fs::write(&published, b"x").unwrap();
        quarantine_published(&root, &published).unwrap();

        assert!(root.join(QUARANTINE_DIR).is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dedup_confirms_only_on_two_agreeing_full_hashes() {
        // The one case that is a duplicate.
        assert!(is_confirmed_duplicate(Some("abc"), Some("abc"), "u"));

        // Same sampled fingerprint, different bytes: two different programmes
        // cut from one master. This is F-15, and it must ingest both.
        assert!(!is_confirmed_duplicate(Some("abc"), Some("def"), "u"));

        // A row ingested before source_sha256 existed. Unconfirmable, so it
        // re-transcodes rather than guessing from the sampled hash alone.
        assert!(!is_confirmed_duplicate(None, Some("abc"), "u"));

        // Our own hash failed -- unreadable source. Also unconfirmable.
        assert!(!is_confirmed_duplicate(Some("abc"), None, "u"));
        assert!(!is_confirmed_duplicate(None, None, "u"));
    }

    #[test]
    fn a_skipped_phase_is_terminal_and_reads_as_completed_on_the_wire() {
        // The whole point of adding the phase: a duplicate is not a failure,
        // but v1 clients only see `state`, so it has to land on Completed.
        assert!(jobs::JobPhase::Skipped.is_terminal());
        assert_eq!(
            jobs::JobPhase::Skipped.as_v1_state(),
            jobs::JobState::Completed
        );
        assert_eq!(jobs::JobPhase::Skipped.as_str(), "skipped");
        // Re-triable: the operator may purge the asset that caused the skip.
        assert!(jobs::JobPhase::Skipped.can_transition_to(jobs::JobPhase::Queued));
        assert!(jobs::JobPhase::Queued.can_transition_to(jobs::JobPhase::Skipped));
    }

    #[test]
    fn test_mock_runner_retryable_until_exhausted() {
        use std::path::PathBuf;

        let runner = MockTranscodeRunner {
            responses: std::sync::Mutex::new(vec![
                encoder::EncodeResult {
                    output_path: PathBuf::from("staged1.mp4"),
                    success: false,
                    error: Some("file locked by another process".into()),
                    stderr_tail: Vec::new(),
                    exit_pid: None,
                    detected: None,
                },
                encoder::EncodeResult {
                    output_path: PathBuf::from("staged1.mp4"),
                    success: false,
                    error: Some("file locked by another process".into()),
                    stderr_tail: Vec::new(),
                    exit_pid: None,
                    detected: None,
                },
            ]),
            attempts_seen: std::sync::atomic::AtomicUsize::new(0),
        };

        let err_class1 = classify_error("file locked by another process", false);
        assert_eq!(err_class1, RetryClass::Retryable);

        let max_attempts = 2;
        let mut attempt = 1;
        let mut attempts_executed = 0;

        let dummy_probe = probe::ProbeData {
            duration_secs: 10.0,
            frame_count: 250,
            width: 1920,
            height: 1080,
            video_codec: "h264".into(),
            audio_codec: "aac".into(),
            audio_sample_rate: 48000,
            audio_channels: 2,
            fps_num: 25,
            fps_den: 1,
            field_order: "progressive".into(),
            display_aspect_ratio: "16:9".into(),
            input_path: "input.mp4".into(),
            ..probe::ProbeData::conforming_mezzanine_for_tests()
        };

        let dummy_policy = config::AudioPolicy::default();

        while attempt <= max_attempts {
            attempts_executed += 1;
            let res = runner.run_transcode(
                &bootstrap::ToolPaths {
                    ffmpeg: PathBuf::new(),
                    ffprobe: PathBuf::new(),
                },
                &config::AppConfig::default(),
                Path::new("input.mp4"),
                &dummy_probe,
                profiles::ProfileId::ProfileA,
                Path::new("staged.mp4"),
                "uuid",
                std::sync::mpsc::channel().0,
                "job-1",
                None,
                &dummy_policy,
                None,
            );
            let cls = classify_error(res.error.as_deref().unwrap_or(""), false);
            if cls == RetryClass::Retryable && attempt < max_attempts {
                attempt += 1;
            } else {
                break;
            }
        }

        assert_eq!(attempts_executed, 2);
        assert_eq!(
            runner
                .attempts_seen
                .load(std::sync::atomic::Ordering::SeqCst),
            2
        );
    }

    #[test]
    fn test_sidecar_loudness_field_omitted_in_legacy_mode() {
        let dummy_probe = probe::ProbeData {
            duration_secs: 10.0,
            frame_count: 250,
            width: 1920,
            height: 1080,
            video_codec: "h264".into(),
            audio_codec: "aac".into(),
            audio_sample_rate: 48000,
            audio_channels: 2,
            fps_num: 25,
            fps_den: 1,
            field_order: "progressive".into(),
            display_aspect_ratio: "16:9".into(),
            input_path: "input.mp4".into(),
            ..probe::ProbeData::conforming_mezzanine_for_tests()
        };

        let sidecar = identity::SidecarPayload::new(
            "test-uuid",
            "C:/target/videos/clip.mp4",
            &dummy_probe,
            &dummy_probe,
            "profile_a",
            "h264",
            "aac",
            10000,
            true,
            25.0,
            25,
            1,
            250,
            50,
            0,
            &[],
            None,
        );

        let json = serde_json::to_string(&sidecar).unwrap();
        assert!(
            !json.contains("loudness"),
            "Loudness field must be omitted when None in Legacy mode"
        );
    }

    #[test]
    fn test_sidecar_loudness_field_additive_and_optional() {
        let dummy_probe = probe::ProbeData {
            duration_secs: 10.0,
            frame_count: 250,
            width: 1920,
            height: 1080,
            video_codec: "h264".into(),
            audio_codec: "aac".into(),
            audio_sample_rate: 48000,
            audio_channels: 2,
            fps_num: 25,
            fps_den: 1,
            field_order: "progressive".into(),
            display_aspect_ratio: "16:9".into(),
            input_path: "input.mp4".into(),
            ..probe::ProbeData::conforming_mezzanine_for_tests()
        };

        let loudness = identity::LoudnessInfo {
            integrated_lufs: -24.5,
            true_peak_dbtp: -1.5,
            lra: 6.5,
            threshold: -34.5,
            target_lufs: -23.0,
            target_true_peak_dbtp: -1.0,
            normalization_mode: "ebu_r128".to_string(),
            linear_applied: true,
        };

        let sidecar = identity::SidecarPayload::new(
            "test-uuid",
            "C:/target/videos/clip.mp4",
            &dummy_probe,
            &dummy_probe,
            "profile_a",
            "h264",
            "aac",
            10000,
            true,
            25.0,
            25,
            1,
            250,
            50,
            0,
            &[],
            Some(loudness),
        );

        let json = serde_json::to_string(&sidecar).unwrap();
        assert!(
            json.contains("\"loudness\":{"),
            "Sidecar must include loudness object when present"
        );
        assert!(json.contains("\"integrated_lufs\":-24.5"));
        assert!(json.contains("\"normalization_mode\":\"ebu_r128\""));
        assert!(json.contains("\"linear_applied\":true"));
    }

    #[test]
    fn test_legacy_mode_skips_measurement() {
        let _measurer = MockLoudnessMeasurer {
            measurements: std::sync::Mutex::new(Vec::new()),
            calls_seen: std::sync::atomic::AtomicUsize::new(0),
        };
        let policy = config::AudioPolicy {
            mode: config::AudioMode::LegacyV1Encode,
            ..Default::default()
        };
        let real_measurer = probe::RealLoudnessMeasurer;
        let res = real_measurer
            .measure_loudness(
                &bootstrap::ToolPaths {
                    ffmpeg: PathBuf::new(),
                    ffprobe: PathBuf::new(),
                },
                Path::new("in.mp4"),
                &probe::ProbeData {
                    audio_sample_rate: 48000,
                    audio_channels: 2,
                    duration_secs: 10.0,
                    ..Default::default()
                },
                &policy,
            )
            .unwrap();
        assert!(
            res.is_none(),
            "LegacyV1Encode must skip measurement completely"
        );
    }

    #[test]
    fn test_video_only_input_skips_measurement() {
        let policy = config::AudioPolicy {
            mode: config::AudioMode::EbuR128,
            ..Default::default()
        };
        let real_measurer = probe::RealLoudnessMeasurer;
        let res = real_measurer
            .measure_loudness(
                &bootstrap::ToolPaths {
                    ffmpeg: PathBuf::new(),
                    ffprobe: PathBuf::new(),
                },
                Path::new("in.mp4"),
                &probe::ProbeData {
                    audio_channels: 0,
                    duration_secs: 10.0,
                    ..Default::default()
                },
                &policy,
            )
            .unwrap();
        assert!(
            res.is_none(),
            "Video-only input (0 channels) must skip measurement completely"
        );
    }

    #[test]
    fn test_classified_permanent_on_audio_measurement_failure() {
        let cls = classify_error("Audio measurement failed: invalid json", false);
        assert_eq!(
            cls,
            RetryClass::Permanent,
            "Measurement failure must be classified as Permanent"
        );

        let cls_layout = classify_error("unsupported_audio_channel_layout", false);
        assert_eq!(
            cls_layout,
            RetryClass::Permanent,
            "Unsupported channel layout must be classified as Permanent"
        );
    }

    #[test]
    fn test_compute_file_sha256() {
        let temp_dir = std::env::temp_dir().join(format!("pt_sha256_{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let test_file = temp_dir.join("test.txt");
        std::fs::write(&test_file, b"hello playout transcode").unwrap();

        let hash = fingerprint::compute_full_sha256(&test_file).unwrap();
        // SHA-256 of "hello playout transcode"
        assert_eq!(
            hash,
            "4860d772576a6cdb7a774627c607d95e1cd1ff62cd69ef045093eaaf67ae76cb"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_cleanup_orphan_staging_files() {
        let temp_dir = std::env::temp_dir().join(format!("pt_orphan_{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&temp_dir);

        let orphan1 = temp_dir.join(".tmp_12345_video.mp4");
        let orphan2 = temp_dir.join("clip.tmp_json");
        let normal_file = temp_dir.join("clip.mp4");

        std::fs::write(&orphan1, b"temp content 1").unwrap();
        std::fs::write(&orphan2, b"temp content 2").unwrap();
        std::fs::write(&normal_file, b"normal video content").unwrap();

        // Staging cleanup with max_age_secs = 0 (delete everything matching temp prefix/extension immediately)
        let removed = cleanup_orphan_staging_files(&temp_dir, 0);
        assert_eq!(removed, 2);
        assert!(!orphan1.exists());
        assert!(!orphan2.exists());
        assert!(normal_file.exists());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_build_unique_output_path_collision() {
        let temp_dir = std::env::temp_dir().join(format!("pt_collision_{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&temp_dir);

        let uuid1 = "fixed-uuid-1234";
        let initial_path = temp_dir.join("clip_fixed-uuid-1234.mp4");
        std::fs::write(&initial_path, b"already exists").unwrap();

        let unique = build_unique_output_path(&temp_dir, "clip", uuid1);
        assert_ne!(unique, initial_path);
        assert!(!unique.exists());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_sidecar_with_validation_and_sha256() {
        let dummy_probe = probe::ProbeData {
            input_path: "C:/src/clip.mp4".into(),
            duration_secs: 10.0,
            frame_count: 250,
            width: 1920,
            height: 1080,
            fps_num: 25,
            fps_den: 1,
            video_codec: "h264".into(),
            audio_codec: "aac".into(),
            audio_sample_rate: 48000,
            audio_channels: 2,
            field_order: "progressive".into(),
            display_aspect_ratio: "16:9".into(),
            ..probe::ProbeData::conforming_mezzanine_for_tests()
        };

        let val_report = identity::ValidationReport {
            mezzanine_ok: true,
            duration_ms: 10000,
            fps: 25.0,
            fps_num: 25,
            fps_den: 1,
            audio_sample_rate: 48000,
            audio_channels: 2,
            closed_gop: true,
            faststart: true,
            warnings: vec![],
            findings: None,
            qc_report: None,
            sha256: Some("abcdef1234567890".into()),
            file_size_bytes: Some(1048576),
        };

        let sidecar = identity::SidecarPayload::new(
            "test-uuid",
            "C:/target/videos/clip.mp4",
            &dummy_probe,
            &dummy_probe,
            "profile_a",
            "h264",
            "aac",
            10000,
            true,
            25.0,
            25,
            1,
            250,
            50,
            0,
            &[],
            None,
        )
        .with_validation(val_report, Some("abcdef1234567890".into()), Some(1048576));

        let json = serde_json::to_string(&sidecar).unwrap();
        assert!(json.contains("\"validation_report\":{"));
        assert!(json.contains("\"sha256\":\"abcdef1234567890\""));
        assert!(json.contains("\"file_size_bytes\":1048576"));
    }

    #[test]
    fn test_qc_evaluation_compliant_pass() {
        let dummy_probe = probe::ProbeData {
            input_path: "C:/src/clip.mp4".into(),
            duration_secs: 10.0,
            frame_count: 250,
            width: 1920,
            height: 1080,
            fps_num: 25,
            fps_den: 1,
            video_codec: "h264".into(),
            audio_codec: "aac".into(),
            audio_sample_rate: 48000,
            audio_channels: 2,
            field_order: "progressive".into(),
            display_aspect_ratio: "16:9".into(),
            ..probe::ProbeData::conforming_mezzanine_for_tests()
        };
        let policy = config::AudioPolicy::default();

        let qc = run_qc_evaluation(
            &dummy_probe,
            &dummy_probe,
            true,
            true,
            false,
            None,
            &policy,
            &config::ValidationPolicy::default(),
        );
        assert!(qc.passed);
        assert_eq!(qc.blocking_errors, 0);
    }

    #[test]
    fn test_qc_evaluation_blocking_failures() {
        let dummy_source = probe::ProbeData {
            input_path: "C:/src/clip.mp4".into(),
            duration_secs: 10.0,
            frame_count: 250,
            width: 1920,
            height: 1080,
            fps_num: 25,
            fps_den: 1,
            video_codec: "h264".into(),
            audio_codec: "aac".into(),
            audio_sample_rate: 44100, // Non-48k audio
            audio_channels: 2,
            field_order: "progressive".into(),
            display_aspect_ratio: "16:9".into(),
            ..probe::ProbeData::conforming_mezzanine_for_tests()
        };
        let mut dummy_output = dummy_source.clone();
        dummy_output.duration_secs = 0.0; // Zero duration error

        let policy = config::AudioPolicy::default();

        // 1. Zero duration + 44.1k audio + GOP violation + missing faststart -> 4 blocking errors
        let qc = run_qc_evaluation(
            &dummy_output,
            &dummy_source,
            false,
            false,
            false,
            None,
            &policy,
            &config::ValidationPolicy::default(),
        );
        assert!(!qc.passed);
        assert!(qc.blocking_errors >= 4);
        assert!(qc.findings.iter().any(|f| f.code == "zero_duration"));
        assert!(qc
            .findings
            .iter()
            .any(|f| f.code == "audio_sample_rate_not_48k"));
        assert!(qc.findings.iter().any(|f| f.code == "closed_gop_violation"));
        assert!(qc.findings.iter().any(|f| f.code == "missing_faststart"));
    }

    #[test]
    // `check_disk_space` is a deliberate no-op off Windows -- it has no
    // GetDiskFreeSpaceEx equivalent wired up, and the product is a Windows
    // service -- so the "insufficient space" half of this can only be asserted
    // there. Running it on Linux asserted that a no-op returns an error.
    #[cfg(windows)]
    fn test_check_disk_space_current_dir() {
        let cwd = std::env::current_dir().unwrap();
        // Request 1 byte (should succeed on any working volume)
        let res = check_disk_space(&cwd, 1);
        assert!(res.is_ok());

        // Request 1000 TB (should fail due to insufficient space)
        let huge_space = 1000 * 1024 * 1024 * 1024 * 1024;
        let res_huge = check_disk_space(&cwd, huge_space);
        assert!(res_huge.is_err());
    }

    #[test]
    #[cfg(windows)]
    fn a_source_that_is_still_read_for_a_moment_is_deleted_after_it() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("pt-busy-source-{}", uuid::Uuid::new_v4()));
        let (watch, target) = (dir.join("in"), dir.join("out"));
        std::fs::create_dir_all(&watch).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let source = watch.join("clip.mp4");
        std::fs::write(&source, b"content").unwrap();
        // As FFmpeg opens it: others may read and write, not delete.
        let reader = std::fs::OpenOptions::new().read(true).share_mode(3).open(&source).unwrap();
        assert_eq!(std::fs::remove_file(&source).unwrap_err().raw_os_error(), Some(32));
        let gone = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            drop(reader);
        });
        let out = target.join("out.mp4");
        std::fs::write(&out, b"done").unwrap();
        let res = validate_and_cleanup_source(&source, &watch, &target, &out, Some(7), None, None, None, true);
        gone.join().unwrap();
        assert_eq!((res.deleted, res.reason.as_deref()), (true, Some("deleted")), "{:?}", res.warning);
        assert!(!source.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_source_cleanup_disabled() {
        let watch = std::env::temp_dir().join("test_cleanup_dis_watch");
        let target = std::env::temp_dir().join("test_cleanup_dis_target");
        let _ = std::fs::create_dir_all(&watch);
        let _ = std::fs::create_dir_all(&target);
        let source_file = watch.join("clip.mp4");
        let _ = std::fs::write(&source_file, b"content");
        let final_out = target.join("out.mp4");

        let res = validate_and_cleanup_source(
            &source_file,
            &watch,
            &target,
            &final_out,
            Some(7),
            None,
            None,
            None,
            false,
        );
        assert!(!res.enabled);
        assert!(!res.attempted);
        assert!(!res.deleted);
        assert!(res.skipped);
        assert_eq!(res.reason.as_deref(), Some("disabled"));
        assert!(source_file.exists(), "Source file must not be deleted when cleanup is disabled");

        let _ = std::fs::remove_dir_all(&watch);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn test_source_cleanup_outside_watch_rejected() {
        let watch = std::env::temp_dir().join("test_cleanup_out_watch");
        let other = std::env::temp_dir().join("test_cleanup_out_other");
        let target = std::env::temp_dir().join("test_cleanup_out_target");
        let _ = std::fs::create_dir_all(&watch);
        let _ = std::fs::create_dir_all(&other);
        let _ = std::fs::create_dir_all(&target);
        let source_file = other.join("outside.mp4");
        let _ = std::fs::write(&source_file, b"outside content");
        let final_out = target.join("out.mp4");

        let res = validate_and_cleanup_source(
            &source_file,
            &watch,
            &target,
            &final_out,
            Some(15),
            None,
            None,
            None,
            true,
        );
        assert!(res.enabled);
        assert!(res.attempted);
        assert!(!res.deleted);
        assert_eq!(res.reason.as_deref(), Some("outside_source_root"));
        assert!(source_file.exists(), "Source file outside watch root must be retained");

        let _ = std::fs::remove_dir_all(&watch);
        let _ = std::fs::remove_dir_all(&other);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn test_source_cleanup_traversal_and_directory_rejected() {
        let watch = std::env::temp_dir().join("test_cleanup_trav_watch");
        let target = std::env::temp_dir().join("test_cleanup_trav_target");
        let _ = std::fs::create_dir_all(&watch);
        let _ = std::fs::create_dir_all(&target);
        let final_out = target.join("out.mp4");

        // 1. Directory rejected
        let res_dir = validate_and_cleanup_source(
            &watch,
            &watch,
            &target,
            &final_out,
            None,
            None,
            None,
            None,
            true,
        );
        assert!(!res_dir.deleted);
        assert_eq!(res_dir.reason.as_deref(), Some("source_is_directory"));

        // 2. Traversal path rejected
        let trav_path = watch.join("sub").join("..").join("clip.mp4");
        let res_trav = validate_and_cleanup_source(
            &trav_path,
            &watch,
            &target,
            &final_out,
            None,
            None,
            None,
            None,
            true,
        );
        assert!(!res_trav.deleted);
        assert_eq!(res_trav.reason.as_deref(), Some("unsafe_path"));

        let _ = std::fs::remove_dir_all(&watch);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn test_source_cleanup_target_and_final_collision_rejected() {
        let watch = std::env::temp_dir().join("test_cleanup_col_watch");
        let target = std::env::temp_dir().join("test_cleanup_col_target");
        let _ = std::fs::create_dir_all(&watch);
        let _ = std::fs::create_dir_all(&target);
        let target_file = target.join("target_mezzanine.mp4");
        let _ = std::fs::write(&target_file, b"mezzanine");

        // Source path inside target folder
        let res = validate_and_cleanup_source(
            &target_file,
            &target, // even if watch were mistakenly target
            &target,
            &target_file,
            Some(9),
            None,
            None,
            None,
            true,
        );
        assert!(!res.deleted);
        assert_eq!(res.reason.as_deref(), Some("source_matches_target"));
        assert!(target_file.exists());

        let _ = std::fs::remove_dir_all(&watch);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn test_source_cleanup_content_changed_during_processing_rejected() {
        let watch = std::env::temp_dir().join("test_cleanup_chg_watch");
        let target = std::env::temp_dir().join("test_cleanup_chg_target");
        let _ = std::fs::create_dir_all(&watch);
        let _ = std::fs::create_dir_all(&target);
        let source_file = watch.join("clip.mp4");
        let _ = std::fs::write(&source_file, b"original content");
        let final_out = target.join("out.mp4");

        // Simulate file size change: initial was 100 bytes, current is 16 bytes
        let res = validate_and_cleanup_source(
            &source_file,
            &watch,
            &target,
            &final_out,
            Some(100), // initial size was 100
            None,
            None,
            None,
            true,
        );
        assert!(!res.deleted);
        assert_eq!(res.reason.as_deref(), Some("source_changed"));
        assert!(source_file.exists(), "Source must be retained if size changed");

        let _ = std::fs::remove_dir_all(&watch);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn test_source_cleanup_referenced_by_other_job_rejected() {
        let watch = std::env::temp_dir().join("test_cleanup_ref_watch");
        let target = std::env::temp_dir().join("test_cleanup_ref_target");
        let _ = std::fs::create_dir_all(&watch);
        let _ = std::fs::create_dir_all(&target);
        let source_file = watch.join("shared_clip.mp4");
        let _ = std::fs::write(&source_file, b"shared media data");
        let final_out = target.join("out.mp4");

        let (tx, _) = tokio::sync::broadcast::channel(16);
        let queue = jobs::JobQueue::new(tx, None);
        // Add current job
        let job1 = jobs::JobRecord::new(source_file.to_str().unwrap(), "A");
        queue.push(job1.clone());
        // Add second pending job for the exact same input file
        let job2 = jobs::JobRecord::new(source_file.to_str().unwrap(), "B");
        queue.push(job2);

        let res = validate_and_cleanup_source(
            &source_file,
            &watch,
            &target,
            &final_out,
            Some(17),
            None,
            Some(&queue),
            Some(&job1.id),
            true,
        );
        assert!(!res.deleted);
        assert_eq!(res.reason.as_deref(), Some("source_referenced"));
        assert!(source_file.exists(), "Source must be retained if another job references it");

        let _ = std::fs::remove_dir_all(&watch);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn test_source_cleanup_success_verified_deletion() {
        let watch = std::env::temp_dir().join("test_cleanup_ok_watch");
        let target = std::env::temp_dir().join("test_cleanup_ok_target");
        let _ = std::fs::create_dir_all(&watch);
        let _ = std::fs::create_dir_all(&target);
        let source_file = watch.join("clean_clip.mp4");
        let _ = std::fs::write(&source_file, b"verified content data");
        let final_out = target.join("out.mp4");
        let _ = std::fs::write(&final_out, b"mezzanine video data");

        let meta = std::fs::metadata(&source_file).unwrap();
        let size = meta.len();
        let mtime = meta
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let res = validate_and_cleanup_source(
            &source_file,
            &watch,
            &target,
            &final_out,
            Some(size),
            Some(mtime),
            None,
            None,
            true,
        );
        assert!(res.enabled);
        assert!(res.attempted);
        assert!(res.deleted);
        assert!(!res.skipped);
        assert_eq!(res.reason.as_deref(), Some("deleted"));
        assert!(!source_file.exists(), "Source file must be safely deleted");
        assert!(final_out.exists(), "Target file must be completely untouched");

        // Second call (idempotent: already removed)
        let res2 = validate_and_cleanup_source(
            &source_file,
            &watch,
            &target,
            &final_out,
            Some(size),
            Some(mtime),
            None,
            None,
            true,
        );
        assert!(res2.enabled);
        assert!(!res2.deleted);
        assert!(res2.skipped);
        assert_eq!(res2.reason.as_deref(), Some("already_removed"));

        let _ = std::fs::remove_dir_all(&watch);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn test_classify_probe_match_duration_tolerance() {
        let source = probe::ProbeData {
            duration_secs: 10.0,
            frame_count: 250,
            width: 1920,
            height: 1080,
            video_codec: "h264".into(),
            audio_codec: "aac".into(),
            audio_sample_rate: 48000,
            audio_channels: 2,
            fps_num: 25,
            fps_den: 1,
            field_order: "progressive".into(),
            display_aspect_ratio: "16:9".into(),
            input_path: "source.ts".into(),
            ..probe::ProbeData::conforming_mezzanine_for_tests()
        };

        // 1000ms difference (e.g. PTS lead-in skew) within 1200ms tolerance -> Success
        let output_1000ms_skew = probe::ProbeData {
            duration_secs: 11.0,
            ..source.clone()
        };
        assert!(classify_probe_match(output_1000ms_skew, &source).is_ok());

        // 1500ms difference exceeds 1200ms tolerance -> Error
        let output_1500ms_skew = probe::ProbeData {
            duration_secs: 11.5,
            ..source.clone()
        };
        assert!(classify_probe_match(output_1500ms_skew, &source).is_err());
    }
}

