//! Keys with a role (`/api/v2/keys`).
//!
//! `server.api_token` opens everything and stays as it is. A key is one more
//! way in, for one program or person, that does only what its role allows and
//! can be taken back without touching the others. It is sent where the token is
//! sent. The database has its hash; the key itself is shown once.

use crate::db::{self, KeyRow};
use crate::play::Players;
use crate::server::{AuditDetail, ServerState};
use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use parking_lot::{Mutex, RwLock};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::sync::{watch, OnceCell};

/// Every key begins with it. What does not is no key, and is never looked up.
pub const PREFIX: &str = "ak_";
const MAX_KEYS: usize = 32;
const MAX_NAME: usize = 64;
/// How often the last use of a key is written down.
const USE_SAVED_EVERY: Duration = Duration::from_secs(10 * 60);

/// Each one can do all that the ones before it can.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Read,
    Aether,
    Admin,
}

impl Role {
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Read, Self::Aether, Self::Admin].into_iter().find(|r| r.as_str() == s)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Aether => "aether",
            Self::Admin => "admin",
        }
    }
}

/// Who may call what: the methods and the path behind `/api` or `/api/v2`, which
/// mean the same in both. What is not here is for an admin only, and a test
/// fails until it is.
const ROUTES: &[(&str, &str, Role)] = {
    use Role::{Admin, Aether, Read};
    &[
        ("GET", "/health", Read),
        ("GET", "/session", Read),
        ("GET PUT", "/tls", Admin),
        ("POST", "/tls/new-certificate", Admin),
        ("GET POST DELETE", "/pairing", Admin),
        // Asks for no key: the code that a person typed is one.
        ("POST", "/pair", Read),
        ("GET", "/events", Read),
        // Folders and settings. The token and the passwords are not in it.
        ("GET", "/config", Read),
        ("PUT", "/config", Admin),
        ("GET", "/profiles", Read),
        ("GET", "/toolchain", Read),
        ("GET", "/stats", Read),
        ("GET", "/metrics", Read),
        ("GET", "/overview", Read),
        ("GET", "/watchfolder", Read),
        ("GET", "/media-root", Read),
        ("POST", "/media-root/check", Aether),
        ("GET", "/service/status", Read),
        ("POST", "/service/start", Admin),
        ("POST", "/service/stop", Admin),
        ("POST", "/service/install", Admin),
        ("POST", "/service/uninstall", Admin),
        // Aether falls back to it where there is no `/media-root`.
        ("GET", "/diagnostics", Aether),
        ("GET", "/logs", Admin),
        ("POST", "/download/start", Admin),
        ("GET", "/download/status", Read),
        ("GET POST", "/hardware-test", Admin),
        ("GET PUT", "/notifications", Admin),
        ("POST", "/notifications/test", Admin),
        ("GET POST", "/keys", Admin),
        ("DELETE", "/keys/{id}", Admin),
        ("GET", "/jobs", Read),
        ("GET", "/jobs/active", Read),
        ("GET", "/jobs/completed", Read),
        ("GET", "/jobs/failed", Read),
        ("GET", "/jobs/pending", Read),
        ("GET", "/jobs/{id}", Read),
        ("GET", "/jobs/{id}/film", Read),
        ("DELETE", "/jobs/{id}", Admin),
        ("DELETE", "/jobs/finished", Admin),
        ("POST", "/jobs/{id}/retry", Admin),
        ("POST", "/jobs/{id}/cancel", Admin),
        ("PUT", "/jobs/{id}/priority", Admin),
        ("PUT", "/jobs/{id}/place", Admin),
        ("POST", "/jobs/retry-failed", Admin),
        ("GET", "/queue", Read),
        ("POST", "/queue/pause", Admin),
        ("POST", "/queue/resume", Admin),
        ("GET", "/host-hint", Read),
        ("PUT", "/host-hint", Aether),
        ("POST", "/host-hint/release", Admin),
        ("GET", "/in-use", Read),
        ("PUT", "/in-use", Aether),
        // These three only read.
        ("POST", "/in-use/check", Read),
        ("POST", "/assets/batch", Read),
        ("POST", "/assets/{uuid}/play", Read),
        // Asks for no key: the ticket is one.
        ("GET", "/play/{ticket}", Read),
        ("GET", "/assets", Read),
        ("GET", "/assets/{uuid}", Read),
        ("GET", "/assets/{uuid}/thumb", Read),
        ("GET", "/assets/{uuid}/filmstrip", Read),
        ("GET", "/assets/{uuid}/waveform", Read),
        ("POST", "/assets/{uuid}/previews", Aether),
        ("POST", "/previews/start", Admin),
        ("POST", "/previews/stop", Admin),
        ("PUT", "/assets/{uuid}/trim", Aether),
        ("PUT", "/assets/{uuid}/rating", Aether),
        ("PUT", "/assets/{uuid}/tp", Aether),
        ("PUT", "/assets/{uuid}/rename", Aether),
        ("PUT", "/assets/{uuid}/move", Aether),
        ("POST", "/assets/{uuid}/subclip", Aether),
        ("POST PUT", "/assets/{uuid}/trash", Aether),
        ("POST PUT", "/assets/{uuid}/restore", Aether),
        ("DELETE", "/assets/{uuid}/purge", Aether),
        ("GET", "/assets/{uuid}/replace", Read),
        ("POST", "/assets/{uuid}/replace", Aether),
        ("POST", "/assets/{uuid}/replace/undo", Aether),
        ("POST", "/assets/{uuid}/regenerate-sidecar", Admin),
        ("POST", "/assets/{uuid}/clear-verdict", Admin),
        ("GET", "/folders/colors", Read),
        ("PUT", "/folders/colors", Aether),
        ("POST PUT", "/folders/trash", Aether),
        ("POST PUT", "/folders/restore", Aether),
        ("DELETE", "/folders/purge", Aether),
        ("GET", "/recycle-bin", Read),
        ("GET", "/recycle-bin/replaced", Read),
        ("DELETE", "/recycle-bin/purge", Aether),
        ("POST", "/recycle-bin/auto-purge", Aether),
        ("POST", "/ingest", Aether),
        ("GET PUT DELETE", "/ingest/{uuid}", Aether),
        ("GET", "/db/overview", Admin),
        ("GET", "/db/assets", Admin),
        ("GET", "/db/assets/{uuid}", Admin),
        ("POST", "/db/assets/{uuid}/regenerate-sidecar", Admin),
        ("GET", "/db/jobs", Admin),
        ("GET", "/db/jobs/{id}", Admin),
        ("GET", "/db/folders", Admin),
        ("GET", "/db/schema", Admin),
        ("POST", "/db/backup", Admin),
    ]
};

