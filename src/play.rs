//! Playing a published file in a page (`/api/v2/play/{ticket}`).
//!
//! A `<video>` sends no header, and an API token in an address ends up in the
//! history of the browser. So the page asks for a ticket, with the token as for
//! everything else, and the ticket opens one asset, for reading, for a while.
//! It is the only credential of its route: it is kept as a hash, looked up by
//! it, and written to no log ([`loggable_path`]).
//!
//! The file may be on the disk CasparCG plays from. While Aether is on air two
//! tickets play instead of four, and all of them share one byte rate.

use crate::air_guard::{AirGuard, Mode};
use crate::db;
use crate::keys::{Caller, Key};
use crate::previews::Reading;
use crate::server::{AssetId, FailedAttempts, ServerState};
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Path as UrlPath, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify, Semaphore};

pub const ROUTE: &str = "/api/v2/play/";

const IDLE: Duration = Duration::from_secs(10 * 60);
const LONGEST: Duration = Duration::from_secs(4 * 60 * 60);
const MAX_TICKETS: usize = 32;
/// Tickets with an open response.
const MAX_PLAYING: usize = 4;
const MAX_PLAYING_ON_AIR: usize = 2;
/// A browser opens a new range at each seek and may leave the old one stalled.
const MAX_OPEN_PER_TICKET: usize = 3;
const CHUNK: usize = 256 * 1024;
/// Calls to the disk at once. Where a share hangs each keeps its thread, and
/// new requests must not pile up more of them.
const MAX_FILE_CALLS: usize = 16;

/// What all players together may read from the disk in a second while Aether is
/// on air. A starting value, to be settled by measuring CasparCG on the same
/// disk.
pub const ON_AIR_BYTES_PER_SEC: u64 = 8_000_000;

type Hash = [u8; 32];

fn hash(text: &str) -> Hash {
    Sha256::digest(text.as_bytes()).into()
}

/// The path of a request as a log may show it.
pub fn loggable_path(path: &str) -> Cow<'_, str> {
    match path.find(ROUTE) {
        Some(at) => Cow::Owned(format!("{}…", &path[..at + ROUTE.len()])),
        None => Cow::Borrowed(path),
    }
}

struct Ticket {
    asset: String,
    /// Hash of the API token it was given under. Another token ends it.
    token: Hash,
    /// The key it was given under, if it was one. Without it, no ticket.
    key: Option<Arc<Key>>,
    created: Instant,
    /// Moves with every piece that is sent, for the expiry.
    used: Instant,
    /// The last request, which decides who goes on when Aether goes on air. Not
    /// `used`: of two that play, that is whoever sent the last piece.
    asked: Instant,
    /// How long it lasts unused: [`IDLE`], but for the tests.
    idle: Duration,
    /// The oldest first.
    open: Vec<Arc<Stream>>,
}

impl Ticket {
    fn expired(&self, now: Instant) -> bool {
        self.left(now).is_zero()
    }

    /// How long it still lasts if nobody uses it.
    fn left(&self, now: Instant) -> Duration {
        if self.key.as_ref().is_some_and(|key| key.is_over()) {
            return Duration::ZERO;
        }
        let idle = self.idle.saturating_sub(now.saturating_duration_since(self.used));
        idle.min(LONGEST.saturating_sub(now.saturating_duration_since(self.created)))
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.end_all();
    }
}

impl Ticket {
    fn end_all(&mut self) {
        self.open.drain(..).for_each(|s| s.ended.notify_one());
    }
}

/// One open response.
#[derive(Default)]
struct Stream {
    ended: Notify,
}

/// By the hash of their value. One that goes away ends its responses.
#[derive(Default)]
struct Tickets(Mutex<HashMap<Hash, Ticket>>);

impl Tickets {
    fn issue(&self, asset: String, token: &str, key: Option<Arc<Key>>, now: Instant) -> String {
        let value = crate::config::gen_api_token();
        let mut all = self.0.lock();
        all.retain(|_, t| !t.expired(now));
        while all.len() >= MAX_TICKETS {
            let Some(oldest) = all.iter().min_by_key(|(_, t)| t.used).map(|(k, _)| *k) else { break };
            all.remove(&oldest);
        }
        let ticket = Ticket { asset, token: hash(token), key, created: now, used: now, asked: now, idle: IDLE, open: Vec::new() };
        all.insert(hash(&value), ticket);
        value
    }

