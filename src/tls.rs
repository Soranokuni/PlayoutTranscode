//! The encrypted port (`[tls]`, `/api/v2/tls`), for an Aether or a page on
//! another computer.
//!
//! It has an address of its own, so that the plain port can stay on this
//! computer only. It opens, moves and closes while the service runs, and
//! nothing that is wrong with it stops the rest. While it is off there is no
//! task, no timer, no port and no certificate.

pub mod identity;

use crate::config::{check_exposed_bind, is_loopback_bind, listen_host, AppConfig};
use crate::server::{one_host, own_host_names, save_refused, AuditDetail, ServerState};
use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json, Router};
use hyper_util::rt::{TokioIo, TokioTimer};
use parking_lot::Mutex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;

/// Every address of this computer, IPv4 and IPv6, also one it gets later.
const EVERYWHERE: &str = "*";
/// The network may come up after the service, or the port become free.
const TRY_AGAIN: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(30) };
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(10);
const MAX_HANDSHAKES: usize = 32;
const MAX_HANDSHAKES_PER_HOST: usize = 8;
/// For the head of a request, and between two of them.
const HEAD_LIMIT: Duration = Duration::from_secs(60);
/// What is under way when the port closes may still end.
const GRACE: Duration = Duration::from_secs(5);
/// The number of the last order.
const CLOSED: u64 = u64::MAX;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Tls {
    pub enabled: bool,
    pub port: u16,
    pub bind_address: String,
}

impl Default for Tls {
    fn default() -> Self {
        Self { enabled: false, port: 4354, bind_address: EVERYWHERE.into() }
    }
}

impl<'de> Deserialize<'de> for Tls {
    /// A mistake in the section closes this port, and not the service.
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Self::read(toml::Value::deserialize(d)?).unwrap_or_else(|why| {
            tracing::warn!("[tls] in config.toml cannot be read, so the encrypted port stays closed: {}", why.trim());
            Self::default()
        }))
    }
}

impl Tls {
    fn read(section: toml::Value) -> Result<Self, String> {
        #[derive(Deserialize)]
        #[serde(default)]
        struct Read {
            enabled: bool,
            port: u16,
            bind_address: String,
        }
        impl Default for Read {
            fn default() -> Self {
                let Tls { enabled, port, bind_address } = Tls::default();
                Self { enabled, port, bind_address }
            }
        }
        let read = section.try_into::<Read>().map_err(|e| e.message().to_string())?;
        let tls = Self { enabled: read.enabled, port: read.port, bind_address: read.bind_address };
        tls.check()?;
        Ok(tls)
    }

    /// Whether the section in this `config.toml` is one that the service took
    /// for closed because it cannot be read.
    pub(crate) fn is_broken_in(text: &str) -> bool {
        let section = toml::from_str::<toml::Table>(text).ok().and_then(|mut all| all.remove("tls"));
        section.is_some_and(|section| Self::read(section).is_err())
    }

    fn check(&self) -> Result<(), &'static str> {
        if self.port == 0 {
            return Err("bad_port");
        }
        match self.bind_address == EVERYWHERE || listen_host(&self.bind_address).is_ok() {
            true => Ok(()),
            false => Err("bad_address"),
        }
    }

    /// As the checks of the plain port write "every address".
    fn plain_address(&self) -> &str {
        match self.bind_address.as_str() {
            EVERYWHERE => "0.0.0.0",
            one => one,
        }
    }
}

/// Why the port is not open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    PortTaken,
    AddressNotHere,
    TokenNeeded,
    CertificateMissing,
    CertificateUnreadable,
    CertificateChanged,
}

impl Trouble {
    fn code(self) -> &'static str {
        match self {
            Self::PortTaken => "port_taken",
            Self::AddressNotHere => "address_not_here",
            Self::TokenNeeded => "token_needed",
            Self::CertificateMissing => "certificate_missing",
            Self::CertificateUnreadable => "certificate_unreadable",
            Self::CertificateChanged => "certificate_changed",
        }
    }
}

/// With what the log has to say more than the code does.
pub struct Failure {
    pub what: Trouble,
    detail: String,
}

impl Failure {
    pub fn new(what: Trouble, detail: impl std::fmt::Display) -> Self {
        Self { what, detail: format!(": {detail}") }
    }
}

impl From<Trouble> for Failure {
    fn from(what: Trouble) -> Self {
        Self { what, detail: String::new() }
    }
}

