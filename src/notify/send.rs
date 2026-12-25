//! One try to hand a message to the mail server or to the webhook. Blocking,
//! and only on a thread of its own: a server that says nothing holds it.

use super::secrets::{Hook, Login};
use super::settings::{address, bare, is_this_computer, Email, Security};
use super::text::Message;
use lettre::message::{header::ContentType, Mailbox};
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{SmtpConnection, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use std::error::Error;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Sent,
    Failed { code: &'static str, status: Option<u16>, again: bool },
    /// The service is closing, and the server has not been given the message.
    Held,
    /// The channel was turned off meanwhile.
    Dropped,
}

pub const NOT_SET_UP: Outcome = Outcome::Failed { code: "not_set_up", status: None, again: false };

/// Longest answer of a server that goes to the log.
const LOGGED_CHARS: usize = 200;

/// How long the server may take until it can be given the message, in limits of
/// one answer.
const UNTIL_GIVEN: u32 = 3;
/// And from then on, for each recipient and these: MAIL, DATA and the text.
const GIVING: u32 = 4;

const WAITS: u8 = 0;
const GIVEN: u8 = 1;
const GIVEN_UP: u8 = 2;

/// Tries at one server that never came back, and how long each counts.
const HANGING: (usize, Duration) = (20, Duration::from_secs(24 * 3600));

/// Where a try is under way, and since when.
static UNDER_WAY: parking_lot::Mutex<Vec<(String, Instant)>> = parking_lot::Mutex::new(Vec::new());

struct UnderWay(String, Instant);

impl UnderWay {
    /// `None`: too many of them hang there. Each has a thread and a connection
    /// that nothing here can end.
    fn begin(at: String) -> Option<Self> {
        let mut all = UNDER_WAY.lock();
        if all.iter().filter(|(a, since)| *a == at && since.elapsed() < HANGING.1).count() >= HANGING.0 {
            return None;
        }
        let new = Self(at, Instant::now());
        all.push((new.0.clone(), new.1));
        Some(new)
    }
}

impl Drop for UnderWay {
    fn drop(&mut self) {
        let mut all = UNDER_WAY.lock();
        if let Some(i) = all.iter().position(|(at, since)| *at == self.0 && *since == self.1) {
            all.swap_remove(i);
        }
    }
}

/// [`talk`] with an end. `limit` is for one answer, and lettre sets it only after
/// the TLS handshake: a server that takes the connection and says nothing held
/// the channel until the next start of the service.
pub fn email(
    to: &Email,
    login: Option<&Login>,
    m: &Message,
    limit: Duration,
    go_on: impl Fn() -> bool + Send + 'static,
) -> Outcome {
    let timeout = Outcome::Failed { code: "timeout", status: None, again: true };
    let Some(under_way) = UnderWay::begin(format!("{}:{}", to.host, to.port)) else {
        tracing::warn!("Email not sent: the last {} tries at this server never ended", HANGING.0);
        return timeout;
    };
    let recipients = to.to.len() as u32;
    let state = Arc::new(AtomicU8::new(WAITS));
    let (tx, rx) = mpsc::channel();
    let (to, login, m, late) = (to.clone(), login.cloned(), m.clone(), state.clone());
    let thread = std::thread::Builder::new().name("notify-smtp".into()).spawn(move || {
        let _under_way = under_way;
        // A message that was given up is tried again, so this one may not go.
        let in_time = || late.compare_exchange(WAITS, GIVEN, Ordering::SeqCst, Ordering::SeqCst).is_ok();
        let _ = tx.send(talk(&to, login.as_ref(), &m, limit, &|| go_on() && in_time()));
    });
    if let Err(e) = thread {
        tracing::warn!("No thread to send an email: {}", e);
        return Outcome::Failed { code: "unreachable", status: None, again: true };
    }
    let mut came = rx.recv_timeout(limit * UNTIL_GIVEN);
    let given = || state.compare_exchange(WAITS, GIVEN_UP, Ordering::SeqCst, Ordering::SeqCst).is_err();
    if came == Err(mpsc::RecvTimeoutError::Timeout) && given() {
        // Not to be sent twice: it has the message, or gets it now.
        came = rx.recv_timeout(limit * (GIVING + recipients));
    }
    match came {
        Ok(outcome) => outcome,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            tracing::info!("Email not sent, timeout: the server took too long");
            timeout
        }
        // It panicked.
        Err(mpsc::RecvTimeoutError::Disconnected) => Outcome::Failed { code: "unreachable", status: None, again: false },
    }
}