    /// The asset a ticket is for.
    fn asset(&self, ticket: &Hash, token: &str, now: Instant) -> Option<String> {
        let mut all = self.0.lock();
        let token = hash(token);
        all.retain(|_, t| !t.expired(now) && t.token == token);
        let t = all.get_mut(ticket)?;
        (t.used, t.asked) = (now, now);
        Some(t.asset.clone())
    }

    /// Room for one more response, or `None` when too many others play.
    fn open(&self, ticket: &Hash, on_air: bool, now: Instant) -> Option<Arc<Stream>> {
        let mut all = self.0.lock();
        all.retain(|_, t| !t.expired(now));
        let most = make_way(&mut all, on_air);
        let others = all.iter().filter(|(k, t)| *k != ticket && !t.open.is_empty()).count();
        if others >= most {
            return None;
        }
        let t = all.get_mut(ticket)?;
        while t.open.len() >= MAX_OPEN_PER_TICKET {
            t.open.remove(0).ended.notify_one();
        }
        let stream = Arc::new(Stream::default());
        t.open.push(stream.clone());
        Some(stream)
    }

    /// Whether a response may send its next piece.
    fn goes_on(&self, ticket: &Hash, stream: &Arc<Stream>, on_air: bool, now: Instant) -> bool {
        let mut all = self.0.lock();
        all.retain(|_, t| !t.expired(now));
        make_way(&mut all, on_air);
        let Some(t) = all.get_mut(ticket) else { return false };
        t.used = now;
        t.open.iter().any(|s| Arc::ptr_eq(s, stream))
    }

    /// Returns when the ticket is over. A response that nobody reads sends no
    /// piece, so it would not ask, and keep its file open for ever.
    async fn over(&self, ticket: &Hash) {
        loop {
            let left = self.0.lock().get(ticket).map_or(Duration::ZERO, |t| t.left(Instant::now()));
            if left.is_zero() {
                return;
            }
            tokio::time::sleep(left).await;
        }
    }

    fn close(&self, ticket: &Hash, stream: &Arc<Stream>) {
        if let Some(t) = self.0.lock().get_mut(ticket) {
            t.open.retain(|s| !Arc::ptr_eq(s, stream));
        }
    }
}

/// How many may play. On air the ones that were asked for last go on, and the
/// rest end here.
fn make_way(all: &mut HashMap<Hash, Ticket>, on_air: bool) -> usize {
    if !on_air {
        return MAX_PLAYING;
    }
    let mut playing: Vec<&mut Ticket> = all.values_mut().filter(|t| !t.open.is_empty()).collect();
    playing.sort_by_key(|t| std::cmp::Reverse(t.asked));
    playing.into_iter().skip(MAX_PLAYING_ON_AIR).for_each(Ticket::end_all);
    MAX_PLAYING_ON_AIR
}

/// Hands out moments to read at, so that all players together stay under a rate.
#[derive(Default)]
struct Pace(Mutex<Option<Instant>>);

impl Pace {
    /// How long to wait before reading `bytes`.
    fn wait(&self, bytes: usize, now: Instant) -> Duration {
        let mut next = self.0.lock();
        let at = next.map_or(now, |n| n.max(now));
        *next = Some(at + Duration::from_secs_f64(bytes as f64 / ON_AIR_BYTES_PER_SEC as f64));
        at - now
    }
}

pub struct Players {
    tickets: Tickets,
    /// Apart from the one of the API token: a tab with an old ticket must not
    /// use up the attempts of the login, nor the other way round.
    wrong: FailedAttempts,
    pace: Pace,
    file_calls: Arc<Semaphore>,
}

impl Default for Players {
    fn default() -> Self {
        Self {
            tickets: Tickets::default(),
            wrong: FailedAttempts::default(),
            pace: Pace::default(),
            file_calls: Arc::new(Semaphore::new(MAX_FILE_CALLS)),
        }
    }
}

impl Players {
    /// End what plays under a key that was taken back.
    pub(crate) fn end_what_is_over(&self) {
        let now = Instant::now();
        self.tickets.0.lock().retain(|_, t| !t.expired(now));
    }