/// The role a request needs, by the pattern that the router matched.
pub fn needed(method: &Method, route: &str) -> Role {
    let Some(path) = route.strip_prefix("/api/v2").or_else(|| route.strip_prefix("/api")) else {
        return Role::Admin;
    };
    let method = if method == Method::HEAD { "GET" } else { method.as_str() };
    ROUTES
        .iter()
        .find(|(methods, p, _)| *p == path && methods.split(' ').any(|m| m == method))
        .map_or(Role::Admin, |(.., role)| *role)
}

/// A key as the service knows it while it runs.
pub struct Key {
    pub id: String,
    pub name: String,
    /// `None` for a word that a newer version wrote: such a key opens nothing.
    pub role: Option<Role>,
    made_by: String,
    created_at: String,
    used: Mutex<Used>,
    over: watch::Sender<bool>,
}

#[derive(Default)]
struct Used {
    at: Option<String>,
    saved: Option<Instant>,
}

impl Key {
    fn new(row: KeyRow) -> Self {
        Self {
            role: Role::parse(&row.role),
            id: row.id,
            name: row.name,
            made_by: row.made_by,
            created_at: row.created_at,
            used: Mutex::new(Used { at: row.last_used_at, saved: None }),
            over: watch::Sender::new(false),
        }
    }

    pub fn is_over(&self) -> bool {
        *self.over.borrow()
    }

    /// Returns when the key is taken back, at once if it was before.
    fn taken_back(self: &Arc<Self>) -> impl Future<Output = ()> + Send + 'static {
        let (key, mut over) = (self.clone(), self.over.subscribe());
        async move {
            // An error would mean that the sender is gone, and `key` holds it.
            let _ = over.wait_for(|over| *over).await;
            drop(key);
        }
    }

    /// When to write down that it was used, if it is time to.
    fn use_to_save(&self, now: Instant) -> Option<String> {
        let mut used = self.used.lock();
        if used.saved.is_some_and(|t| now.saturating_duration_since(t) < USE_SAVED_EVERY) {
            return None;
        }
        let at = chrono::Utc::now().to_rfc3339();
        *used = Used { at: Some(at.clone()), saved: Some(now) };
        Some(at)
    }

    fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id, "name": self.name, "role": self.role.map(Role::as_str),
            "made_by": self.made_by, "created_at": self.created_at, "last_used_at": self.used.lock().at,
        })
    }
}