fn talk(to: &Email, login: Option<&Login>, m: &Message, limit: Duration, go_on: &dyn Fn() -> bool) -> Outcome {
    let recipients: Vec<_> = to.to.iter().filter_map(|a| address(a)).collect();
    let Some(from) = address(&to.from).filter(|_| !to.host.is_empty() && !recipients.is_empty()) else {
        return NOT_SET_UP;
    };
    // Without its password this user would be refused, and a password in the
    // clear leaves this computer never.
    let in_the_clear = to.security == Security::None && !is_this_computer(&to.host);
    if login.is_none() != to.user.is_empty() || (login.is_some() && in_the_clear) {
        return NOT_SET_UP;
    }

    let id = format!("<{}@{}>", m.id, from.domain());
    let mut mail = lettre::Message::builder()
        .from(Mailbox::new(None, from))
        .subject(m.subject())
        // The same at every try, so that a server which has it already knows.
        .message_id(Some(id))
        .header(ContentType::TEXT_PLAIN);
    for a in recipients {
        mail = mail.to(Mailbox::new(None, a));
    }
    let mail = match mail.body(m.body()) {
        Ok(m) => m,
        Err(e) => {
            tracing::error!("The email could not be made: {}", e);
            return NOT_SET_UP;
        }
    };

    let failed = |step: &str, code: &'static str, e: lettre::transport::smtp::Error| {
        let code = if timed_out(&e) { "timeout" } else { code };
        let status: Option<u16> = e.status().map(u16::from);
        // What it says to a login is not quoted at all.
        let said = if step == "login" { String::new() } else { words(&e, &to.host) };
        tracing::info!("Email not sent, {} at {}: {} {}", code, step, status.unwrap_or(0), said);
        // Busy for now, and nothing against the password.
        let code = if step == "login" && status.is_some_and(|s| s < 500) { "rejected" } else { code };
        Outcome::Failed { code, status, again: code != "login" || status.is_none() }
    };
    // Not the name of this computer, which other programs send here.
    let hello = ClientId::Ipv4(std::net::Ipv4Addr::LOCALHOST);
    let host = bare(&to.host);
    let tls = match to.security {
        Security::None => None,
        _ => match TlsParameters::new(host.to_string()) {
            Ok(t) => Some(t),
            Err(e) => return failed("tls", "tls", e),
        },
    };

    let at_once = tls.as_ref().filter(|_| to.security == Security::Tls);
    let mut connection = match SmtpConnection::connect((host, to.port), Some(limit), &hello, at_once, None) {
        Ok(c) => c,
        Err(e) if e.status().is_some() => return failed("connect", "rejected", e),
        Err(e) => return failed("connect", if at_once.is_some() && !is_network(&e) { "tls" } else { "unreachable" }, e),
    };
    if let (Security::Starttls, Some(tls)) = (to.security, &tls) {
        if !connection.can_starttls() {
            connection.abort();
            tracing::info!("Email not sent: the server offers no STARTTLS");
            return Outcome::Failed { code: "tls", status: None, again: true };
        }
        if let Err(e) = connection.starttls(tls, &hello) {
            return failed("starttls", "tls", e);
        }
    }
    if let Some(login) = login {
        let credentials = Credentials::new(login.user.clone(), login.password.clone());
        if let Err(e) = connection.auth(&[Mechanism::Plain, Mechanism::Login], &credentials) {
            connection.abort();
            return failed("login", if is_network(&e) { "unreachable" } else { "login" }, e);
        }
    }
    if !go_on() {
        connection.abort();
        return Outcome::Held;
    }
    if let Err(e) = connection.send(mail.envelope(), &mail.formatted()) {
        return failed("message", if is_network(&e) { "unreachable" } else { "rejected" }, e);
    }
    // It has the message: what it says to the goodbye changes nothing.
    let _ = connection.set_timeout(Some(limit.min(Duration::from_secs(1))));
    let _ = connection.quit();
    Outcome::Sent
}