    /// Run a call to the disk off the runtime. `None` if it panicked.
    async fn off_runtime<T: Send + 'static>(&self, call: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let permit = self.file_calls.clone().acquire_owned().await.ok()?;
        tokio::task::spawn_blocking(move || {
            // Until it is back, also when nobody waits for it any more.
            let _permit = permit;
            call()
        })
        .await
        .ok()
    }

    /// The file of an asset, open, with its size.
    async fn open_file(&self, state: &ServerState, current_path: String) -> Option<(File, u64)> {
        let target = state.config.lock().paths.target_folder.trim().to_string();
        self.off_runtime(move || open_inside(&target, &current_path)).await.flatten()
    }
}

/// Only what is really inside the media folder, wherever the names lead.
///
/// `File::open` shares the file for deleting, so that it can be renamed, put in
/// the bin and purged while it plays.
fn open_inside(target: &str, file: &str) -> Option<(File, u64)> {
    if target.is_empty() || file.is_empty() {
        return None;
    }
    let target = Path::new(target).canonicalize().ok()?;
    let file = Path::new(file).canonicalize().ok().filter(|f| f.starts_with(&target))?;
    let open = File::open(file).ok()?;
    let meta = open.metadata().ok().filter(|m| m.is_file())?;
    Some((open, meta.len()))
}

fn content_type(path: &str) -> &'static str {
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mxf" => "application/mxf",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "ts" | "m2ts" => "video/mp2t",
        _ => "application/octet-stream",
    }
}

/// What a request wants of a file.
#[derive(Debug, PartialEq, Eq)]
enum Wanted {
    Whole,
    /// First byte, and how many.
    Part(u64, u64),
    Nothing,
}

/// One range. Several of them, and what cannot be understood, get the whole
/// file, which the standard allows.
fn wanted(headers: &HeaderMap, size: u64) -> Wanted {
    // There is no validator here that `If-Range` could match.
    let range = headers.get(header::RANGE).filter(|_| !headers.contains_key(header::IF_RANGE));
    let Some(spec) = range.and_then(|v| v.to_str().ok()).and_then(|v| v.trim().strip_prefix("bytes=")) else {
        return Wanted::Whole;
    };
    let number = |s: &str| (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().unwrap_or(u64::MAX));
    let Some((first, last)) = spec.trim().split_once('-') else { return Wanted::Whole };
    let (first, end) = match (number(first), number(last)) {
        (None, Some(n)) if first.is_empty() => (size.saturating_sub(n), size),
        (Some(a), None) if last.is_empty() => (a, size),
        (Some(a), Some(b)) if a <= b => (a, size.min(b.saturating_add(1))),
        _ => return Wanted::Whole,
    };
    if first < end {
        Wanted::Part(first, end - first)
    } else {
        Wanted::Nothing
    }
}