/// Whose request this is. On every request that `require_token` let through.
#[derive(Clone)]
pub struct Caller {
    pub role: Role,
    /// `None` for `server.api_token`, and where none is needed.
    pub key: Option<Arc<Key>>,
}

impl Caller {
    pub const ADMIN: Self = Self { role: Role::Admin, key: None };
}

fn hash(key: &str) -> String {
    Sha256::digest(key.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// All keys, by their hash. Read from the database when somebody first shows
/// one, or looks at the list.
#[derive(Clone, Default)]
pub struct Keys(Arc<Inner>);

#[derive(Default)]
struct Inner {
    all: RwLock<HashMap<String, Arc<Key>>>,
    loaded: OnceCell<()>,
    /// One change at a time, or two could both be the last that fits.
    change: tokio::sync::Mutex<()>,
}

#[derive(Debug)]
pub enum KeyError {
    TooMany,
    NotFound,
    Db(sqlx::Error),
}

impl From<sqlx::Error> for KeyError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

impl IntoResponse for KeyError {
    fn into_response(self) -> Response {
        let (status, code) = match self {
            Self::TooMany => (StatusCode::CONFLICT, "too_many_keys"),
            Self::NotFound => (StatusCode::NOT_FOUND, "key_not_found"),
            Self::Db(e) => {
                tracing::error!("DB error on the keys: {}", e);
                (StatusCode::INTERNAL_SERVER_ERROR, "database_error")
            }
        };
        refused(status, code)
    }
}

fn refused(status: StatusCode, code: &str) -> Response {
    (status, Json(serde_json::json!({ "error": code }))).into_response()
}

impl Keys {
    async fn load(&self, pool: &SqlitePool) -> Result<(), sqlx::Error> {
        let read = || async {
            let rows = db::list_keys(pool).await?;
            *self.0.all.write() = rows.into_iter().map(|r| (r.key_hash.clone(), Arc::new(Key::new(r)))).collect();
            Ok(())
        };
        self.0.loaded.get_or_try_init(read).await.map(|_| ())
    }

    /// The key somebody showed, if it is one, and that it was used.
    pub async fn find(&self, pool: &Arc<SqlitePool>, shown: &str) -> Result<Option<Arc<Key>>, sqlx::Error> {
        self.load(pool).await?;
        let Some(key) = self.0.all.read().get(&hash(shown)).cloned() else { return Ok(None) };
        if let Some(at) = key.use_to_save(Instant::now()) {
            let (pool, id) = (pool.clone(), key.id.clone());
            tokio::spawn(async move {
                if let Err(e) = db::set_key_used(&pool, &id, &at).await {
                    tracing::warn!("Could not write down the use of a key: {}", e);
                }
            });
        }
        Ok(Some(key))
    }

    pub async fn is_full(&self, pool: &SqlitePool) -> Result<bool, sqlx::Error> {
        self.load(pool).await?;
        Ok(self.0.all.read().len() >= MAX_KEYS)
    }

    /// Make a key. The second value is the key itself, which is nowhere else.
    ///
    /// Goes on when the client leaves, or a key could be in the database that
    /// the service does not know until its next start.
    pub async fn create(&self, pool: Arc<SqlitePool>, name: String, role: Role, made_by: &'static str) -> Result<(Arc<Key>, String), KeyError> {
        let keys = self.clone();
        in_one_go(async move {
            let _one = keys.0.change.lock().await;
            keys.load(&pool).await?;
            if keys.0.all.read().len() >= MAX_KEYS {
                return Err(KeyError::TooMany);
            }
            let value = format!("{PREFIX}{}", crate::config::gen_api_token());
            let row = KeyRow {
                id: uuid::Uuid::new_v4().to_string(),
                name,
                role: role.as_str().into(),
                key_hash: hash(&value),
                made_by: made_by.into(),
                created_at: chrono::Utc::now().to_rfc3339(),
                last_used_at: None,
            };
            db::insert_key(&pool, &row).await?;
            let (at, key) = (row.key_hash.clone(), Arc::new(Key::new(row)));
            keys.0.all.write().insert(at, key.clone());
            Ok((key, value))
        })
        .await
    }

    /// Take a key back. What is open with it ends now.
    pub async fn revoke(&self, pool: Arc<SqlitePool>, players: Arc<Players>, id: String) -> Result<Arc<Key>, KeyError> {
        let keys = self.clone();
        in_one_go(async move {
            let _one = keys.0.change.lock().await;
            keys.load(&pool).await?;
            let found = keys.0.all.read().iter().find(|(_, k)| k.id == id).map(|(at, k)| (at.clone(), k.clone()));
            let (at, key) = found.ok_or(KeyError::NotFound)?;
            db::delete_key(&pool, &key.id).await?;
            keys.0.all.write().remove(&at);
            key.over.send_replace(true);
            players.end_what_is_over();
            Ok(key)
        })
        .await
    }

    async fn list(&self, pool: &SqlitePool) -> Result<Vec<serde_json::Value>, sqlx::Error> {
        self.load(pool).await?;
        let mut all: Vec<Arc<Key>> = self.0.all.read().values().cloned().collect();
        all.sort_by(|a, b| (&a.created_at, &a.id).cmp(&(&b.created_at, &b.id)));
        Ok(all.iter().map(|k| k.json()).collect())
    }
}

/// To its end, also when nobody waits for it any more.
async fn in_one_go<T: Send + 'static>(
    work: impl Future<Output = Result<T, KeyError>> + Send + 'static,
) -> Result<T, KeyError> {
    match tokio::spawn(work).await {
        Ok(done) => done,
        Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
        // The service closes.
        Err(_) => Err(KeyError::Db(sqlx::Error::PoolClosed)),
    }
}

/// A body that breaks off when the key of its request is taken back: a file on
/// its way in, or the events on their way out.
pub struct UntilTakenBack {
    inner: Body,
    over: Pin<Box<dyn Future<Output = ()> + Send>>,
    broke_off: Arc<AtomicBool>,
}

impl UntilTakenBack {
    pub fn wrap(inner: Body, key: &Arc<Key>) -> Body {
        Self::watched(inner, key).0
    }

    /// Also whether it broke off, for who has to say why.
    pub fn watched(inner: Body, key: &Arc<Key>) -> (Body, Arc<AtomicBool>) {
        let broke_off = Arc::new(AtomicBool::new(false));
        (Body::new(Self { inner, over: Box::pin(key.taken_back()), broke_off: broke_off.clone() }), broke_off)
    }
}

impl HttpBody for UntilTakenBack {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, axum::Error>>> {
        if self.broke_off.load(Ordering::Relaxed) || self.over.as_mut().poll(cx).is_ready() {
            self.broke_off.store(true, Ordering::Relaxed);
            return Poll::Ready(Some(Err(axum::Error::new("the key was taken back"))));
        }
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

/// A name a person gave: something to see in the list and the audit log.
pub fn clean_name(name: &str) -> Option<String> {
    let name = name.trim();
    let good = (1..=MAX_NAME).contains(&name.chars().count()) && !name.chars().any(char::is_control);
    good.then(|| name.to_string())
}

#[derive(Deserialize)]
pub(crate) struct NewKey {
    #[serde(default)]
    name: String,
    #[serde(default)]
    role: String,
}

pub(crate) async fn get_keys(State(state): State<ServerState>) -> Response {
    match state.keys.list(&state.pool).await {
        Ok(keys) => Json(serde_json::json!({ "keys": keys })).into_response(),
        Err(e) => KeyError::Db(e).into_response(),
    }
}

pub(crate) async fn post_key(State(state): State<ServerState>, Json(new): Json<NewKey>) -> Response {
    let Some(name) = clean_name(&new.name) else {
        return refused(StatusCode::UNPROCESSABLE_ENTITY, "bad_name");
    };
    let Some(role) = Role::parse(&new.role) else {
        return refused(StatusCode::UNPROCESSABLE_ENTITY, "bad_role");
    };
    // Who asks for no token gives nobody a key that opens everything also
    // afterwards, when there is one and the network can reach the service.
    if role == Role::Admin && state.running.server.api_token.is_empty() {
        return refused(StatusCode::CONFLICT, "token_needed");
    }
    match state.keys.create(state.pool.clone(), name, role, "page").await {
        Ok((key, value)) => {
            let body = serde_json::json!({ "id": key.id, "name": key.name, "role": role.as_str(), "key": value });
            let no_store = [(axum::http::header::CACHE_CONTROL, "no-store")];
            (StatusCode::CREATED, no_store, Json(body)).into_response()
        }
        Err(e) => e.into_response(),
    }
}

pub(crate) async fn delete_key(State(state): State<ServerState>, Path(id): Path<String>) -> Response {
    match state.keys.revoke(state.pool.clone(), state.players.clone(), id).await {
        Ok(key) => {
            let mut done = Json(serde_json::json!({ "success": true })).into_response();
            let revoked = format!("revoked={}", serde_json::Value::from(key.name.as_str()));
            done.extensions_mut().insert(AuditDetail::new("/api/v2/keys", revoked));
            done
        }
        Err(e) => e.into_response(),
    }
}

/// `GET /api/v2/session`: what the one who asks may do.
pub(crate) async fn get_session(
    Extension(caller): Extension<Caller>,
    encrypted: Option<Extension<crate::tls::Encrypted>>,
) -> Json<serde_json::Value> {
    let key = caller.key.as_ref();
    Json(serde_json::json!({
        "role": caller.role.as_str(),
        "key_id": key.map(|k| &k.id),
        "name": key.map(|k| &k.name),
        "https": encrypted.is_some(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(method, path)` of each `.route(…)` of the server, without the prefix.
    fn routes() -> Vec<(String, String)> {
        let source = include_str!("server.rs");
        let source = &source[..source.find("#[cfg(test)]\r\nmod tests").or(source.find("#[cfg(test)]\nmod tests")).unwrap()];
        let mut all = Vec::new();
        for route in source.split(".route(").skip(1) {
            let mut depth = 1;
            let end = route.find(|c| {
                depth += i32::from(c == '(') - i32::from(c == ')');
                depth == 0
            });
            let route = &route[..end.unwrap()];
            let path = route.split('"').nth(1).unwrap();
            let path = path.strip_prefix("/api/v2").or(path.strip_prefix("/api")).unwrap_or(path);
            let words: Vec<&str> = route.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '(').collect();
            for method in ["get", "post", "put", "delete", "patch", "any"] {
                if words.iter().any(|w| w.starts_with(&format!("{method}("))) {
                    all.push((method.to_uppercase(), path.to_string()));
                }
            }
        }
        all
    }

    /// Nobody adds a route without saying who may call it.
    #[test]
    fn every_route_has_a_role_and_every_role_a_route() {
        let routes = routes();
        assert!(routes.len() > 100, "{}", routes.len());
        let table: Vec<(String, String)> =
            ROUTES.iter().flat_map(|(m, p, _)| m.split(' ').map(|m| (m.to_string(), p.to_string()))).collect();
        let without: Vec<_> = routes.iter().filter(|r| !table.contains(r)).collect();
        assert!(without.is_empty(), "say in ROUTES who may call: {without:?}");
        let gone: Vec<_> = table.iter().filter(|r| !routes.contains(r)).collect();
        assert!(gone.is_empty(), "no such route: {gone:?}");
        let twice: Vec<_> = table.iter().filter(|r| table.iter().filter(|o| o == r).count() > 1).collect();
        assert!(twice.is_empty(), "{twice:?}");
    }

    #[test]
    fn what_is_in_no_list_is_for_an_admin() {
        let get = Method::GET;
        assert_eq!(needed(&get, "/api/assets"), Role::Read);
        assert_eq!(needed(&get, "/api/v2/assets"), Role::Read);
        assert_eq!(needed(&Method::HEAD, "/api/v2/assets"), Role::Read);
        assert_eq!(needed(&Method::PUT, "/api/v2/assets"), Role::Admin);
        assert_eq!(needed(&get, "/api/v2/soon"), Role::Admin);
        assert_eq!(needed(&get, "/assets"), Role::Admin);
        assert!(Role::Read < Role::Aether && Role::Aether < Role::Admin);
    }

    fn key() -> Key {
        Key::new(KeyRow {
            id: "1".into(),
            name: "a".into(),
            role: "read".into(),
            key_hash: String::new(),
            made_by: "page".into(),
            created_at: String::new(),
            last_used_at: None,
        })
    }

    #[test]
    fn the_last_use_is_written_now_and_then() {
        let (key, t0) = (key(), Instant::now());
        assert!(key.use_to_save(t0).is_some());
        assert!(key.use_to_save(t0 + USE_SAVED_EVERY - Duration::from_secs(1)).is_none());
        assert!(key.use_to_save(t0 + USE_SAVED_EVERY).is_some());
    }

    #[tokio::test]
    async fn a_body_passes_whole_and_breaks_off_when_its_key_is_over() {
        let key = Arc::new(key());
        let body = UntilTakenBack::wrap(Body::from("abc"), &key);
        assert_eq!(body.size_hint().exact(), Some(3), "an upload asks for it");
        assert_eq!(axum::body::to_bytes(body, 10).await.unwrap(), "abc");

        let silent = Body::from_stream(tokio_stream::pending::<Result<Bytes, std::io::Error>>());
        let waits = tokio::spawn(axum::body::to_bytes(UntilTakenBack::wrap(silent, &key), 10));
        tokio::task::yield_now().await;
        key.over.send_replace(true);
        assert!(waits.await.unwrap().is_err());
        assert!(axum::body::to_bytes(UntilTakenBack::wrap(Body::from("abc"), &key), 10).await.is_err());
    }
}