/// On a request that came encrypted.
#[derive(Clone, Copy)]
pub struct Encrypted;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Now {
    #[default]
    Off,
    On,
    Failed(Trouble),
}

/// What the port should be, and what it is. Every order has a number, so that
/// who gave it can wait until it is carried out.
#[derive(Default)]
pub struct Door {
    wanted: watch::Sender<(u64, Tls)>,
    is: watch::Sender<(u64, Now)>,
    started: AtomicBool,
    closing: watch::Sender<bool>,
    /// One at a time reads or changes the certificate.
    identity: tokio::sync::Mutex<()>,
}

impl Door {
    /// Open, move or close, and wait until that is done or has failed.
    pub async fn set(&self, state: &ServerState, tls: Tls) {
        self.carried_out(self.order(state, tls)).await;
    }

    /// Without waiting. Who changes the settings does this before it lets go of
    /// them, or two changes could arrive here the other way round.
    fn order(&self, state: &ServerState, tls: Tls) -> u64 {
        let mut order = 0;
        self.wanted.send_modify(|(n, wanted)| {
            *n += 1;
            order = *n;
            *wanted = tls;
        });
        if !self.started.swap(true, Ordering::AcqRel) {
            tokio::spawn(keep(state.clone()));
        }
        order
    }

    async fn carried_out(&self, order: u64) {
        let mut is = self.is.subscribe();
        let _ = tokio::time::timeout(Duration::from_secs(10), is.wait_for(|(n, _)| *n >= order)).await;
    }

    pub fn is_open(&self) -> bool {
        self.is.borrow().1 == Now::On
    }

    /// The service closes.
    pub fn close(&self) {
        self.closing.send_replace(true);
    }

    /// When the last connection has ended.
    pub async fn closed(&self) {
        if self.started.load(Ordering::Acquire) {
            let _ = tokio::time::timeout(GRACE + Duration::from_secs(1), self.is.subscribe().wait_for(|(n, _)| *n == CLOSED)).await;
        }
    }
}

async fn keep(state: ServerState) {
    let door = state.tls.clone();
    let (mut wanted, mut closing) = (door.wanted.subscribe(), door.closing.subscribe());
    let mut told = None;
    let mut serving: Option<Serving> = None;
    while !*closing.borrow_and_update() {
        let (order, tls) = wanted.borrow_and_update().clone();
        // First, because the next one may want the same port.
        if let Some(old) = serving.take() {
            drop(old.stop().await);
        }
        let mut detail = String::new();
        let now = match tls.enabled {
            false => Now::Off,
            true => match open(&state, &tls).await {
                Ok((listeners, acceptor)) => {
                    let app = crate::server::router_for(&state, tls.port, tls.plain_address());
                    serving = Some(Serving::start(listeners, acceptor, app));
                    Now::On
                }
                Err(why) => {
                    detail = why.detail;
                    Now::Failed(why.what)
                }
            },
        };
        // Once, and not at every try.
        if told.as_ref() != Some(&(now, tls.clone(), detail.clone())) {
            match now {
                Now::Off => tracing::info!("The encrypted port is closed"),
                Now::On => tracing::info!("Listening encrypted on {}, port {}", tls.bind_address, tls.port),
                Now::Failed(why) => tracing::error!(
                    "The encrypted port {} on {} is not open ({}{}). The rest of the service works",
                    tls.port,
                    tls.bind_address,
                    why.code(),
                    detail
                ),
            }
            told = Some((now, tls, detail));
        }
        door.is.send_replace((order, now));
        tokio::select! {
            _ = wanted.changed() => {}
            _ = closing.changed() => {}
            _ = tokio::time::sleep(TRY_AGAIN), if matches!(now, Now::Failed(_)) => {}
        }
    }
    if let Some(last) = serving {
        let connections = last.stop().await;
        let _ = connections.send(());
        connections.closed().await;
    }
    door.is.send_replace((CLOSED, Now::Off));
}

async fn open(state: &ServerState, tls: &Tls) -> Result<(Vec<TcpListener>, TlsAcceptor), Failure> {
    // The token of this run, which is the one that is asked for.
    check_exposed_bind(tls.plain_address(), &state.running.server.api_token).map_err(|_| Trouble::TokenNeeded)?;
    // On another address Windows would let both have it, and the one that is
    // named more exactly gets what was meant for the other.
    if tls.port == state.running.port {
        return Err(Failure::new(Trouble::PortTaken, "the plain port has this number"));
    }
    let listeners = listen(tls).await?;
    let _one = state.tls.identity.lock().await;
    let identity = identity::open(&state.pool, &state.data_dir).await?;
    Ok((listeners, TlsAcceptor::from(identity.config)))
}