pub(crate) async fn post_play(
    State(state): State<ServerState>,
    Extension(caller): Extension<Caller>,
    AssetId(uuid): AssetId,
) -> Response {
    let asset = match db::find_by_uuid_raw(&state.pool, &uuid).await {
        Ok(Some(a)) => a,
        Ok(None) => {
            return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "asset not found" }))).into_response()
        }
        Err(e) => return database_error(e),
    };
    if state.players.open_file(&state, asset.current_path).await.is_none() {
        let body = serde_json::json!({ "success": false, "error": "file_missing" });
        return (StatusCode::CONFLICT, Json(body)).into_response();
    }
    // The one `require_token` asks for, not one that was saved for the next start.
    let token = &state.running.server.api_token;
    let ticket = state.players.tickets.issue(uuid, token, caller.key, Instant::now());
    let body = serde_json::json!({
        "url": format!("{ROUTE}{ticket}"),
        "expires_at": (chrono::Utc::now() + IDLE).to_rfc3339(),
        // The clocks of two computers differ.
        "expires_in_secs": IDLE.as_secs(),
    });
    (StatusCode::CREATED, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn database_error(e: sqlx::Error) -> Response {
    tracing::error!("DB error on a player: {}", e);
    (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": "database error" }))).into_response()
}

/// `GET` and `HEAD`. Without the API token: `require_token` lets it through.
pub(crate) async fn get_play(
    State(state): State<ServerState>,
    UrlPath(ticket): UrlPath<String>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let mut response = play(&state, &hash(&ticket), peer.map(|p| p.0 .0), &method, &headers).await;
    let h = response.headers_mut();
    h.insert("cross-origin-resource-policy", HeaderValue::from_static("same-origin"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

async fn play(
    state: &ServerState,
    ticket: &Hash,
    peer: Option<SocketAddr>,
    method: &Method,
    headers: &HeaderMap,
) -> Response {
    let players = &state.players;
    let not_found = || (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "ticket_not_found" }))).into_response();
    let token = &state.running.server.api_token;
    let Some(uuid) = players.tickets.asset(ticket, token, Instant::now()) else {
        let over = peer.and_then(|p| Some((p, players.wrong.record(p.ip(), Instant::now())?)));
        let Some((peer, (wait, first))) = over else { return not_found() };
        if first {
            tracing::warn!("too many wrong player tickets from {}", peer.ip());
        }
        return busy(StatusCode::TOO_MANY_REQUESTS, "too_many_failed_attempts", wait.as_secs() + 1);
    };
    // Again at every request: the asset may be purged, or have another file.
    let path = match db::find_by_uuid_raw(&state.pool, &uuid).await {
        Ok(Some(a)) => a.current_path,
        Ok(None) => return not_found(),
        Err(e) => return database_error(e),
    };
    // Once more with the file held, as in `previews.rs`: a purge has either been
    // seen here or sees this one, and ends it.
    let reading = Reading::of(&path);
    match db::find_by_uuid_raw(&state.pool, &uuid).await {
        Ok(Some(a)) if a.current_path == path => {}
        Ok(_) => return not_found(),
        Err(e) => return database_error(e),
    }
    let kind = content_type(&path);
    let Some((file, size)) = players.open_file(state, path).await else { return not_found() };

    // The standard has ranges for GET only.
    let wanted = if *method == Method::HEAD { Wanted::Whole } else { wanted(headers, size) };
    let (status, first, length) = match wanted {
        Wanted::Whole => (StatusCode::OK, 0, size),
        Wanted::Part(first, length) => (StatusCode::PARTIAL_CONTENT, first, length),
        Wanted::Nothing => {
            let range = [(header::CONTENT_RANGE, format!("bytes */{size}"))];
            return (StatusCode::RANGE_NOT_SATISFIABLE, range).into_response();
        }
    };
    let body = if *method == Method::HEAD || length == 0 {
        Body::empty()
    } else {
        let guard = state.service_handle.air_guard.clone();
        let Some(stream) = players.tickets.open(ticket, on_air(&guard), Instant::now()) else {
            return busy(StatusCode::SERVICE_UNAVAILABLE, "too_many_players", 5);
        };
        let open = Open { players: players.clone(), ticket: *ticket, stream };
        let (tx, rx) = mpsc::channel(1);
        tokio::spawn(send(open, guard, (file, reading), first, length, tx));
        Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx))
    };
    let mut response = (
        status,
        [
            (header::CONTENT_TYPE, kind.to_string()),
            (header::ACCEPT_RANGES, "bytes".to_string()),
            (header::CONTENT_LENGTH, length.to_string()),
        ],
        body,
    )
        .into_response();
    if status == StatusCode::PARTIAL_CONTENT {
        if let Ok(range) = format!("bytes {first}-{}/{size}", first + length - 1).parse() {
            response.headers_mut().insert(header::CONTENT_RANGE, range);
        }
    }
    response
}

fn busy(status: StatusCode, error: &str, secs: u64) -> Response {
    let body = Json(serde_json::json!({ "success": false, "error": error }));
    (status, [(header::RETRY_AFTER, secs.to_string())], body).into_response()
}

fn on_air(guard: &AirGuard) -> bool {
    guard.mode() == Mode::Guarded
}

/// Gives its place back however the response ends.
struct Open {
    players: Arc<Players>,
    ticket: Hash,
    stream: Arc<Stream>,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.players.tickets.close(&self.ticket, &self.stream);
    }
}

