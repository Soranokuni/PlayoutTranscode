//! Pairing (`/api/v2/pairing`, `/api/v2/pair`): how an Aether gets its key.
//!
//! The page shows a code for five minutes, and somebody types it into Aether.
//! The code says two things: which certificate is the right one, in the first
//! four letters, and that whoever has it may come in, in the other eight. Those
//! eight are never sent. What is sent proves that the sender has them and which
//! certificate it saw, so nobody in between can pass it on.
//!
//! It is all in memory: a restart ends it, and the page makes another code.

use crate::keys::{clean_name, KeyError, Role};
use crate::server::{one_host, AuditDetail, ServerState};
use crate::tls::Encrypted;
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use parking_lot::Mutex;
use ring::hmac;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

const LASTS: Duration = Duration::from_secs(5 * 60);
/// Wrong ones, until this address is not listened to any more.
const TRIES_PER_HOST: u32 = 5;
/// Wrong ones from everywhere, until the code is no good any more.
const TRIES: u32 = 20;
/// No I, L, O and U, which are read as something else.
const LETTERS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CHECK: &[u8] = b"aether-pair-check-v1\0";
const PROOF: &[u8] = b"aether-pair-proof-v1\0";

type Fingerprint = [u8; 32];
/// Where there is no certificate: on this computer, over the plain port.
const NO_CERTIFICATE: Fingerprint = [0; 32];

/// What the last eight letters of the code say.
#[derive(Clone)]
struct Secret([u8; 5]);

impl Secret {
    fn new() -> Self {
        let bytes = crate::config::os_random_bytes(5);
        Self(std::array::from_fn(|i| bytes[i]))
    }

    fn mac(&self, what: &[u8], fingerprint: &Fingerprint) -> hmac::Tag {
        hmac::sign(&self.key(), &[what, fingerprint].concat())
    }

    fn key(&self) -> hmac::Key {
        hmac::Key::new(hmac::HMAC_SHA256, &self.0)
    }

    /// `XXXX-XXXX-XXXX`, five bits a letter, the highest first.
    fn code(&self, fingerprint: &Fingerprint) -> String {
        let number = |bytes: &[u8]| bytes.iter().fold(0u64, |n, b| n << 8 | u64::from(*b));
        // 20 bits of the check, then all 40 of the secret.
        let check = number(&self.mac(CHECK, fingerprint).as_ref()[..3]) >> 4;
        let all = check << 40 | number(&self.0);
        let letters: Vec<u8> = (0..12).rev().map(|i| LETTERS[(all >> (5 * i) & 31) as usize]).collect();
        letters.chunks(4).map(String::from_utf8_lossy).collect::<Vec<_>>().join("-")
    }

    fn proved_by(&self, proof: &str, fingerprint: &Fingerprint) -> bool {
        from_hex(proof).is_some_and(|tag| hmac::verify(&self.key(), &[PROOF, fingerprint].concat(), &tag).is_ok())
    }
}

fn from_hex(hex: &str) -> Option<Fingerprint> {
    let digits: Vec<u8> = hex.chars().map(|c| c.to_digit(16).map(|d| d as u8)).collect::<Option<_>>()?;
    let bytes: Vec<u8> = digits.as_chunks::<2>().0.iter().map(|[high, low]| high << 4 | low).collect();
    (digits.len() == 64).then(|| bytes.try_into().ok()).flatten()
}

struct Code {
    secret: Secret,
    until: Instant,
    wrong: HashMap<IpAddr, u32>,
}

#[derive(Default)]
struct Inner {
    open: Option<Code>,
    /// How the last one ended, for the page that showed it.
    last: Option<&'static str>,
    key_id: Option<String>,
    /// Counts the codes, so that what is late does not touch a newer one.
    number: u64,
}

impl Inner {
    fn end(&mut self, how: &'static str) {
        self.open = None;
        self.last = Some(how);
    }

    /// The code that still holds. There is no timer: who asks, looks.
    fn current(&mut self, now: Instant) -> Option<&mut Code> {
        if self.open.as_ref().is_some_and(|code| now >= code.until) {
            self.end("expired");
        }
        self.open.as_mut()
    }
}

#[derive(Default)]
pub struct Pairing(Mutex<Inner>);

#[derive(Debug, PartialEq)]
enum No {
    NotAccepted,
    TooMany,
}

