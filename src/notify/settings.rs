//! `[notifications]` of `config.toml`.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub const MAX_RECIPIENTS: usize = 20;
const MAX_LOW_SPACE_GB: u64 = 1_000_000;

/// The section as it was read. A mistake in it never stops the service: then
/// nothing is told, and the page says why.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Notifications {
    /// What could be read of it.
    pub settings: Settings,
    pub broken: bool,
}

impl Notifications {
    pub fn unreadable() -> Self {
        Self { settings: Settings::default(), broken: true }
    }

    /// `None` when all of it is off because of a mistake.
    pub fn active(&self) -> Option<&Settings> {
        (!self.broken).then_some(&self.settings)
    }
}

impl From<Settings> for Notifications {
    fn from(settings: Settings) -> Self {
        let broken = !settings.problems().is_empty();
        Self { settings, broken }
    }
}

impl Serialize for Notifications {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.settings.serialize(s)
    }
}

impl<'de> Deserialize<'de> for Notifications {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // First as anything at all, which cannot fail on what it means.
        let read = toml::Value::deserialize(d)?.try_into::<Settings>();
        Ok(read.map_or_else(|_| Self::unreadable(), Self::from))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// 0: never.
    pub low_space_gb: u64,
    pub language: Language,
    pub event_log: bool,
    pub events: Events,
    pub email: Email,
    pub webhook: Webhook,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            low_space_gb: 500,
            language: Language::El,
            event_log: false,
            events: Events::default(),
            email: Email::default(),
            webhook: Webhook::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    El,
    En,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Events {
    pub job_failed: bool,
    pub low_space: bool,
    pub stopped: bool,
    pub job_done: bool,
}

impl Default for Events {
    fn default() -> Self {
        Self { job_failed: true, low_space: true, stopped: true, job_done: false }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    Starttls,
    Tls,
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Email {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub user: String,
    pub from: String,
    pub to: Vec<String>,
}

impl Default for Email {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: 587,
            security: Security::Starttls,
            user: String::new(),
            from: String::new(),
            to: Vec::new(),
        }
    }
}

/// Its address is a secret, and so it is not here.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Webhook {
    pub enabled: bool,
}

/// A setting that is refused, by the name and code the page knows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub key: &'static str,
    pub code: &'static str,
}

impl Settings {
    /// All that is wrong, apart from what is in the credential store.
    pub fn problems(&self) -> Vec<Problem> {
        let mut out = Vec::new();
        let mut refuse = |key, code| out.push(Problem { key, code });
        if self.low_space_gb > MAX_LOW_SPACE_GB {
            refuse("low_space_gb", "bad_value");
        }
        let e = &self.email;
        if e.host.is_empty() {
            if e.enabled {
                refuse("email.host", "required");
            }
        } else if !is_host(&e.host) {
            refuse("email.host", "bad_address");
        }
        if e.port == 0 {
            refuse("email.port", "bad_value");
        }
        if e.user.chars().any(char::is_control) || e.user.len() > 320 {
            refuse("email.user", "bad_value");
        }
        if e.from.is_empty() {
            if e.enabled {
                refuse("email.from", "required");
            }
        } else if address(&e.from).is_none() {
            refuse("email.from", "bad_address");
        }
        if e.to.is_empty() && e.enabled {
            refuse("email.to", "required");
        } else if e.to.len() > MAX_RECIPIENTS {
            refuse("email.to", "bad_value");
        } else if e.to.iter().any(|a| address(a).is_none()) {
            refuse("email.to", "bad_address");
        }
        out
    }
}

/// Plain ones only: not every server takes other letters in them.
pub fn address(text: &str) -> Option<lettre::Address> {
    text.is_ascii().then(|| text.parse().ok())?
}

fn is_host(host: &str) -> bool {
    let name = |h: &str| h.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    host.len() <= 253 && (name(host) || bare(host).parse::<std::net::Ipv6Addr>().is_ok())
}

/// Without the brackets of a v6 address.
pub fn bare(host: &str) -> &str {
    host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host)
}

pub fn is_this_computer(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || bare(host).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Notifications {
        #[derive(Deserialize)]
        struct File {
            #[serde(default)]
            notifications: Notifications,
        }
        toml::from_str::<File>(text).unwrap().notifications
    }

    #[test]
    fn nothing_said_is_all_off_and_not_broken() {
        for text in ["", "[notifications]", "[notifications.email]\nhost = 'mail.example.test'"] {
            let n = read(text);
            assert!(!n.broken && !n.settings.email.enabled && !n.settings.webhook.enabled && !n.settings.event_log);
            assert_eq!((n.settings.low_space_gb, n.settings.language), (500, Language::El));
        }
    }

    #[test]
    fn a_mistake_is_read_as_broken() {
        for text in [
            "notifications = 5",
            "[[notifications]]\nx = 1",
            "[notifications]\nlow_space_gb = 'much'",
            "[notifications]\nlow_space_gb = -1",
            "[notifications]\nlanguage = 'de'",
            "[notifications]\nevents = true",
            "[notifications.email]\nport = 99999",
            "[notifications.email]\nsecurity = 'ssl'",
            "[notifications.email]\nto = 'a@example.test'",
            "[notifications.email]\nenabled = true",
            "[notifications.email]\nfrom = 'nobody'",
            "[notifications.email]\nhost = 'a b'",
        ] {
            assert!(read(text).broken && read(text).active().is_none(), "{text}");
        }
    }

    #[test]
    fn what_is_this_computer() {
        for yes in ["localhost", "LOCALHOST", "127.0.0.1", "127.9.9.9", "::1", "[::1]"] {
            assert!(is_this_computer(yes), "{yes}");
        }
        for no in ["localhost.example.test", "127.0.0.1.example.test", "10.0.0.1", ""] {
            assert!(!is_this_computer(no), "{no}");
        }
    }
}
