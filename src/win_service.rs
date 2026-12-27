//! Windows Service Control Manager integration (T2-1, closes F-11).
//!
//! The installer has always registered the service with
//! `binPath = "<exe> run --config <path>"`, but `run` is an ordinary console
//! program: it never calls `StartServiceCtrlDispatcher`, so the SCM waits for a
//! status report that never comes and fails the start with error 1053 after
//! 30 seconds. The documented production deployment mode did not work at all.
//! The workaround — running it interactively — dies at logoff and takes ingest
//! with it.
//!
//! This module adds the missing half. `PlayoutTranscode service-run` is used
//! **only** as the SCM `binPath`; running it from a console fails immediately
//! with `ERROR_FAILED_SERVICE_CONTROLLER_CONNECT`, which is the correct and
//! intended outcome. `run` is untouched.
//!
//! Lifecycle:
//!
//! ```text
//! service_main -> StartPending (hint 30 s)
//!              -> spawn the Tokio runtime, boot run_service
//!              -> Running (accepts Stop | Shutdown | PreShutdown)
//!   Stop       -> StopPending (hint 30 s), trigger the ShutdownToken
//!              -> run_service drains HTTP, stops the watcher, kills FFmpeg,
//!                 closes the pool
//!              -> Stopped (exit code 0, or the service-specific code on error)
//! ```

use crate::app::{run_service, ShutdownToken};
use crate::notify::{CredentialManager, Secrets};
use crate::paths;

use std::ffi::OsString;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};

/// Must match the name the installer passes to `sc.exe create`.
pub const SERVICE_NAME: &str = "PlayoutTranscode";

/// A Windows service hosting exactly one process.
const SERVICE_TYPE: ServiceType = ServiceType::OWN_PROCESS;

/// How long the SCM should wait before deciding a pending transition has hung.
/// Startup opens and migrates the SQLite registry and audits the toolchain, so
/// a few seconds is realistic and 30 gives crash-recovery room.
const PENDING_HINT: Duration = Duration::from_secs(30);

/// Parameters captured by `main` before the dispatcher takes over.
///
/// `service_main` is called by the SCM through a plain `extern "system"` fn
/// pointer, so there is nowhere to thread them through except a static.
struct ServiceArgs {
    config_path: Option<String>,
}

static ARGS: OnceLock<ServiceArgs> = OnceLock::new();

windows_service::define_windows_service!(ffi_service_main, service_main);

/// Entry point for `PlayoutTranscode service-run`.
///
/// Blocks until the SCM stops the service. An error here means the process was
/// not started by the SCM.
pub fn run(config_path: Option<String>) -> Result<(), String> {
    let _ = ARGS.set(ServiceArgs { config_path });
    windows_service::service_dispatcher::start(SERVICE_NAME, ffi_service_main).map_err(|e| {
        format!(
            "Not started by the Service Control Manager ({e}). `service-run` is the \
             service entry point and is not meant to be run from a console; use \
             `PlayoutTranscode run` instead."
        )
    })
}

/// The word for `sc start`, with which the service does nothing but delete its
/// two secrets. Only the account of the service can reach them, so the
/// uninstaller asks it to, with `/PURGE`, before the service goes.
const FORGET: &str = "forget-secrets";
/// `installer/install.ps1` waits for this in the Event Log, and first looks for
/// it in the exe: a version that does not know the word would start as usual.
const FORGOTTEN: &str = "forget-secrets: done";
const NOT_FORGOTTEN: &str = "forget-secrets: failed. The password of the mail server or the webhook is still in the Credential Manager.";

/// Windows puts the name of the service first.
fn only_forgets(args: &[OsString]) -> bool {
    args.len() == 2 && args[1] == FORGET
}

/// No settings, no database, no port, no folder of media. It ends with 0 in any
/// case, or the recovery actions could start the whole service.
fn forget_secrets() -> windows_service::Result<()> {
    let status = service_control_handler::register(SERVICE_NAME, |control| match control {
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })?;
    let report = |current_state, wait_hint| {
        status.set_service_status(ServiceStatus {
            service_type: SERVICE_TYPE,
            current_state,
            controls_accepted: ServiceControlAccept::empty(),
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint,
            process_id: None,
        })
    };
    let _ = report(ServiceState::StartPending, PENDING_HINT);
    let store = CredentialManager::new(&paths::data_dir());
    match Secrets(Arc::new(store)).forget() {
        Ok(()) => report_to_event_log(FORGOTTEN, EventLevel::Information),
        Err(_) => report_to_event_log(NOT_FORGOTTEN, EventLevel::Warning),
    }
    report(ServiceState::Stopped, Duration::default())
}

fn service_main(args: Vec<OsString>) {
    // Before anything else.
    if only_forgets(&args) {
        let _ = forget_secrets();
        return;
    }
    if let Err(e) = service_body() {
        // The subscriber may not be installed yet, so also take the OS path:
        // a failure before `run_service` gets going is otherwise invisible.
        tracing::error!("Service failed: {}", e);
        eprintln!("Service failed: {}", e);
    }
}

pub(crate) enum EventLevel {
    Error,
    Warning,
    Information,
}