impl Pairing {
    fn start(&self, secret: Secret, now: Instant) {
        let mut inner = self.0.lock();
        let number = inner.number + 1;
        let open = Some(Code { secret, until: now + LASTS, wrong: HashMap::new() });
        *inner = Inner { open, number, ..Inner::default() };
    }

    /// The first who proves it has the code takes it, and nobody after that.
    fn take(&self, from: IpAddr, fingerprint: &Fingerprint, proof: &str, now: Instant) -> Result<(u64, Code), No> {
        let mut inner = self.0.lock();
        // Wrong, over, or never there: the same answer.
        let Some(code) = inner.current(now) else { return Err(No::NotAccepted) };
        let from = one_host(from);
        if code.wrong.get(&from).is_some_and(|n| *n >= TRIES_PER_HOST) {
            return Err(No::TooMany);
        }
        if !code.secret.proved_by(proof, fingerprint) {
            *code.wrong.entry(from).or_default() += 1;
            if code.wrong.values().sum::<u32>() >= TRIES {
                tracing::warn!("Too many wrong pairing codes: the one that was shown is no good any more");
                inner.end("too_many_attempts");
            }
            return Err(No::NotAccepted);
        }
        let number = inner.number;
        Ok((number, inner.open.take().expect("it was there a moment ago")))
    }

    fn paired(&self, number: u64, key_id: &str) {
        let mut inner = self.0.lock();
        if inner.number == number {
            inner.end("paired");
            inner.key_id = Some(key_id.into());
        }
    }

    /// There was no key for the one who had the code, which can try again.
    fn put_back(&self, number: u64, code: Code) {
        let mut inner = self.0.lock();
        // Unless somebody ended it in the meantime.
        if inner.number == number && inner.last.is_none() {
            inner.open = Some(code);
        }
    }

    fn cancel(&self, now: Instant) {
        let mut inner = self.0.lock();
        inner.current(now);
        // There is no code either while the key of one who had it is being made.
        // If that works it was in time, and `paired` says so. If not, `put_back`
        // sees that nobody wants the code any more.
        let being_made = inner.number > 0 && inner.last.is_none();
        if inner.open.is_some() || being_made {
            inner.end("cancelled");
        }
    }
}

fn refused(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "error": code }))).into_response()
}

fn database(e: sqlx::Error) -> Response {
    KeyError::Db(e).into_response()
}