async fn listen(tls: &Tls) -> Result<Vec<TcpListener>, Trouble> {
    let why = |e: &io::Error| match e.kind() {
        // Windows keeps some ports for itself, and says so with the second.
        io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied => Trouble::PortTaken,
        _ => Trouble::AddressNotHere,
    };
    if tls.bind_address != EVERYWHERE {
        let host = listen_host(&tls.bind_address).map_err(|_| Trouble::AddressNotHere)?;
        let one = TcpListener::bind(format!("{host}:{}", tls.port)).await;
        return one.map(|l| vec![l]).map_err(|e| why(&e));
    }
    let both = [IpAddr::from(Ipv4Addr::UNSPECIFIED), Ipv6Addr::UNSPECIFIED.into()].map(|ip| bind((ip, tls.port).into()));
    // A computer without one of the two has the other.
    if both.iter().any(|b| b.as_ref().is_err_and(|e| why(e) == Trouble::PortTaken)) {
        return Err(Trouble::PortTaken);
    }
    let open: Vec<TcpListener> = both.into_iter().flatten().collect();
    if open.is_empty() {
        return Err(Trouble::AddressNotHere);
    }
    Ok(open)
}

/// Said of each protocol by itself: the systems disagree on whether the one for
/// IPv6 takes the IPv4 port too.
fn bind(to: SocketAddr) -> io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::for_address(to), Type::STREAM, Some(Protocol::TCP))?;
    if to.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    // On Windows this would let two programs have the same port.
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    socket.bind(&to.into())?;
    socket.listen(1024)?;
    socket.set_nonblocking(true)?;
    TcpListener::from_std(socket.into())
}

struct Serving {
    accepting: tokio::task::JoinHandle<()>,
    /// Every connection has the other end. They finish when this goes away.
    connections: watch::Sender<()>,
}

impl Serving {
    fn start(listeners: Vec<TcpListener>, acceptor: TlsAcceptor, app: Router) -> Self {
        let (connections, over) = watch::channel(());
        let accepting = tokio::spawn(async move {
            let slots = Slots::default();
            loop {
                let next = match &listeners[..] {
                    [one, other] => tokio::select! { c = one.accept() => c, c = other.accept() => c },
                    all => all[0].accept().await,
                };
                match next {
                    Ok((tcp, peer)) => {
                        // Somebody over the limit is not worth an answer.
                        let Some(slot) = slots.take(peer.ip()) else { continue };
                        tokio::spawn(connection(tcp, peer, slot, acceptor.clone(), app.clone(), over.clone()));
                    }
                    // Such as too many open files. It must not run in a circle.
                    Err(e) if e.kind() != io::ErrorKind::ConnectionAborted => {
                        tracing::warn!("cannot accept an encrypted connection: {}", e);
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    Err(_) => {}
                }
            }
        });
        Self { accepting, connections }
    }

    /// Nobody new comes in, and the port is free when this returns.
    async fn stop(self) -> watch::Sender<()> {
        self.accepting.abort();
        let _ = self.accepting.await;
        self.connections
    }
}

async fn connection(
    tcp: TcpStream,
    peer: SocketAddr,
    slot: Slot,
    acceptor: TlsAcceptor,
    app: Router,
    mut over: watch::Receiver<()>,
) {
    let _ = tcp.set_nodelay(true);
    let tls = tokio::select! {
        tls = tokio::time::timeout(HANDSHAKE_LIMIT, acceptor.accept(tcp)) => tls,
        _ = over.changed() => return,
    };
    drop(slot);
    let tls = match tls {
        Ok(Ok(tls)) => tls,
        Ok(Err(e)) => return tracing::debug!("no encrypted connection with {}: {}", peer.ip(), e),
        Err(_) => return tracing::debug!("no encrypted connection with {} in time", peer.ip()),
    };
    let service = hyper::service::service_fn(move |req: Request<hyper::body::Incoming>| {
        let mut req = req.map(Body::new);
        req.extensions_mut().insert(ConnectInfo(peer));
        req.extensions_mut().insert(Encrypted);
        app.clone().oneshot(req)
    });
    let serve = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEAD_LIMIT)
        .serve_connection(TokioIo::new(tls), service);
    let mut serve = std::pin::pin!(serve);
    tokio::select! {
        _ = serve.as_mut() => {}
        _ = over.changed() => {
            serve.as_mut().graceful_shutdown();
            let _ = tokio::time::timeout(GRACE, serve).await;
        }
    }
}