pub fn webhook(hook: &Hook, m: &Message, limit: Duration) -> Outcome {
    let Ok(url) = reqwest::Url::parse(&hook.url) else { return NOT_SET_UP };
    let host = url.host_str().unwrap_or_default().to_string();
    let https = url.scheme() == "https";
    let here = is_this_computer(&host);
    if !hook.secret.is_empty() && !https && !here {
        return NOT_SET_UP;
    }
    let mut client = reqwest::blocking::Client::builder()
        .timeout(limit)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("PlayoutTranscode");
    if here {
        client = client.no_proxy();
    }
    let mut request = match client.build() {
        Ok(c) => c.post(url).header("Content-Type", "application/json").body(m.json()),
        Err(e) => {
            tracing::error!("The webhook cannot be used: {}", e);
            return Outcome::Failed { code: "tls", status: None, again: true };
        }
    };
    if !hook.secret.is_empty() {
        request = request.bearer_auth(&hook.secret);
    }
    // The body of the answer is not read.
    match request.send().map(|r| r.status()) {
        Ok(s) if s.is_success() => Outcome::Sent,
        Ok(s) => {
            tracing::info!("Webhook not sent, rejected: {}", s.as_u16());
            Outcome::Failed { code: "rejected", status: Some(s.as_u16()), again: true }
        }
        Err(e) => {
            let e = e.without_url();
            let code = if e.is_timeout() {
                "timeout"
            } else if https && !is_network(&e) {
                "tls"
            } else {
                "unreachable"
            };
            tracing::info!("Webhook not sent, {}: {}", code, words(&e, &host));
            Outcome::Failed { code, status: None, again: true }
        }
    }
}

fn causes<'a>(e: &'a (dyn Error + 'static)) -> impl Iterator<Item = &'a (dyn Error + 'static)> {
    std::iter::successors(Some(e), |e: &&'a (dyn Error + 'static)| (*e).source())
}

fn timed_out(e: &(dyn Error + 'static)) -> bool {
    causes(e)
        .filter_map(|e| e.downcast_ref::<std::io::Error>())
        // What Linux calls it.
        .any(|e| matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock))
}

/// The name was not found, or the way there is closed; not what was said on it.
fn is_network(e: &(dyn Error + 'static)) -> bool {
    causes(e).any(|e| {
        let text = e.to_string();
        text.contains("dns error") || text.contains("resolve") || text.contains("lookup address")
            || e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                // Those of Winsock, a name that is not there too.
                e.raw_os_error().is_some_and(|c| (10_000..12_000).contains(&c))
                    || matches!(
                        e.kind(),
                        ErrorKind::ConnectionRefused
                            | ErrorKind::ConnectionReset
                            | ErrorKind::ConnectionAborted
                            | ErrorKind::BrokenPipe
                            | ErrorKind::HostUnreachable
                            | ErrorKind::NetworkUnreachable
                    )
            })
    })
}

/// What the log may have of it: no addresses, and on one line.
fn words(e: &(dyn Error + 'static), host: &str) -> String {
    let text = causes(e).map(|e| e.to_string()).collect::<Vec<_>>().join(": ");
    let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let words = text.split_whitespace().map(|w| {
        let shows = w.contains('@') || w.contains("://") || w.to_lowercase().contains(&host.to_lowercase());
        if shows && !host.is_empty() { "..." } else { w }
    });
    words.collect::<Vec<_>>().join(" ").chars().take(LOGGED_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::settings::{Language, Settings};
    use crate::notify::text::{message, Item};
    use crate::notify::Kind;

    fn silent() -> (std::net::TcpListener, Email, Message) {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let to = Email {
            host: "127.0.0.1".into(),
            port: server.local_addr().unwrap().port(),
            security: Security::Tls,
            from: "service@example.test".into(),
            to: vec!["nikos@example.test".into()],
            ..Settings::default().email
        };
        let item = Item { kind: Kind::Test, key: String::new(), name: String::new(), reason: "test".into(), at: String::new() };
        (server, to, message(Kind::Test, &[item], Language::En))
    }

    /// The connections are taken by the system and nobody reads them.
    #[test]
    fn a_server_that_is_silent_in_the_handshake_ends_and_does_not_pile_up() {
        let (server, to, m) = silent();
        let limit = Duration::from_millis(10);
        let timeout = Outcome::Failed { code: "timeout", status: None, again: true };
        let at = format!("127.0.0.1:{}", to.port);
        let there = || UNDER_WAY.lock().iter().filter(|(a, _)| *a == at).count();
        for _ in 0..HANGING.0 + 3 {
            assert_eq!(email(&to, None, &m, limit, || true), timeout);
        }
        assert_eq!(there(), HANGING.0);
        // Another server is not refused for it.
        assert!(UnderWay::begin("127.0.0.1:1".into()).is_some());
        // When it lets go of them, there is room again.
        drop(server);
        let start = Instant::now();
        while there() > 0 {
            assert!(start.elapsed() < Duration::from_secs(10), "{} still hang", there());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn the_log_gets_no_address_and_one_short_line() {
        let e = std::io::Error::other("550 5.1.1\r\n<nikos@example.test> unknown at MAIL.example.test, see https://x.test/a");
        assert_eq!(words(&e, "mail.example.test"), "550 5.1.1 ... unknown at ... see ...");
        assert_eq!(words(&std::io::Error::other("x".repeat(900)), "h").len(), LOGGED_CHARS);
    }
}