/// Write one entry to the Windows Application log.
///
/// Best effort. The installer registers the event source (that needs HKLM).
/// Without it, as in a portable folder, Event Viewer prints a line about a
/// missing description above our text; the text itself is always shown.
pub(crate) fn report_to_event_log(message: &str, level: EventLevel) {
    use windows_sys::Win32::System::EventLog::{
        DeregisterEventSource, RegisterEventSourceW, ReportEventW, EVENTLOG_ERROR_TYPE,
        EVENTLOG_INFORMATION_TYPE, EVENTLOG_WARNING_TYPE,
    };
    let level = match level {
        EventLevel::Error => EVENTLOG_ERROR_TYPE,
        EventLevel::Warning => EVENTLOG_WARNING_TYPE,
        EventLevel::Information => EVENTLOG_INFORMATION_TYPE,
    };
    let wide = |s: &str| {
        s.encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let source = wide(SERVICE_NAME);
    let text = wide(message);
    let strings = [text.as_ptr()];
    // SAFETY: both buffers are NUL-terminated and outlive the calls, the string
    // array holds exactly the one pointer announced, and the handle is closed.
    unsafe {
        let handle = RegisterEventSourceW(std::ptr::null(), source.as_ptr());
        if handle.is_null() {
            return;
        }
        ReportEventW(
            handle,
            level,
            0,
            1,
            std::ptr::null_mut(),
            1,
            0,
            strings.as_ptr(),
            std::ptr::null(),
        );
        DeregisterEventSource(handle);
    }
}

fn service_body() -> Result<(), String> {
    let shutdown = ShutdownToken::new();

    let handler_shutdown = shutdown.clone();
    let status_handle = service_control_handler::register(SERVICE_NAME, move |control| {
        match control {
            // Required by the SCM to probe that the handler is alive.
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            ServiceControl::Stop | ServiceControl::Shutdown | ServiceControl::Preshutdown => {
                handler_shutdown.trigger();
                ServiceControlHandlerResult::NoError
            }
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    })
    .map_err(|e| format!("Failed to register the service control handler: {e}"))?;

    let report = |state: ServiceState,
                  controls: ServiceControlAccept,
                  exit: ServiceExitCode,
                  hint: Duration,
                  checkpoint: u32| {
        status_handle.set_service_status(ServiceStatus {
            service_type: SERVICE_TYPE,
            current_state: state,
            controls_accepted: controls,
            exit_code: exit,
            checkpoint,
            wait_hint: hint,
            process_id: None,
        })
    };

    report(
        ServiceState::StartPending,
        ServiceControlAccept::empty(),
        ServiceExitCode::Win32(0),
        PENDING_HINT,
        1,
    )
    .map_err(|e| format!("Failed to report StartPending: {e}"))?;

    let config_path = ARGS.get().and_then(|a| a.config_path.clone());

    // `main` resolved and created the data directory before dispatching; log it
    // so an operator debugging a permission failure can see which directory the
    // service account actually needs Modify on.
    tracing::info!(
        "Service starting, data directory {}",
        paths::data_dir().display()
    );

    let runtime = tokio::runtime::Runtime::new()
        .map_err(|e| format!("Failed to create the Tokio runtime: {e}"))?;

    // Running is reported before the boot completes on purpose: the SCM kills a
    // start that exceeds the wait hint, and startup does real work (registry
    // migration, crash recovery, toolchain audit). The health endpoint, not the
    // SCM state, is what tells an operator the service is actually serving.
    report(
        ServiceState::Running,
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        ServiceExitCode::Win32(0),
        Duration::default(),
        0,
    )
    .map_err(|e| format!("Failed to report Running: {e}"))?;

    let result = runtime.block_on(run_service(config_path, shutdown.clone()));

    report(
        ServiceState::StopPending,
        ServiceControlAccept::empty(),
        ServiceExitCode::Win32(0),
        PENDING_HINT,
        2,
    )
    .map_err(|e| format!("Failed to report StopPending: {e}"))?;

    // Give spawned blocking work (FFmpeg kills, the final DB flush) a bounded
    // window to finish rather than dropping the runtime from under it.
    runtime.shutdown_timeout(Duration::from_secs(20));

    let exit_code = match &result {
        Ok(()) => ServiceExitCode::Win32(0),
        Err(e) => {
            tracing::error!("Service exited with an error: {}", e);
            // The log files may be exactly what failed, and `services.msc` only
            // shows a stopped service, so say why where Windows admins look.
            report_to_event_log(&format!("PlayoutTranscode stopped: {e}"), EventLevel::Error);
            // A service-specific code, so `sc query` distinguishes "we stopped"
            // from "Windows could not start us".
            //
            // This does not put the service in a restart loop. The recovery
            // actions the installer sets fire when the process dies without
            // reporting `Stopped`; a reported error triggers them only with
            // `sc failureflag <name> 1`, which the installer must not set.
            ServiceExitCode::ServiceSpecific(1)
        }
    };

    report(
        ServiceState::Stopped,
        ServiceControlAccept::empty(),
        exit_code,
        Duration::default(),
        0,
    )
    .map_err(|e| format!("Failed to report Stopped: {e}"))?;

    result.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_one_word_forgets() {
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(only_forgets(&args(&[SERVICE_NAME, "forget-secrets"])));
        for other in [&[][..], &[SERVICE_NAME], &["forget-secrets"], &[SERVICE_NAME, ""], &[SERVICE_NAME, "forget"], &[SERVICE_NAME, "forget-secrets", "x"], &[SERVICE_NAME, "x", "forget-secrets"]] {
            assert!(!only_forgets(&args(other)), "{other:?}");
        }
        assert!(!NOT_FORGOTTEN.contains(FORGOTTEN));
    }
}