/// Who is in a handshake. Behind it a connection is like one of the plain port.
#[derive(Clone, Default)]
struct Slots(Arc<Mutex<HashMap<IpAddr, usize>>>);

struct Slot(Slots, IpAddr);

impl Slots {
    fn take(&self, ip: IpAddr) -> Option<Slot> {
        let host = one_host(ip);
        let mut all = self.0.lock();
        if all.values().sum::<usize>() >= MAX_HANDSHAKES || all.get(&host).is_some_and(|n| *n >= MAX_HANDSHAKES_PER_HOST) {
            return None;
        }
        *all.entry(host).or_default() += 1;
        Some(Slot(self.clone(), host))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut all = self.0 .0.lock();
        if let Some(n) = all.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                all.remove(&self.1);
            }
        }
    }
}

// ------------------------------------------------------------------- the API

/// How others find this computer now. For a person to pick from; nothing is
/// kept, because all of it can be different tomorrow.
async fn addresses() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Some(name) = own_host_names().into_iter().find(|n| !n.ends_with(".local")) else { return out };
    let look = tokio::net::lookup_host((name, 0));
    let Ok(Ok(all)) = tokio::time::timeout(Duration::from_secs(2), look).await else { return out };
    for ip in all.map(|a| a.ip()) {
        // One that begins with fe80 means nothing without the network card.
        let here_only = ip.is_loopback() || matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local());
        if !here_only && !out.contains(&ip.to_string()) {
            out.push(ip.to_string());
        }
    }
    out
}

async fn shown(state: &ServerState) -> Response {
    let tls = state.config.lock().tls.clone();
    let (is, error) = match state.tls.is.borrow().1 {
        Now::Off => ("off", None),
        Now::On => ("on", None),
        Now::Failed(why) => ("failed", Some(why.code())),
    };
    let fingerprint = match identity::known(&state.pool).await {
        Ok(known) => known,
        Err(e) => {
            tracing::error!("DB error on the certificate: {}", e);
            return refused(StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "database_error" }));
        }
    };
    let http = &state.running;
    Json(json!({
        "enabled": tls.enabled, "port": tls.port, "bind_address": tls.bind_address,
        "state": is, "error": error, "fingerprint": fingerprint,
        "names": own_host_names(), "addresses": addresses().await,
        "http": {
            "port": http.port, "bind_address": http.bind_address,
            "on_network": !is_loopback_bind(&http.bind_address),
        },
    }))
    .into_response()
}

fn refused(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

pub(crate) async fn get_tls(State(state): State<ServerState>) -> Response {
    shown(&state).await
}

#[derive(Deserialize)]
pub(crate) struct Change {
    enabled: Option<bool>,
    port: Option<u16>,
    bind_address: Option<String>,
    confirm_lockout: Option<bool>,
}

/// Holds at once: a restart would break off what is being encoded.
pub(crate) async fn put_tls(
    State(state): State<ServerState>,
    encrypted: Option<Extension<Encrypted>>,
    Json(change): Json<Change>,
) -> Response {
    // One change of config.toml at a time, whoever makes it.
    let path = state.config_file.clone().lock_owned().await;
    // Goes on when the client leaves, which it does when its port closes: the
    // file and the port must say the same.
    let work = tokio::spawn(async move {
        let current: AppConfig = state.config.lock().clone();
        let old = current.tls.clone();
        let wanted = Tls {
            enabled: change.enabled.unwrap_or(old.enabled),
            port: change.port.unwrap_or(old.port),
            bind_address: change.bind_address.map_or(old.bind_address.clone(), |a| a.trim().to_string()),
        };
        if let Err(code) = wanted.check() {
            return refused(StatusCode::UNPROCESSABLE_ENTITY, json!({ "error": code }));
        }
        if encrypted.is_some() && wanted != old && change.confirm_lockout != Some(true) {
            return refused(StatusCode::CONFLICT, json!({ "error": "confirm_needed", "lockout": ["tls"] }));
        }
        let mut patched = current.clone();
        patched.tls = wanted.clone();
        let saved = tokio::task::spawn_blocking(move || {
            let refused = crate::config_file::save_tls(&path, &current, &patched).err().map(|e| save_refused(&path, e));
            (path, refused)
        });
        // Held until the memory and the port know it too, or the next change
        // starts from what was before this one.
        let held = match saved.await {
            Ok((path, None)) => path,
            Ok((_, Some(refused))) => return refused,
            Err(e) => {
                tracing::error!("Changing the encrypted port failed: {}", e);
                return refused(StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "config_save_failed" }));
            }
        };
        state.config.lock().tls = wanted.clone();
        let detail = AuditDetail::new("/api/v2/tls", format!("before={} after={}", json!(old), json!(wanted)));
        // When nothing is different this says "try again now", and what is open
        // stays as it is.
        let again = wanted != old || !state.tls.is_open();
        // Another change may have asked for the same, and not be done yet.
        let order = match again {
            true => state.tls.order(&state, wanted),
            false => state.tls.wanted.borrow().0,
        };
        drop(held);
        state.tls.carried_out(order).await;
        (Extension(detail), shown(&state).await).into_response()
    });
    work.await.unwrap_or_else(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "internal" })))
}

