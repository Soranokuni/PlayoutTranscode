//! What the rundowns have (`/api/v2/in-use`).
//!
//! Aether says it, because nothing here can know it. It is only told to whoever
//! is about to delete something, and never stops anybody. In memory only: after
//! a restart nobody knows, until Aether speaks again within the minute.

use crate::server::{is_canonical_uuid, ServerState};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

const MAX_CLIENTS: usize = 8;
const MAX_UUIDS: usize = 5_000;
const MAX_CLIENT_LEN: usize = 64;
/// Aether repeats its list every minute.
const FRESH_FOR: Duration = Duration::from_secs(3 * 60);

#[derive(Default)]
pub struct InUse(Mutex<HashMap<String, List>>);

#[derive(Clone)]
struct List {
    uuids: Vec<String>,
    truncated: bool,
    at: String,
    heard: Instant,
}

#[derive(Deserialize)]
pub(crate) struct Report {
    client: String,
    uuids: Vec<String>,
    #[serde(default)]
    truncated: bool,
}

#[derive(Deserialize)]
pub(crate) struct Question {
    uuids: Vec<String>,
}

#[derive(Debug, PartialEq, Serialize)]
struct Use {
    /// The one that was asked about.
    uuid: String,
    /// The one in the list, which plays the same file.
    by_uuid: String,
    display_name: String,
    client: String,
    at: String,
    fresh: bool,
}

fn check_uuids(uuids: &[String]) -> Result<(), &'static str> {
    if uuids.len() > MAX_UUIDS {
        return Err("too_many_uuids");
    }
    uuids.iter().all(|u| is_canonical_uuid(u)).then_some(()).ok_or("bad_uuid")
}

impl InUse {
    fn take(&self, report: Report, now: Instant) -> Result<(), &'static str> {
        let named = (1..=MAX_CLIENT_LEN).contains(&report.client.len())
            && report.client.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        if !named {
            return Err("bad_client");
        }
        check_uuids(&report.uuids)?;
        let mut lists = self.0.lock();
        if !lists.contains_key(&report.client) && lists.len() >= MAX_CLIENTS {
            if let Some(oldest) = lists.iter().min_by_key(|(_, l)| l.heard).map(|(k, _)| k.clone()) {
                lists.remove(&oldest);
            }
        }
        let list = List {
            uuids: report.uuids,
            truncated: report.truncated,
            at: chrono::Utc::now().to_rfc3339(),
            heard: now,
        };
        lists.insert(report.client, list);
        Ok(())
    }

    /// The one heard last comes first.
    fn lists(&self) -> Vec<(String, List)> {
        let mut lists: Vec<_> = self.0.lock().iter().map(|(k, l)| (k.clone(), l.clone())).collect();
        lists.sort_by_key(|(_, l)| std::cmp::Reverse(l.heard));
        lists
    }
}

impl List {
    fn fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.heard) < FRESH_FOR
    }
}

fn refused(code: &str) -> Response {
    let body = serde_json::json!({ "success": false, "error": code });
    (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
}

pub(crate) async fn put_in_use(State(state): State<ServerState>, Json(report): Json<Report>) -> Response {
    match state.in_use.take(report, Instant::now()) {
        Ok(()) => Json(serde_json::json!({ "success": true })).into_response(),
        Err(code) => refused(code),
    }
}

pub(crate) async fn get_in_use(State(state): State<ServerState>) -> Json<serde_json::Value> {
    let (lists, now) = (state.in_use.lists(), Instant::now());
    let clients: Vec<_> = lists
        .iter()
        .map(|(client, l)| serde_json::json!({ "client": client, "at": l.at, "fresh": l.fresh(now) }))
        .collect();
    let uuids: BTreeSet<&String> = lists.iter().flat_map(|(_, l)| &l.uuids).collect();
    Json(serde_json::json!({
        "clients": clients,
        "uuids": uuids,
        "truncated": lists.iter().any(|(_, l)| l.truncated),
    }))
}

pub(crate) async fn post_check(State(state): State<ServerState>, Json(q): Json<Question>) -> Response {
    if let Err(code) = check_uuids(&q.uuids) {
        return refused(code);
    }
    let lists = state.in_use.lists();
    let used = match used(&state.pool, &q.uuids, &lists, Instant::now()).await {
        Ok(used) => used,
        Err(e) => {
            tracing::error!("DB error on what is in use: {}", e);
            let error = serde_json::json!({ "error": "database error" });
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(error)).into_response();
        }
    };
    Json(serde_json::json!({
        "known": !lists.is_empty(),
        "truncated": lists.iter().any(|(_, l)| l.truncated),
        "used": used,
    }))
    .into_response()
}

