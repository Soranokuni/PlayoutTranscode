//! `POST /api/v2/media-root/check`: whether another computer sees this very
//! folder, by whatever path it has for it.
//!
//! The marker of the folder does not tell: a copy of the whole folder has it
//! too. So a small file with a word nobody can know goes in there for a minute,
//! and who reads that word is at the right place.

use crate::server::ServerState;
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use parking_lot::Mutex;
use serde_json::json;
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

/// With the dot, the watcher leaves it alone, and without an extension Aether's
/// scanner does.
const PREFIX: &str = ".playouttranscode-check-";
const LASTS: Duration = Duration::from_secs(60);
/// Also how many can hang on a share that does not answer.
const AT_ONCE: usize = 4;
const ANSWER_LIMIT: Duration = Duration::from_secs(15);

pub struct FolderChecks {
    slots: Arc<Semaphore>,
    /// The files of this run that are still needed.
    names: Mutex<HashSet<String>>,
}

impl Default for FolderChecks {
    fn default() -> Self {
        Self { slots: Arc::new(Semaphore::new(AT_ONCE)), names: Mutex::default() }
    }
}

fn is_ours(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|id| uuid::Uuid::try_parse(id).is_ok())
}

/// Nothing is written into a folder that belongs to somebody else, or that is
/// not there.
fn write(root: &Path, registry_id: &str, name: &str, content: &str, needed: &HashSet<String>) -> io::Result<()> {
    if !crate::media_root::is_claimed_by(root, registry_id) {
        return Err(io::Error::new(io::ErrorKind::NotFound, "the marker of this registry is not there"));
    }
    // What a run that was cut off left behind.
    for entry in std::fs::read_dir(root)?.flatten() {
        let left = entry.file_name();
        if left.to_str().is_some_and(|n| is_ours(n) && !needed.contains(n)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let path = root.join(name);
    let mut file = std::fs::File::options().write(true).create_new(true).open(&path)?;
    file.write_all(content.as_bytes()).and_then(|()| file.sync_all()).inspect_err(|_| {
        let _ = std::fs::remove_file(&path);
    })
}

fn refused(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "error": code }))).into_response()
}

pub(crate) async fn post_check(State(state): State<ServerState>) -> Response {
    let checks = state.folder_checks.clone();
    let Ok(slot) = checks.slots.clone().try_acquire_owned() else {
        return refused(StatusCode::TOO_MANY_REQUESTS, "too_many_checks");
    };
    let registry_id = match crate::db::registry_id(&state.pool).await {
        Ok(id) => id,
        Err(e) => return crate::keys::KeyError::Db(e).into_response(),
    };
    let root = PathBuf::from(&state.config.lock().paths.target_folder);
    if root.as_os_str().is_empty() {
        return refused(StatusCode::SERVICE_UNAVAILABLE, "target_folder_unavailable");
    }
    let name = format!("{PREFIX}{}", uuid::Uuid::new_v4());
    let content = crate::config::gen_api_token();
    let body = json!({ "file": name, "content": content, "expires_in_secs": LASTS.as_secs() });
    let (tell, told) = tokio::sync::oneshot::channel();
    // By itself, so that the file goes away also when the client did.
    tokio::spawn(async move {
        let _slot = slot;
        checks.names.lock().insert(name.clone());
        let needed = checks.names.lock().clone();
        let path = root.join(&name);
        let written = {
            let name = name.clone();
            tokio::task::spawn_blocking(move || write(&root, &registry_id, &name, &content, &needed)).await
        };
        let written = written.unwrap_or_else(|e| Err(io::Error::other(e)));
        let there = written.is_ok();
        if let Err(e) = &written {
            tracing::warn!("Could not write a check file into the target folder: {}", e);
        }
        if tell.send(there).is_ok() && there {
            tokio::time::sleep(LASTS).await;
        }
        if there {
            let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(path)).await;
        }
        checks.names.lock().remove(&name);
    });
    match tokio::time::timeout(ANSWER_LIMIT, told).await {
        Ok(Ok(true)) => ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response(),
        _ => refused(StatusCode::SERVICE_UNAVAILABLE, "target_folder_unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nobody_takes_the_file_for_a_film() {
        let name = format!("{PREFIX}{}", uuid::Uuid::new_v4());
        assert!(crate::watcher::is_temp_file_name(Path::new(&name)));
        assert_eq!(Path::new(&name).extension(), None);
        assert!(is_ours(&name));
        for other in [PREFIX, ".playouttranscode-check-mine", ".playouttranscode-registry.json", "film.mp4"] {
            assert!(!is_ours(other), "{other}");
        }
    }
}