/// Everybody has to pair again, so only when somebody asks.
pub(crate) async fn post_new_certificate(State(state): State<ServerState>) -> Response {
    let work = tokio::spawn(async move {
        let made = {
            let _one = state.tls.identity.lock().await;
            identity::make(&state.pool, &state.data_dir).await
        };
        if let Err(why) = made {
            tracing::error!("There is no new certificate for the encrypted port ({}{})", why.what.code(), why.detail);
            return refused(StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": why.what.code() }));
        }
        // Not while somebody closes the port, or this would open it again.
        let held = state.config_file.clone().lock_owned().await;
        let tls = state.config.lock().tls.clone();
        let order = tls.enabled.then(|| state.tls.order(&state, tls));
        drop(held);
        if let Some(order) = order {
            state.tls.carried_out(order).await;
        }
        shown(&state).await
    });
    work.await.unwrap_or_else(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "internal" })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mistake_in_the_section_closes_only_this_port() {
        let read = |section: &str| {
            let rest = "version = 1\n[paths]\nwatch_folder = ''\ntarget_folder = ''\n[server]\nweb_port = 4400\n";
            AppConfig::read(&format!("{rest}{section}")).unwrap()
        };
        for wrong in [
            "[tls]\nenabled = 'yes'",
            "[tls]\nenabled = true\nport = 99999",
            "[tls]\nenabled = true\nport = 0",
            "[tls]\nenabled = true\nbind_address = 'a b'",
            "[tls]\nenabled = true\nbind_address = 7",
        ] {
            let config = read(wrong);
            assert_eq!((config.tls, config.server.web_port), (Tls::default(), 4400), "{wrong}");
        }
        assert_eq!(read("").tls, Tls::default());
        assert_eq!(read("[tls]\nenabled = true").tls, Tls { enabled: true, ..Tls::default() });
        let one = read("[tls]\nenabled = true\nport = 5000\nbind_address = '::1'\nlater = 3").tls;
        assert_eq!(one, Tls { enabled: true, port: 5000, bind_address: "::1".into() });
    }

    #[test]
    fn everywhere_is_the_network() {
        let token = crate::config::gen_api_token();
        for (address, open) in [("*", false), ("0.0.0.0", false), ("::", false), ("10.0.0.1", false), ("127.0.0.1", true), ("::1", true), ("localhost", true)] {
            let tls = Tls { bind_address: address.into(), ..Tls::default() };
            assert_eq!(check_exposed_bind(tls.plain_address(), "").is_ok(), open, "{address}");
            assert!(check_exposed_bind(tls.plain_address(), &token).is_ok(), "{address}");
        }
    }

    #[test]
    fn handshakes_are_limited_by_host_and_all_together() {
        let slots = Slots::default();
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let mut held: Vec<Slot> = (0..8).map(|n| slots.take(ip(&format!("2001:db8::{n}"))).unwrap()).collect();
        assert!(slots.take(ip("2001:db8::ffff")).is_none(), "one network of IPv6 is one host");
        held.extend((0..24).map(|n| slots.take(ip(&format!("10.0.0.{n}"))).unwrap()));
        assert!(slots.take(ip("10.0.1.1")).is_none());
        held.pop();
        assert!(slots.take(ip("10.0.1.1")).is_some());
        held.clear();
        assert!(slots.0.lock().is_empty(), "nothing is remembered");
    }
}