/// Per file, because deleting one takes every sub-clip of it along: each asked
/// asset once for each client that has something of its file in its list.
async fn used(
    pool: &SqlitePool,
    asked: &[String],
    lists: &[(String, List)],
    now: Instant,
) -> Result<Vec<Use>, sqlx::Error> {
    if asked.is_empty() || lists.is_empty() {
        return Ok(Vec::new());
    }
    let wanted: BTreeSet<&String> = asked.iter().chain(lists.iter().flat_map(|(_, l)| &l.uuids)).collect();
    // As one JSON array: SQLite takes at most 32,766 parameters.
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT uuid, current_path, display_name FROM media_assets
         WHERE uuid IN (SELECT value FROM json_each(?1))",
    )
    .bind(serde_json::to_string(&wanted).unwrap_or_default())
    .fetch_all(pool)
    .await?;
    // The path as it is, like the reference count of a purge: a sub-clip has a
    // copy of its parent's.
    let known: HashMap<&str, (&str, &str)> =
        rows.iter().map(|(uuid, path, name)| (uuid.as_str(), (path.as_str(), name.as_str()))).collect();

    // An asset that got another file may still play the one before it.
    let before = crate::replace::was_file_of(pool, &serde_json::to_string(&wanted).unwrap_or_default()).await?;

    // Of each list, which of its assets stands for a file: the first one.
    let files: Vec<HashMap<&str, &str>> = lists
        .iter()
        .map(|(_, l)| {
            let mut first = HashMap::new();
            for uuid in &l.uuids {
                if let Some((path, _)) = known.get(uuid.as_str()).filter(|(path, _)| !path.is_empty()) {
                    first.entry(*path).or_insert(uuid.as_str());
                }
            }
            for uuid in &l.uuids {
                for (path, _) in before.iter().filter(|(_, by)| by == uuid) {
                    first.entry(path.as_str()).or_insert(uuid.as_str());
                }
            }
            first
        })
        .collect();
    let listed: Vec<std::collections::HashSet<&str>> =
        lists.iter().map(|(_, l)| l.uuids.iter().map(String::as_str).collect()).collect();

    let asked: BTreeSet<&str> = asked.iter().map(String::as_str).collect();
    let mut used = Vec::new();
    for uuid in asked {
        let Some((path, _)) = known.get(uuid) else { continue };
        for (i, (client, list)) in lists.iter().enumerate() {
            // Itself, before another of its file.
            let by = if listed[i].contains(uuid) { Some(uuid) } else { files[i].get(path).copied() };
            let Some(by) = by else { continue };
            used.push(Use {
                uuid: uuid.to_string(),
                by_uuid: by.to_string(),
                display_name: known.get(by).map_or(String::new(), |(_, name)| name.to_string()),
                client: client.clone(),
                at: list.at.clone(),
                fresh: list.fresh(now),
            });
        }
    }
    Ok(used)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(client: &str, uuids: Vec<String>) -> Report {
        Report { client: client.into(), uuids, truncated: false }
    }

    #[test]
    fn the_ninth_client_takes_the_place_of_the_one_not_heard_for_longest() {
        let (all, t0) = (InUse::default(), Instant::now());
        for n in 0..8 {
            all.take(report(&format!("c{n}"), vec![]), t0 + Duration::from_secs(n)).unwrap();
        }
        // The first one speaks again, so the second is the oldest.
        all.take(report("c0", vec![]), t0 + Duration::from_secs(60)).unwrap();
        all.take(report("new", vec![]), t0 + Duration::from_secs(61)).unwrap();
        let names: Vec<String> = all.lists().into_iter().map(|(c, _)| c).collect();
        assert_eq!(names, ["new", "c0", "c7", "c6", "c5", "c4", "c3", "c2"]);
        let fresh = |s| all.lists().last().unwrap().1.fresh(t0 + Duration::from_secs(s));
        assert!(fresh(2 + 179) && !fresh(2 + 180), "an old list stays, and says that it is old");
    }

    #[test]
    fn what_is_refused_changes_nothing() {
        let (all, now) = (InUse::default(), Instant::now());
        let uuid = || uuid::Uuid::new_v4().to_string();
        for client in ["", "a b", "α", "a/b", &"x".repeat(65)] {
            assert_eq!(all.take(report(client, vec![]), now), Err("bad_client"), "{client:?}");
        }
        assert_eq!(all.take(report("a", vec![uuid(), "x".into()]), now), Err("bad_uuid"));
        assert_eq!(all.take(report("a", vec![uuid(); 5_001]), now), Err("too_many_uuids"));
        assert!(all.lists().is_empty());
        assert_eq!(all.take(report(&"x._-".repeat(16), vec![uuid(); 5_000]), now), Ok(()));
    }

    /// Eight full lists are more than SQLite takes as parameters.
    #[tokio::test]
    async fn full_lists_are_looked_up_at_once() {
        let root = std::env::temp_dir().join(format!("pt-in-use-{}", uuid::Uuid::new_v4()));
        let pool = crate::db::init_pool(&root.join("jobs.db")).await.unwrap();
        let mine = uuid::Uuid::new_v4().to_string();
        crate::db::insert_processing(&pool, &mine, 1, None, "D:/t/a.mp4", "A").await.unwrap();
        let (all, now) = (InUse::default(), Instant::now());
        for n in 0..8 {
            let mut uuids: Vec<String> = (0..4_999).map(|_| uuid::Uuid::new_v4().to_string()).collect();
            uuids.push(mine.clone());
            all.take(report(&format!("c{n}"), uuids), now).unwrap();
        }
        let found = used(&pool, std::slice::from_ref(&mine), &all.lists(), now).await.unwrap();
        assert_eq!(found.len(), 8);
        assert!(found.iter().all(|u| u.by_uuid == mine && u.display_name == "A"));
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }
}
