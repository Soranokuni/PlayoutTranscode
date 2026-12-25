//! `/api/v2/notifications`: what is told and where, and a test message.

use super::secrets::{Hook, Login, Secrets, StoreError};
use super::send::Outcome;
use super::settings::{is_this_computer, Email, Problem, Security, Settings};
use super::text::{self, Item};
use super::{now, Channel, Inner, Kind, Notifications};
use crate::config_file;
use crate::server::{save_refused, AuditDetail, ServerState};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// Under the limit of every request, so that the page gets a reason.
const TEST_LIMIT: Duration = Duration::from_secs(25);

fn answer(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn error(status: StatusCode, code: &str) -> Response {
    answer(status, json!({ "error": code }))
}

fn invalid(errors: &[Problem]) -> Response {
    answer(StatusCode::UNPROCESSABLE_ENTITY, json!({ "error": "invalid", "errors": errors }))
}

fn no_store(_: StoreError) -> Box<Response> {
    Box::new(error(StatusCode::INTERNAL_SERVER_ERROR, "credential_store"))
}

fn not_running() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "not_running")
}

/// Blocking. A store that does not answer has nothing for us, which is also
/// what a message would find.
fn shown(inner: &Inner, n: &Notifications) -> Value {
    let s = &n.settings;
    let login = inner.secrets.login().ok().flatten().filter(|l| l.is_for(&s.email));
    let hook = inner.secrets.hook().ok().flatten();
    let mut out = json!({
        "events": s.events,
        "low_space_gb": s.low_space_gb,
        "language": s.language,
        "event_log": s.event_log,
        "email": s.email,
        "webhook": {
            "enabled": s.webhook.enabled,
            "host": hook.as_ref().and_then(|h| h.host()),
            "url_set": hook.is_some(),
            "secret_set": hook.is_some_and(|h| !h.secret.is_empty()),
        },
    });
    out["email"]["password_set"] = login.is_some().into();
    if n.broken {
        out["broken"] = true.into();
    }
    out
}

/// The newest result of each channel.
async fn last(pool: &SqlitePool) -> Result<Vec<Value>, sqlx::Error> {
    let mut out = Vec::new();
    for channel in Channel::ALL {
        let row: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT done_at, error FROM notice_messages WHERE channel = ?1 AND done_at IS NOT NULL
             ORDER BY done_at DESC, id DESC LIMIT 1",
        )
        .bind(channel.as_str())
        .fetch_optional(pool)
        .await?;
        let Some((at, error)) = row else { continue };
        let mut one = json!({ "channel": channel.as_str(), "at": at, "ok": error.is_none() });
        if let Some(error) = error {
            one["error"] = error.into();
        }
        out.push(one);
    }
    Ok(out)
}

async fn with_last(pool: &SqlitePool, mut body: Value) -> Response {
    match last(pool).await {
        Ok(last) => {
            body["last"] = last.into();
            Json(body).into_response()
        }
        Err(e) => {
            tracing::error!("DB error on the notifications: {}", e);
            error(StatusCode::INTERNAL_SERVER_ERROR, "database error")
        }
    }
}

