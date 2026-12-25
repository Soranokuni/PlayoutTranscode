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
use std::time::Duration;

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

pub fn email(to: &Email, login: Option<&Login>, m: &Message, limit: Duration, go_on: &dyn Fn() -> bool) -> Outcome {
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

    #[test]
    fn the_log_gets_no_address_and_one_short_line() {
        let e = std::io::Error::other("550 5.1.1\r\n<nikos@example.test> unknown at MAIL.example.test, see https://x.test/a");
        assert_eq!(words(&e, "mail.example.test"), "550 5.1.1 ... unknown at ... see ...");
        assert_eq!(words(&std::io::Error::other("x".repeat(900)), "h").len(), LOGGED_CHARS);
    }
}