/// `POST /api/v2/pairing`: a new code, in place of the one before.
pub(crate) async fn post_pairing(State(state): State<ServerState>) -> Response {
    // Here somebody can do something about it. Aether could only say it.
    match state.keys.is_full(&state.pool).await {
        Ok(false) => {}
        Ok(true) => return KeyError::TooMany.into_response(),
        Err(e) => return database(e),
    }
    let shown = match state.tls.is_open() {
        true => match crate::tls::identity::known(&state.pool).await {
            Ok(known) => known,
            Err(e) => return database(e),
        },
        false => None,
    };
    let fingerprint = shown.as_deref().and_then(from_hex);
    let port = match fingerprint {
        Some(_) => state.config.lock().tls.port,
        None => state.running.port,
    };
    let secret = Secret::new();
    let code = secret.code(&fingerprint.unwrap_or(NO_CERTIFICATE));
    state.pairing.start(secret, Instant::now());
    let body = json!({ "code": code, "expires_in_secs": LASTS.as_secs(), "port": port, "fingerprint": shown });
    (StatusCode::CREATED, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

pub(crate) async fn get_pairing(State(state): State<ServerState>) -> Response {
    let now = Instant::now();
    let mut inner = state.pairing.0.lock();
    let left = inner.current(now).map(|code| code.until.saturating_duration_since(now).as_secs());
    let body = json!({
        "open": left.is_some(), "expires_in_secs": left.unwrap_or(0), "last": inner.last, "key_id": inner.key_id,
    });
    Json(body).into_response()
}

pub(crate) async fn delete_pairing(State(state): State<ServerState>) -> Response {
    state.pairing.cancel(Instant::now());
    Json(json!({ "success": true })).into_response()
}

#[derive(Deserialize)]
pub(crate) struct Request {
    #[serde(default)]
    proof: String,
    #[serde(default)]
    name: String,
}

/// `POST /api/v2/pair`: asks for no key, because it gives one.
pub(crate) async fn post_pair(
    State(state): State<ServerState>,
    encrypted: Option<Extension<Encrypted>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(asked): Json<Request>,
) -> Response {
    let Some(from) = peer.map(|p| p.0 .0.ip().to_canonical()) else {
        return refused(StatusCode::FORBIDDEN, "tls_required");
    };
    if encrypted.is_none() && !from.is_loopback() {
        // It would get its key in the open. This costs the code nothing.
        return refused(StatusCode::FORBIDDEN, "tls_required");
    }
    // Any name leads here over the encrypted port, so a page of somebody else
    // must not: it cannot send this header without being asked first.
    if encrypted.is_some() && !crate::server::is_named_client(&headers) {
        return refused(StatusCode::FORBIDDEN, "client_header_required");
    }
    let Some(name) = clean_name(&asked.name) else {
        return refused(StatusCode::UNPROCESSABLE_ENTITY, "bad_name");
    };
    let registry_id = match crate::db::registry_id(&state.pool).await {
        Ok(id) => id,
        Err(e) => return database(e),
    };
    let shown = match encrypted.is_some() {
        true => match crate::tls::identity::known(&state.pool).await {
            Ok(Some(known)) => Some(known),
            Ok(None) => return refused(StatusCode::FORBIDDEN, "code_not_accepted"),
            Err(e) => return database(e),
        },
        false => None,
    };
    let fingerprint = shown.as_deref().and_then(from_hex).unwrap_or(NO_CERTIFICATE);
    if encrypted.is_some() && fingerprint == NO_CERTIFICATE {
        return refused(StatusCode::FORBIDDEN, "code_not_accepted");
    }
    let (number, code) = match state.pairing.take(from, &fingerprint, &asked.proof, Instant::now()) {
        Ok(taken) => taken,
        Err(No::NotAccepted) => return refused(StatusCode::FORBIDDEN, "code_not_accepted"),
        Err(No::TooMany) => return refused(StatusCode::TOO_MANY_REQUESTS, "too_many_attempts"),
    };
    // To its end, also when the client leaves: the page waits to hear of it.
    let work = tokio::spawn(async move {
        let (key, value) = match state.keys.create(state.pool.clone(), name, Role::Aether, "pairing").await {
            Ok(made) => made,
            Err(e) => {
                state.pairing.put_back(number, code);
                return e.into_response();
            }
        };
        state.pairing.paired(number, &key.id);
        tracing::info!("{} is paired, with the key {:?}", from, key.name);
        let body = json!({
            "key": value, "key_id": key.id, "role": Role::Aether.as_str(),
            "registry_id": registry_id, "fingerprint": shown,
        });
        let detail = AuditDetail::new("/api/v2/pair", format!("key_id={}", key.id));
        (StatusCode::CREATED, [(header::CACHE_CONTROL, "no-store")], Extension(detail), Json(body)).into_response()
    });
    work.await.unwrap_or_else(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "internal"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CERTIFICATE: Fingerprint = [0xab; 32];

    fn hex(tag: hmac::Tag) -> String {
        tag.as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn started(now: Instant) -> (Pairing, String) {
        let (pairing, secret) = (Pairing::default(), Secret::new());
        let proof = hex(secret.mac(PROOF, &CERTIFICATE));
        pairing.start(secret, now);
        (pairing, proof)
    }

    /// The numbers that Aether's own copy of this has to give, made with
    /// Python's `hmac` and in `docs/V2-0-CONTRACT.md` too.
    #[test]
    fn the_code_and_the_proof_are_those_of_the_contract() {
        let secret = Secret([0x01, 0x23, 0x45, 0x67, 0x89]);
        assert_eq!(secret.code(&CERTIFICATE), "TGPG-04HM-ASW9");
        assert_eq!(hex(secret.mac(PROOF, &CERTIFICATE)), "011579a8a879636ddff97afa9903a79631bcedb11889726a241a3fa818740638");
        assert_eq!(secret.code(&NO_CERTIFICATE), "WX1T-04HM-ASW9");
        assert_eq!(hex(secret.mac(PROOF, &NO_CERTIFICATE)), "b5398ce8bae0b77746d340c47361949f7af47e4197abc5634bda004eee60fd98");
    }

    #[test]
    fn it_holds_once_and_for_five_minutes() {
        let now = Instant::now();
        let (pairing, proof) = started(now);
        assert!(pairing.take(ip("10.0.0.1"), &CERTIFICATE, &proof, now).is_ok());
        assert!(pairing.take(ip("10.0.0.1"), &CERTIFICATE, &proof, now).is_err());

        let (pairing, proof) = started(now);
        let late = now + LASTS;
        assert!(pairing.take(ip("10.0.0.1"), &CERTIFICATE, &proof, late).is_err());
        assert_eq!(pairing.0.lock().last, Some("expired"));
        let (pairing, proof) = started(now);
        assert!(pairing.take(ip("10.0.0.1"), &CERTIFICATE, &proof, late - Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn a_proof_for_another_certificate_or_none_is_no_proof() {
        let now = Instant::now();
        let (pairing, proof) = started(now);
        assert!(pairing.take(ip("10.0.0.1"), &[0xac; 32], &proof, now).is_err());
        assert!(pairing.take(ip("10.0.0.1"), &NO_CERTIFICATE, &proof, now).is_err());
        for wrong in ["", "00", &proof[1..], &format!("{proof}00"), &"é".repeat(32)] {
            assert!(pairing.take(ip("10.0.0.2"), &CERTIFICATE, wrong, now).is_err());
        }
        assert!(pairing.take(ip("10.0.0.3"), &CERTIFICATE, &proof, now).is_ok());
    }

    #[test]
    fn who_guesses_is_shut_out_alone_and_many_end_the_code() {
        let now = Instant::now();
        let (pairing, proof) = started(now);
        let no = |from: &str, proof: &str| pairing.take(ip(from), &CERTIFICATE, proof, now).map(|_| ()).unwrap_err();
        for n in 0..5 {
            assert_eq!(no(&format!("2001:db8::{n}"), "x"), No::NotAccepted);
        }
        assert_eq!(no("2001:db8::ffff", &proof), No::TooMany, "one network of IPv6 is one host");
        for n in 0..14 {
            assert_eq!(no(&format!("10.0.0.{}", n / 5), "x"), No::NotAccepted);
        }
        assert!(pairing.0.lock().open.is_some());
        assert_eq!(no("10.0.0.9", "x"), No::NotAccepted, "the twentieth");
        assert_eq!(no("10.0.0.10", &proof), No::NotAccepted);
        assert_eq!(pairing.0.lock().last, Some("too_many_attempts"));
    }

    #[test]
    fn a_code_that_was_cancelled_while_its_key_is_made_does_not_come_back() {
        let now = Instant::now();
        let last = |pairing: &Pairing| pairing.0.lock().last;
        let (pairing, proof) = started(now);
        let (number, code) = pairing.take(ip("10.0.0.1"), &CERTIFICATE, &proof, now).unwrap();
        pairing.cancel(now);
        pairing.put_back(number, code);
        assert!(pairing.take(ip("10.0.0.1"), &CERTIFICATE, &proof, now).is_err());
        assert_eq!(last(&pairing), Some("cancelled"));

        // The key was made: whoever sees the page has to know.
        let (pairing, proof) = started(now);
        let (number, _) = pairing.take(ip("10.0.0.1"), &CERTIFICATE, &proof, now).unwrap();
        pairing.cancel(now);
        pairing.paired(number, "new");
        assert_eq!((last(&pairing), pairing.0.lock().key_id.clone()), (Some("paired"), Some("new".into())));

        let none = Pairing::default();
        none.cancel(now);
        assert_eq!(last(&none), None, "there was nothing to cancel");
    }

    #[test]
    fn what_is_late_does_not_touch_a_newer_code() {
        let now = Instant::now();
        let (pairing, proof) = started(now);
        let take = |proof: &str| pairing.take(ip("10.0.0.1"), &CERTIFICATE, proof, now);
        let (number, code) = take(&proof).unwrap();
        pairing.put_back(number, code);
        let (number, code) = take(&proof).expect("there was no key for it, so it holds again");
        let newer = Secret::new();
        let proof = hex(newer.mac(PROOF, &CERTIFICATE));
        pairing.start(newer, now);
        pairing.put_back(number, code);
        pairing.paired(number, "old");
        assert!(pairing.0.lock().key_id.is_none());
        assert!(take(&proof).is_ok());
    }
}
