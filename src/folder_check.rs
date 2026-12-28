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
use tokio::sync::{oneshot, OwnedSemaphorePermit, Semaphore};

/// With the dot, the watcher leaves it alone, and without an extension Aether's
/// scanner does.
const PREFIX: &str = ".playouttranscode-check-";
const LASTS: Duration = Duration::from_secs(60);
/// How many are being written, so that no more can hang on a share that does
/// not answer.
const AT_ONCE: usize = 4;
/// And how many lie there. Far more than somebody needs who corrects a path and
/// tries again.
const MOST: usize = 32;
const ANSWER_LIMIT: Duration = Duration::from_secs(15);

pub struct FolderChecks {
    slots: Arc<Semaphore>,
    /// The files of this run that are still needed. A name is in here before
    /// its file is made, and until that is gone.
    names: Mutex<HashSet<String>>,
}

impl FolderChecks {
    fn keep(&self, name: &str) -> bool {
        let mut names = self.names.lock();
        names.len() < MOST && names.insert(name.into())
    }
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
fn write(root: &Path, registry_id: &str, name: &str, content: &str, checks: &FolderChecks) -> io::Result<()> {
    if !crate::media_root::is_claimed_by(root, registry_id) {
        return Err(io::Error::new(io::ErrorKind::NotFound, "the marker of this registry is not there"));
    }
    // What a run that was cut off left behind. Asked anew for each: another
    // check can have begun since this one did.
    for entry in std::fs::read_dir(root)?.flatten() {
        let left = entry.file_name();
        if left.to_str().is_some_and(|n| is_ours(n) && !checks.names.lock().contains(n)) {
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
    if !checks.keep(&name) {
        return refused(StatusCode::TOO_MANY_REQUESTS, "too_many_checks");
    }
    let told = begin(checks, slot, root, registry_id, name, content);
    match tokio::time::timeout(ANSWER_LIMIT, told).await {
        Ok(Ok(true)) => ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response(),
        _ => refused(StatusCode::SERVICE_UNAVAILABLE, "target_folder_unavailable"),
    }
}

/// Says whether the file is there. By itself, so that it goes away also when
/// the client did.
fn begin(
    checks: Arc<FolderChecks>,
    slot: OwnedSemaphorePermit,
    root: PathBuf,
    registry_id: String,
    name: String,
    content: String,
) -> oneshot::Receiver<bool> {
    let (tell, told) = oneshot::channel();
    tokio::spawn(async move {
        let path = root.join(&name);
        let written = {
            let (name, checks) = (name.clone(), checks.clone());
            tokio::task::spawn_blocking(move || write(&root, &registry_id, &name, &content, &checks)).await
        };
        drop(slot);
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
    told
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a slow share the first one is still about to look at the folder when
    /// the second is done.
    #[test]
    fn a_check_that_is_late_leaves_the_file_of_one_that_began_after_it() {
        // One thread for files, and it is taken: what is asked of it waits.
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap();
        runtime.block_on(async {
            let root = std::env::temp_dir().join(format!("folder-check-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            crate::media_root::claim(&root, "this one").unwrap();
            let checks = Arc::new(FolderChecks::default());
            let (go, wait) = std::sync::mpsc::channel::<()>();
            tokio::task::spawn_blocking(move || wait.recv());

            let [first, second] = [(); 2].map(|()| format!("{PREFIX}{}", uuid::Uuid::new_v4()));
            assert!(checks.keep(&first));
            let slot = checks.slots.clone().try_acquire_owned().unwrap();
            let told = begin(checks.clone(), slot, root.clone(), "this one".into(), first.clone(), "x".into());
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            assert!(checks.keep(&second));
            std::fs::write(root.join(&second), "y").unwrap();
            go.send(()).unwrap();
            assert!(told.await.unwrap());
            let there = [&first, &second].map(|name| root.join(name).exists());
            std::fs::remove_dir_all(&root).unwrap();
            assert_eq!(there, [true, true]);
            assert_eq!(checks.slots.available_permits(), AT_ONCE, "it waits no more, so the next one can");
        });
    }

    #[test]
    fn no_more_than_so_many_lie_there() {
        let checks = FolderChecks::default();
        assert!((0..MOST).all(|n| checks.keep(&n.to_string())));
        assert!(!checks.keep("one more"));
        checks.names.lock().remove("0");
        assert!(checks.keep("one more"));
    }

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