/// Reads piece by piece, never more than two ahead of the client. One that ends
/// early is shorter than was announced, so the connection breaks, and the
/// browser asks again for what it is missing.
async fn send(
    open: Open,
    guard: AirGuard,
    // In this order: when it is let go, it is closed.
    file: (File, Reading),
    first: u64,
    length: u64,
    tx: mpsc::Sender<std::io::Result<Bytes>>,
) {
    let (players, stream) = (&open.players, &open.stream);
    let purged = file.1.told_to_stop();
    let work = async {
        let mut file = file;
        let (mut at, end) = (first, first + length);
        while at < end {
            let bytes = (end - at).min(CHUNK as u64) as usize;
            // Asked at every piece, so that it holds for a film that runs already.
            if on_air(&guard) {
                tokio::time::sleep(players.pace.wait(bytes, Instant::now())).await;
            }
            if !players.tickets.goes_on(&open.ticket, stream, on_air(&guard), Instant::now()) {
                return;
            }
            let read = players
                .off_runtime(move || {
                    let mut piece = vec![0u8; bytes];
                    file.0.seek(SeekFrom::Start(at))?;
                    file.0.read_exact(&mut piece)?;
                    std::io::Result::Ok((file, piece))
                })
                .await;
            let piece = match read {
                Some(Ok((f, piece))) => {
                    file = f;
                    piece
                }
                Some(Err(e)) => {
                    tracing::warn!("A player could not go on reading its file: {}", e);
                    return;
                }
                None => return,
            };
            at += bytes as u64;
            if tx.send(Ok(Bytes::from(piece))).await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        _ = work => {}
        // The client left, which one that waits for its turn does not notice.
        _ = tx.closed() => {}
        _ = stream.ended.notified() => {}
        _ = players.tickets.over(&open.ticket) => {}
        _ = purged => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn a_ticket_ends_when_idle_when_old_and_with_the_token() {
        let (all, t0) = (Tickets::default(), Instant::now());
        let issue = || {
            let value = all.issue("a".into(), "token", None, t0);
            assert_eq!(value.len(), 43, "256 bits");
            hash(&value)
        };
        let t = issue();
        assert_eq!(all.asset(&t, "token", t0 + IDLE - S).as_deref(), Some("a"));
        assert!(all.asset(&t, "token", t0 + 2 * IDLE - 2 * S).is_some(), "used in between");
        assert!(all.asset(&t, "token", t0 + 3 * IDLE).is_none());

        let t = issue();
        let mut now = t0;
        while now + IDLE < t0 + LONGEST {
            now += IDLE - S;
            assert!(all.asset(&t, "token", now).is_some());
        }
        assert!(all.asset(&t, "token", t0 + LONGEST).is_none(), "however much it is used");

        let t = issue();
        assert!(all.asset(&t, "other", t0).is_none());
        assert!(all.asset(&t, "token", t0).is_none(), "gone for good");
        assert!(all.asset(&hash("guess"), "token", t0).is_none());
    }

    #[test]
    fn the_least_recently_used_makes_room() {
        let (all, t0) = (Tickets::default(), Instant::now());
        let tickets: Vec<Hash> = (0..32).map(|n| hash(&all.issue(n.to_string(), "", None, t0 + n * S))).collect();
        assert!(all.asset(&tickets[0], "", t0 + 40 * S).is_some());
        all.issue("new".into(), "", None, t0 + 41 * S);
        assert!(all.asset(&tickets[1], "", t0 + 42 * S).is_none());
        assert!(all.asset(&tickets[0], "", t0 + 42 * S).is_some());
        assert_eq!(all.0.lock().len(), 32);
    }

    #[test]
    fn four_play_three_responses_each_and_on_air_the_two_asked_for_last() {
        let (all, t0) = (Tickets::default(), Instant::now());
        let t: Vec<Hash> = (0..5).map(|n| hash(&all.issue(n.to_string(), "", None, t0 + n * S))).collect();
        let mut first: Vec<_> = t[..4].iter().map(|t| all.open(t, false, t0 + 9 * S).unwrap()).collect();
        assert!(all.open(&t[4], false, t0 + 9 * S).is_none());
        let more: Vec<_> = (0..3).map(|_| all.open(&t[0], false, t0 + 9 * S).unwrap()).collect();
        assert!(!all.goes_on(&t[0], &first[0], false, t0 + 9 * S), "the fourth ends the first");
        assert!(more.iter().all(|s| all.goes_on(&t[0], s, false, t0 + 9 * S)));
        all.close(&t[1], &first[1]);
        assert!(all.open(&t[4], false, t0 + 9 * S).is_some());
        first.remove(1);

        // Playing: 0 2 3 4. The one that began first was asked again just now.
        all.asset(&t[0], "", t0 + 10 * S);
        assert!(!all.goes_on(&t[2], &first[1], true, t0 + 11 * S));
        assert!(!all.goes_on(&t[3], &first[2], true, t0 + 11 * S));
        assert!(all.goes_on(&t[0], &more[2], true, t0 + 11 * S));
        assert!(all.open(&t[2], true, t0 + 11 * S).is_none());
        assert!(all.open(&t[4], true, t0 + 11 * S).is_some(), "one that plays may seek");
        assert!(all.open(&t[2], false, t0 + 11 * S).is_some());
    }

    #[test]
    fn all_players_share_one_rate() {
        let (pace, t0) = (Pace::default(), Instant::now());
        let second = ON_AIR_BYTES_PER_SEC as usize;
        assert_eq!(pace.wait(second, t0), Duration::ZERO);
        assert_eq!(pace.wait(second / 2, t0), S);
        assert_eq!(pace.wait(1, t0), S * 3 / 2);
        assert_eq!(pace.wait(1, t0 + 60 * S), Duration::ZERO, "nothing is saved up");
    }

    /// A `<video>` that is paused reads nothing, and nobody else need ask.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stalled_response_ends_with_its_ticket_and_a_short_pause_does_not_end_it() {
        const IDLE: Duration = Duration::from_millis(1_500);
        let path = std::env::temp_dir().join(format!("pt-play-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, vec![7; 8 * CHUNK]).unwrap();
        let players = Arc::new(Players::default());
        let play = || {
            let ticket = hash(&players.tickets.issue("a".into(), "", None, Instant::now()));
            players.tickets.0.lock().get_mut(&ticket).unwrap().idle = IDLE;
            let stream = players.tickets.open(&ticket, false, Instant::now()).unwrap();
            let open = Open { players: players.clone(), ticket, stream };
            let file = (File::open(&path).unwrap(), Reading::of(&path.to_string_lossy()));
            let (tx, rx) = mpsc::channel(1);
            let guard = crate::service_handle::ServiceHandle::new().air_guard;
            (tokio::spawn(send(open, guard, file, 0, 8 * CHUNK as u64, tx)), rx)
        };

        // Longer than the ticket lasts unused, with every pause shorter.
        let (task, mut rx) = play();
        let mut read = 0;
        while let Some(piece) = rx.recv().await {
            read += piece.unwrap().len();
            tokio::time::sleep(IDLE / 5).await;
        }
        assert_eq!(read, 8 * CHUNK);
        task.await.unwrap();

        let (task, mut rx) = play();
        assert!(rx.recv().await.is_some());
        let started = Instant::now();
        tokio::time::timeout(Duration::from_secs(20), task).await.expect("it waits for ever").unwrap();
        assert!(started.elapsed() > IDLE / 2, "not before its time");
        assert!(!crate::previews::is_read(&path.to_string_lossy()), "its file is closed");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn what_a_range_asks_for() {
        let of = |range: &str, size| {
            let mut h = HeaderMap::new();
            h.insert(header::RANGE, range.parse().unwrap());
            wanted(&h, size)
        };
        use Wanted::*;
        for (range, expected) in [
            ("bytes=0-0", Part(0, 1)),
            ("bytes=10-19", Part(10, 10)),
            ("bytes=90-", Part(90, 10)),
            ("bytes=90-500", Part(90, 10)),
            ("bytes=0-99999999999999999999999", Part(0, 100)),
            ("bytes=-30", Part(70, 30)),
            ("bytes=-500", Part(0, 100)),
            ("bytes=-0", Nothing),
            ("bytes=100-", Nothing),
            ("bytes=99999999999999999999999-", Nothing),
            ("bytes=5-2", Whole),
            ("bytes=0-1,5-6", Whole),
            ("bytes=-", Whole),
            ("bytes=a-b", Whole),
            ("bytes=+1-2", Whole),
            ("items=0-1", Whole),
        ] {
            assert_eq!(of(range, 100), expected, "{range}");
        }
        assert_eq!((of("bytes=0-", 0), of("bytes=-5", 0), wanted(&HeaderMap::new(), 0)), (Nothing, Nothing, Whole));
    }

    #[test]
    fn no_log_shows_a_ticket() {
        for path in ["/api/v2/play/secret", "/api/v2/play/secret/..", "//api/v2/play/secret"] {
            assert!(!loggable_path(path).contains("secret"), "{path}");
        }
        assert_eq!(loggable_path("/api/v2/play/x"), "/api/v2/play/…");
        assert_eq!(loggable_path("/api/v2/assets/x/play"), "/api/v2/assets/x/play");
    }
}
