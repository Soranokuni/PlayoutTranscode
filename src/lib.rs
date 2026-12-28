//! PlayoutTranscode — broadcast media ingest, analysis and mezzanine
//! transcoding engine.
//!
//! The crate is built as both a library and the `PlayoutTranscode` binary. The
//! library target exists so integration tests under `tests/` can drive the real
//! Axum router and the real handlers, instead of the stub routers the wire
//! contract tests used to build by hand (F-31).

pub mod air_guard;
pub mod analysis;
pub mod app;
pub mod bootstrap;
pub mod captions;
pub mod card;
pub mod child;
pub mod config;
mod config_file;
pub mod conform;
pub mod container;
pub mod db;
pub mod disk;
pub mod encoder;
pub mod film;
pub mod fingerprint;
pub mod identity;
pub mod in_use;
pub mod ingest_start;
pub mod instance_lock;
pub mod jobs;
pub mod keys;
pub mod logging;
pub mod media_root;
pub mod notify;
pub mod overview;
pub mod paths;
pub mod play;
pub mod previews;
pub mod probe;
pub mod processor;
pub mod profiles;
pub mod replace;
pub mod server;
pub mod service_handle;
pub mod subtitles;
pub mod tls;
pub mod pairing;
pub mod folder_check;
pub mod upload;
pub mod watcher;

/// Windows Service Control Manager integration. Absent on other platforms; the
/// `service-run` subcommand reports that it is Windows-only there.
#[cfg(windows)]
pub mod win_service;