pub(crate) async fn get(State(state): State<ServerState>) -> Response {
    let Some(inner) = state.service_handle.notices.inner() else { return not_running() };
    let n = state.config.lock().notifications.clone();
    match tokio::task::spawn_blocking(move || shown(&inner, &n)).await {
        Ok(body) => with_last(&state.pool, body).await,
        Err(e) => {
            tracing::error!("Reading the notifications failed: {}", e);
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    }
}

/// The body is read by hand: serde's own refusal quotes the value it did not
/// like, and one of these is a password.
pub(crate) async fn put(State(state): State<ServerState>, Json(body): Json<Value>) -> Response {
    let Some(inner) = state.service_handle.notices.inner() else { return not_running() };
    // One change of config.toml at a time, whoever makes it.
    let path = state.config_file.clone().lock_owned().await;
    let pool = state.pool.clone();
    // Goes on when the client leaves: file, memory and store must agree.
    let work = tokio::task::spawn_blocking(move || {
        change(&state, &inner, &path, &body).map(|detail| (detail, shown(&inner, &state.config.lock().notifications.clone())))
    });
    match work.await {
        Ok(Ok((detail, body))) => (axum::Extension(detail), with_last(&pool, body).await).into_response(),
        Ok(Err(refused)) => *refused,
        Err(e) => {
            tracing::error!("Changing the notifications failed: {}", e);
            error(StatusCode::INTERNAL_SERVER_ERROR, "config_save_failed")
        }
    }
}

struct Sent {
    settings: Settings,
    password: Option<String>,
    url: Option<String>,
    secret: Option<String>,
    errors: Vec<Problem>,
}

/// The settings with what was sent. Null is not sent.
fn merge(current: &Settings, body: &Value) -> Sent {
    let mut s = current.clone();
    let mut errors = Vec::new();
    fn take<T: DeserializeOwned>(body: &Value, key: &'static str, into: &mut T, errors: &mut Vec<Problem>) {
        let sent = key.split('.').try_fold(body, |v, part| v.get(part)).filter(|v| !v.is_null());
        match sent.map(|v| T::deserialize(v)) {
            Some(Ok(v)) => *into = v,
            Some(Err(_)) => errors.push(Problem { key, code: "bad_value" }),
            None => {}
        }
    }
    for section in ["events", "email", "webhook"] {
        if body.get(section).is_some_and(|v| !v.is_null() && !v.is_object()) {
            errors.push(Problem { key: section, code: "bad_value" });
        }
    }
    take(body, "low_space_gb", &mut s.low_space_gb, &mut errors);
    take(body, "language", &mut s.language, &mut errors);
    take(body, "event_log", &mut s.event_log, &mut errors);
    take(body, "events.job_failed", &mut s.events.job_failed, &mut errors);
    take(body, "events.low_space", &mut s.events.low_space, &mut errors);
    take(body, "events.stopped", &mut s.events.stopped, &mut errors);
    take(body, "events.job_done", &mut s.events.job_done, &mut errors);
    take(body, "email.enabled", &mut s.email.enabled, &mut errors);
    take(body, "email.host", &mut s.email.host, &mut errors);
    take(body, "email.port", &mut s.email.port, &mut errors);
    take(body, "email.security", &mut s.email.security, &mut errors);
    take(body, "email.user", &mut s.email.user, &mut errors);
    take(body, "email.from", &mut s.email.from, &mut errors);
    take(body, "email.to", &mut s.email.to, &mut errors);
    take(body, "webhook.enabled", &mut s.webhook.enabled, &mut errors);
    for text in [&mut s.email.host, &mut s.email.user, &mut s.email.from].into_iter().chain(&mut s.email.to) {
        *text = text.trim().to_string();
    }
    let (mut password, mut url, mut secret) = (None, None, None);
    take(body, "email.password", &mut password, &mut errors);
    take(body, "webhook.url", &mut url, &mut errors);
    take(body, "webhook.secret", &mut secret, &mut errors);
    let url = url.map(|u: String| u.trim().to_string());
    Sent { settings: s, password, url, secret, errors }
}

/// The password that is kept afterwards. The old one only for the same server
/// and the same user: otherwise whoever reaches the page could have it sent to
/// a server of their own.
fn login_after(email: &Email, sent: &Option<String>, stored: Option<&Login>, errors: &mut Vec<Problem>) -> Option<Login> {
    let mut refuse = |key, code| errors.push(Problem { key, code });
    let login = match sent.as_deref() {
        Some("") => None,
        Some(password) => {
            let login = Login::new(email, password.to_string());
            if email.user.is_empty() {
                refuse("email.user", "required");
            }
            if password.chars().any(char::is_control) || !Secrets::fits(&login) {
                refuse("email.password", "bad_value");
            }
            Some(login)
        }
        None => stored.filter(|l| l.is_for(email)).cloned(),
    };
    if login.is_some() && email.security == Security::None && !is_this_computer(&email.host) {
        refuse("email.security", "needs_security");
    }
    login
}

/// The same for the webhook, whose secret goes with its address.
fn hook_after(enabled: bool, sent: &Sent, stored: Option<&Hook>, errors: &mut Vec<Problem>) -> Option<Hook> {
    let mut refuse = |key, code| errors.push(Problem { key, code });
    let old = |url: &str| stored.filter(|h| h.url == url).map(|h| h.secret.clone()).unwrap_or_default();
    let hook = match sent.url.as_deref() {
        Some("") => None,
        Some(url) => Some(Hook { url: url.to_string(), secret: sent.secret.clone().unwrap_or_else(|| old(url)) }),
        None => stored.map(|h| Hook { url: h.url.clone(), secret: sent.secret.clone().unwrap_or_else(|| h.secret.clone()) }),
    };
    let Some(hook) = hook else {
        if enabled || sent.secret.as_ref().is_some_and(|s| !s.is_empty()) {
            refuse("webhook.url", "required");
        }
        return None;
    };
    let url = reqwest::Url::parse(&hook.url).ok().filter(|u| {
        matches!(u.scheme(), "http" | "https") && u.host_str().is_some_and(|h| !h.is_empty()) && u.username().is_empty() && u.password().is_none()
    });
    match &url {
        None => refuse("webhook.url", "bad_address"),
        Some(u) if u.scheme() == "http" && !hook.secret.is_empty() && !is_this_computer(u.host_str().unwrap_or_default()) => {
            refuse("webhook.url", "needs_security");
        }
        Some(_) if !Secrets::fits(&hook) => refuse("webhook.url", "bad_value"),
        Some(_) => {}
    }
    // It goes in a header.
    if !hook.secret.chars().all(|c| c.is_ascii_graphic()) {
        refuse("webhook.secret", "bad_value");
    }
    Some(hook)
}

fn change(state: &ServerState, inner: &Inner, path: &Path, body: &Value) -> Result<AuditDetail, Box<Response>> {
    let current = state.config.lock().clone();
    let old = &current.notifications.settings;
    let mut sent = merge(old, body);
    let stored_login = inner.secrets.login().map_err(no_store)?;
    let stored_hook = inner.secrets.hook().map_err(no_store)?;
    let mut errors = std::mem::take(&mut sent.errors);
    errors.extend(sent.settings.problems());
    login_after(&sent.settings.email, &sent.password, stored_login.as_ref(), &mut errors);
    hook_after(sent.settings.webhook.enabled, &sent, stored_hook.as_ref(), &mut errors);
    let mut listed = Vec::new();
    errors.retain(|e| !listed.contains(&e.key) && { listed.push(e.key); true });
    if !errors.is_empty() {
        return Err(Box::new(invalid(&errors)));
    }

    let plan = config_file::plan_notifications(path, old, &sent.settings).map_err(|e| Box::new(save_refused(path, e)))?;
    // The file may say something else than what was sent, if somebody edited it
    // meanwhile. The password has to go with what will hold.
    let new = &plan.result.settings;
    let login = login_after(&new.email, &sent.password, stored_login.as_ref(), &mut errors);
    let hook = hook_after(new.webhook.enabled, &sent, stored_hook.as_ref(), &mut errors);
    if plan.result.broken || !errors.is_empty() {
        let why = "what was changed by hand in [notifications] does not go with this".to_string();
        return Err(Box::new(save_refused(path, config_file::SaveError::Changed(why))));
    }

    // The old password is gone before the new address holds, and nothing is
    // sent in between.
    let _one = inner.changing.lock();
    let put_back = || {
        let login = inner.secrets.put_login(stored_login.as_ref());
        let hook = inner.secrets.put_hook(stored_hook.as_ref());
        if login.is_err() || hook.is_err() {
            tracing::error!("The old secrets of the notifications could not be put back; they have to be typed again");
        }
    };
    if login != stored_login {
        inner.secrets.put_login(login.as_ref()).map_err(no_store)?;
    }
    if hook != stored_hook {
        if let Err(e) = inner.secrets.put_hook(hook.as_ref()) {
            put_back();
            return Err(no_store(e));
        }
    }
    if let Err(e) = plan.write(path, &current) {
        put_back();
        return Err(Box::new(save_refused(path, e)));
    }
    let mut changed = changed_keys(&json!(old), &json!(new));
    let secret = |changed: bool, key: &str| changed.then(|| key.to_string());
    changed.extend(secret(login != stored_login, "email.password"));
    let (a, b) = (stored_hook.as_ref(), hook.as_ref());
    changed.extend(secret(a.map(|h| &h.url) != b.map(|h| &h.url), "webhook.url"));
    changed.extend(secret(a.map(|h| &h.secret) != b.map(|h| &h.secret), "webhook.secret"));
    state.config.lock().notifications = plan.result.clone();
    Ok(AuditDetail::new("/api/v2/notifications", changed.join(" ")))
}

/// Names only: whose address it is, is nobody's business.
fn changed_keys(old: &Value, new: &Value) -> Vec<String> {
    let Some(new) = new.as_object() else { return Vec::new() };
    let below = |key: &String, value: &Value| match value.is_object() {
        true => changed_keys(&old[key], value).into_iter().map(|k| format!("{key}.{k}")).collect(),
        false if old[key] != *value => vec![key.clone()],
        false => Vec::new(),
    };
    new.iter().flat_map(|(k, v)| below(k, v)).collect()
}

/// Sends with what is saved, also while the channel is off.
pub(crate) async fn post_test(State(state): State<ServerState>, Json(body): Json<Value>) -> Response {
    let Some(inner) = state.service_handle.notices.inner() else { return not_running() };
    let Some(channel) = body.get("channel").and_then(|c| c.as_str()).and_then(Channel::from_str) else {
        return invalid(&[Problem { key: "channel", code: "bad_value" }]);
    };
    {
        let mut test = inner.test.lock();
        let (at, runs) = *test;
        if runs || at.is_some_and(|at| at.elapsed() < inner.times.test) {
            return answer(StatusCode::TOO_MANY_REQUESTS, json!({ "ok": false, "error": "busy" }));
        }
        *test = (Some(Instant::now()), true);
    }
    let language = state.config.lock().notifications.settings.language;
    let item = Item { kind: Kind::Test, key: String::new(), name: String::new(), reason: "test".into(), at: now() };
    let message = text::message(Kind::Test, &[item], language);
    // Goes on when the client leaves, or when it takes too long for an answer.
    let work = tokio::spawn(async move {
        let outcome = send_test(&inner, channel, message).await;
        *inner.test.lock() = (Some(Instant::now()), false);
        outcome
    });
    let outcome = match tokio::time::timeout(TEST_LIMIT, work).await {
        Ok(Ok(outcome)) => outcome,
        _ => Outcome::Failed { code: "timeout", status: None, again: false },
    };
    let mut body = json!({ "ok": outcome == Outcome::Sent });
    if let Outcome::Failed { code, status, .. } = outcome {
        body["error"] = code.into();
        if let Some(status) = status {
            body["status"] = status.into();
        }
    } else if outcome != Outcome::Sent {
        body["error"] = "unreachable".into();
    }
    Json(body).into_response()
}

async fn send_test(inner: &Arc<Inner>, channel: Channel, message: text::Message) -> Outcome {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let (own, m) = (inner.clone(), message.clone());
    let thread = std::thread::Builder::new().name("notify-test".into()).spawn(move || {
        let _ = tx.send(own.send(channel, &m, true));
    });
    if let Err(e) = thread {
        tracing::warn!("No thread for a test message: {}", e);
    }
    let failed = Outcome::Failed { code: "unreachable", status: None, again: false };
    let outcome = rx.await.unwrap_or(failed);
    let (state, code) = match outcome {
        Outcome::Sent => ("sent", None),
        Outcome::Failed { code, .. } => ("failed", Some(code)),
        Outcome::Held | Outcome::Dropped => return outcome,
    };
    let written = sqlx::query(
        "INSERT INTO notice_messages (channel, kind, at, body, state, error, done_at) VALUES (?1, 'test', ?2, '', ?3, ?4, ?2)",
    )
    .bind(channel.as_str())
    .bind(now())
    .bind(state)
    .bind(code)
    .execute(&*inner.pool)
    .await;
    if let Err(e) = written {
        tracing::error!("Could not write down a test message: {}", e);
    }
    outcome
}
