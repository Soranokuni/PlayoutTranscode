//! Tells the operator when something goes wrong: in an open page, by email, to
//! a webhook and in the Windows Event Log.
//!
//! Whoever has something to tell puts it in a queue and goes on. One task
//! collects what happens within a minute into one message, and each channel has
//! one thread at a time that sends. Nothing here is waited for by the ingest,
//! and a stop of the service waits a second at most.
//!
//! What was told, and what is still to be sent, is in the registry, so that a
//! restart neither repeats nor forgets it.

pub(crate) mod api;
mod secrets;
mod send;
mod settings;
mod text;
mod watch;

pub use secrets::{CredentialManager, SecretStore, StoreError};
pub use settings::{Notifications, Settings};
pub use watch::{real_room, Room};

use crate::config::AppConfig;
use crate::db;
use crate::jobs::{JobPhase, JobQueue, JobRecord};
use crate::service_handle::ServiceHandle;
use parking_lot::Mutex;
use secrets::Secrets;
use send::{Outcome, NOT_SET_UP};
use sqlx::SqlitePool;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use text::{Item, Message};
use tokio::sync::mpsc;
use tokio::time::Instant;

const QUEUE: usize = 100;
const TRIES: usize = 3;
const KEPT_DAYS: i64 = 90;
/// How long a stop waits for what is being sent.
const LAST_WORDS: Duration = Duration::from_secs(1);
/// How long after one a service that keeps falling down is not news again.
const LOOP_MINUTES: i64 = 60;
/// Since when the service runs (RFC 3339); empty after somebody ended it.
const META_RUNNING: &str = "running_since";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    JobFailed,
    LowSpace,
    Stopped,
    /// For open pages only.
    JobDone,
    Test,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::JobFailed => "job_failed",
            Kind::LowSpace => "low_space",
            Kind::Stopped => "stopped",
            Kind::JobDone => "job_done",
            Kind::Test => "test",
        }
    }

    fn from_str(text: &str) -> Option<Self> {
        [Kind::JobFailed, Kind::LowSpace, Kind::Stopped].into_iter().find(|k| k.as_str() == text)
    }

    fn is_on(self, s: &Settings) -> bool {
        match self {
            Kind::JobFailed => s.events.job_failed,
            Kind::LowSpace => s.events.low_space,
            Kind::Stopped => s.events.stopped,
            Kind::JobDone => s.events.job_done,
            Kind::Test => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Channel {
    Email,
    Webhook,
}

impl Channel {
    const ALL: [Channel; 2] = [Channel::Email, Channel::Webhook];

    fn as_str(self) -> &'static str {
        match self {
            Channel::Email => "email",
            Channel::Webhook => "webhook",
        }
    }

    fn from_str(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == text)
    }

    fn is_on(self, s: &Settings) -> bool {
        match self {
            Channel::Email => s.email.enabled,
            Channel::Webhook => s.webhook.enabled,
        }
    }
}

/// Shorter ones are for the tests.
#[derive(Debug, Clone)]
pub struct Times {
    /// What happens within it goes in one message.
    pub together: Duration,
    /// Before the second and before the third try.
    pub retries: [Duration; 2],
    /// Between two looks at the folders and the ingest.
    pub look: Duration,
    /// Between two looks at the free space.
    pub space: Duration,
    /// How long a folder may be away before it is told.
    pub away: Duration,
    pub email: Duration,
    pub webhook: Duration,
    /// Between two test messages.
    pub test: Duration,
}

impl Default for Times {
    fn default() -> Self {
        let secs = Duration::from_secs;
        Self {
            together: secs(60),
            retries: [secs(60), secs(300)],
            look: secs(60),
            space: secs(300),
            away: secs(300),
            email: secs(15),
            webhook: secs(10),
            test: secs(5),
        }
    }
}

pub struct Deps {
    pub pool: Arc<SqlitePool>,
    pub config: Arc<Mutex<AppConfig>>,
    pub jobs: JobQueue,
    pub handle: ServiceHandle,
    pub secrets: Arc<dyn SecretStore>,
    /// Writes one entry to the Windows Event Log.
    pub event_log: fn(&str),
    pub room: Room,
    pub times: Times,
    /// When this run of the service began (RFC 3339). What failed before is
    /// not news.
    pub began: String,
}

/// Part of the service handle; does nothing until it is started.
#[derive(Clone, Default)]
pub struct Notices(Arc<OnceLock<Arc<Inner>>>);

struct Inner {
    pool: Arc<SqlitePool>,
    config: Arc<Mutex<AppConfig>>,
    secrets: Secrets,
    times: Times,
    /// Held while address and password change, and while both are read.
    changing: Mutex<()>,
    closing: Arc<AtomicBool>,
    /// Somebody ended the service, and that is not written down yet.
    end_not_written: AtomicBool,
    close: tokio::sync::Notify,
    /// The last test message, and whether it is still being sent.
    test: Mutex<(Option<Instant>, bool)>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Inner {
    async fn write_the_end(&self) {
        match db::meta_set(&self.pool, META_RUNNING, "").await {
            Ok(_) => self.end_not_written.store(false, Ordering::SeqCst),
            Err(e) => tracing::error!("Could not record that the service was closed: {}", e),
        }
    }

    fn wants(&self, kind: Kind) -> bool {
        self.config.lock().notifications.active().is_some_and(|s| kind.is_on(s))
    }

    /// Blocking. `wanted`: a message somebody asked for, also while the channel
    /// is off.
    fn send(&self, channel: Channel, m: &Message, wanted: bool) -> Outcome {
        let closing = self.closing.clone();
        let go_on = move || !closing.load(Ordering::SeqCst);
        if !go_on() {
            return Outcome::Held;
        }
        // Address and password in one look, at every try.
        let one = self.changing.lock();
        let Some(s) = self.config.lock().notifications.active().cloned() else {
            return if wanted { NOT_SET_UP } else { Outcome::Dropped };
        };
        if !wanted && !channel.is_on(&s) {
            return Outcome::Dropped;
        }
        let no_store = Outcome::Failed { code: "not_set_up", status: None, again: true };
        match channel {
            Channel::Email => {
                let Ok(login) = self.secrets.login() else { return no_store };
                drop(one);
                let login = login.filter(|l| l.is_for(&s.email));
                send::email(&s.email, login.as_ref(), m, self.times.email, go_on)
            }
            Channel::Webhook => {
                let Ok(hook) = self.secrets.hook() else { return no_store };
                drop(one);
                hook.map_or(NOT_SET_UP, |hook| send::webhook(&hook, m, self.times.webhook))
            }
        }
    }
}

impl Notices {
    fn inner(&self) -> Option<Arc<Inner>> {
        self.0.get().cloned()
    }

    /// Once, when nothing can refuse the start of the service any more.
    pub async fn start(&self, deps: Deps) {
        let (tx, rx) = mpsc::channel(QUEUE);
        let inner = Arc::new(Inner {
            pool: deps.pool.clone(),
            config: deps.config.clone(),
            secrets: Secrets(deps.secrets.clone()),
            times: deps.times.clone(),
            changing: Mutex::default(),
            closing: Arc::default(),
            end_not_written: AtomicBool::new(false),
            close: tokio::sync::Notify::new(),
            test: Mutex::default(),
            tasks: Mutex::default(),
        });
        if self.0.set(inner.clone()).is_err() {
            return;
        }
        if deps.config.lock().notifications.broken {
            tracing::warn!("[notifications] in config.toml has a mistake, so nobody is told of a problem. Save them in the web UI to correct it");
        }

        let post = Post { tx: tx.clone(), full: Arc::default() };
        let (own, began) = (post.clone(), deps.began.clone());
        // Those that failed while the service started, before it was listening.
        deps.jobs.when_one_ends(Box::new(move |job, fault| own.job(job, fault)));
        for job in deps.jobs.failed().iter().filter(|j| j.finished_at.as_deref() >= Some(began.as_str())) {
            post.job(job, None);
        }
        match db::meta_get(&deps.pool, META_RUNNING).await {
            Ok(Some(since)) if !since.is_empty() && !fell_down_lately(&deps.pool).await => post.put(Item {
                kind: Kind::Stopped,
                key: format!("unclean:{since}"),
                name: String::new(),
                reason: "unclean".into(),
                at: now(),
            }),
            Ok(_) => {}
            Err(e) => tracing::error!("Could not read how the last run ended: {}", e),
        }
        if let Err(e) = db::meta_set(&deps.pool, META_RUNNING, &deps.began).await {
            tracing::error!("Could not record that the service runs: {}", e);
        }

        let watch = tokio::spawn(watch::watch(inner.clone(), deps.handle, deps.room, tx));
        let clerk = Clerk {
            inner: inner.clone(),
            jobs: deps.jobs,
            event_log: deps.event_log,
            together: Vec::new(),
            waiting: Vec::new(),
            busy: Vec::new(),
            last_id: 0,
        };
        let clerk = tokio::spawn(clerk.work(rx));
        inner.tasks.lock().extend([watch, clerk]);
    }

    /// Somebody ends the service, or Windows does. At once: there may be no
    /// time for the rest of the stop.
    pub async fn ends_as_asked(&self) {
        let Some(inner) = self.inner() else { return };
        inner.end_not_written.store(true, Ordering::SeqCst);
        // A registry that is busy must not hold up the stop: `stop` tries again.
        let _ = tokio::time::timeout(LAST_WORDS, inner.write_the_end()).await;
    }

    /// What was not sent by then is sent after the next start.
    pub async fn stop(&self) {
        let Some(inner) = self.inner() else { return };
        inner.closing.store(true, Ordering::SeqCst);
        inner.close.notify_one();
        let tasks = std::mem::take(&mut *inner.tasks.lock());
        let mut tasks = tasks.into_iter();
        if let Some(watch) = tasks.next() {
            watch.abort();
        }
        for clerk in tasks {
            if tokio::time::timeout(LAST_WORDS + Duration::from_millis(500), clerk).await.is_err() {
                tracing::warn!("The notifications did not stop in time");
            }
        }
        if inner.end_not_written.load(Ordering::SeqCst) {
            let _ = tokio::time::timeout(LAST_WORDS, inner.write_the_end()).await;
        }
    }
}

/// Windows starts it again and again, and that is one problem.
async fn fell_down_lately(pool: &SqlitePool) -> bool {
    let from = (chrono::Utc::now() - chrono::Duration::minutes(LOOP_MINUTES)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM notices WHERE key LIKE 'unclean:%' AND at > ?1)")
        .bind(from)
        .fetch_one(pool)
        .await
        .unwrap_or(false)
}

/// Where the rest of the service leaves what is to be told. Never waits.
#[derive(Clone)]
struct Post {
    tx: mpsc::Sender<Item>,
    full: Arc<AtomicBool>,
}

impl Post {
    fn put(&self, item: Item) {
        match self.tx.try_send(item) {
            Ok(()) => self.full.store(false, Ordering::Relaxed),
            Err(mpsc::error::TrySendError::Full(_)) => {
                if !self.full.swap(true, Ordering::Relaxed) {
                    tracing::warn!("Too much to tell at once: some notifications are left out");
                }
            }
            // The service is closing.
            Err(mpsc::error::TrySendError::Closed(_)) => {}
        }
    }

    /// `fault`: what the check found in a file that was published all the same.
    fn job(&self, job: &JobRecord, fault: Option<&str>) {
        let (kind, reason) = match (job.phase, fault) {
            (JobPhase::Failed, _) => (Kind::JobFailed, why(job)),
            (_, Some(fault)) => (Kind::JobFailed, fault.to_string()),
            _ => (Kind::JobDone, String::new()),
        };
        // A retry has a time of its own, and this one keeps it over a restart.
        let run = job.work_started_at.as_deref().or(job.started_at.as_deref()).unwrap_or_default();
        self.put(Item {
            kind,
            key: format!("job:{}:{run}", job.id),
            name: text::file_name(&job.input_path),
            reason,
            at: now(),
        });
    }
}

/// The code the page shows, or the closer one that is in the error.
fn why(job: &JobRecord) -> String {
    let category = job.error_category.as_deref().unwrap_or("transcode_failure");
    if !matches!(category, "validation_failure" | "transcode_failure" | "probe_failure") {
        return category.to_string();
    }
    let error = job.error.as_deref().unwrap_or_default();
    match crate::processor::permanent_failure_code(error, category == "validation_failure") {
        "ingest_failed_permanently" => category.to_string(),
        code => code.to_string(),
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// A message on its way to one channel.
struct Delivery {
    id: i64,
    channel: Channel,
    message: Message,
    tries: usize,
    due: Instant,
}

/// The one task that collects, writes down and hands out.
struct Clerk {
    inner: Arc<Inner>,
    jobs: JobQueue,
    event_log: fn(&str),
    /// What is collected, and until when.
    together: Vec<(Kind, Instant, Vec<Item>)>,
    waiting: Vec<Delivery>,
    /// The channels whose thread has not come back.
    busy: Vec<Channel>,
    last_id: i64,
}

impl Clerk {
    async fn work(mut self, mut rx: mpsc::Receiver<Item>) {
        let (done_tx, mut done) = mpsc::unbounded_channel();
        if let Err(e) = self.pick_up().await {
            tracing::error!("Could not read what was still to be told: {}", e);
        }
        while !self.inner.closing.load(Ordering::SeqCst) {
            self.hand_out(&done_tx);
            let collected = self.together.iter().map(|(_, until, _)| *until);
            let due = self.waiting.iter().filter(|d| !self.busy.contains(&d.channel)).map(|d| d.due);
            let next = collected.chain(due).min();
            tokio::select! {
                _ = self.inner.close.notified() => break,
                Some((id, outcome)) = done.recv() => self.came_back(id, outcome).await,
                Some(item) = rx.recv() => self.take(item).await,
                _ = tokio::time::sleep_until(next.unwrap_or_else(Instant::now)), if next.is_some() => {}
            }
            // What has happened by now goes along. Each is written down first, and where
            // that takes longer than the collecting, each would be a message of its own.
            if self.together.iter().any(|(_, until, _)| *until <= Instant::now()) {
                for _ in 0..rx.len() {
                    let Ok(item) = rx.try_recv() else { break };
                    self.take(item).await;
                }
            }
            let now = Instant::now();
            while let Some(i) = self.together.iter().position(|(_, until, _)| *until <= now) {
                let (kind, _, items) = self.together.swap_remove(i);
                self.tell(kind, items).await;
            }
        }
        // Written down, all of it is told after the next start.
        while let Ok(item) = rx.try_recv() {
            self.take(item).await;
        }
        let last_words = async {
            while !self.busy.is_empty() {
                let Some((id, outcome)) = done.recv().await else { break };
                self.came_back(id, outcome).await;
            }
        };
        let _ = tokio::time::timeout(LAST_WORDS, last_words).await;
    }

    /// What the last run left.
    async fn pick_up(&mut self) -> Result<(), sqlx::Error> {
        let pool = self.inner.pool.clone();
        self.forget_old(&mut *pool.acquire().await?).await?;

        type Row = (String, String, String, String, String);
        let rows: Vec<Row> = sqlx::query_as("SELECT kind, key, name, reason, at FROM notices WHERE told = 0 ORDER BY at")
            .fetch_all(&*pool)
            .await?;
        for (kind, key, name, reason, at) in rows {
            if let Some(kind) = Kind::from_str(&kind) {
                self.collect(Item { kind, key, name, reason, at });
            }
        }
        let rows: Vec<(i64, String, String, i64)> =
            sqlx::query_as("SELECT id, channel, body, tries FROM notice_messages WHERE state = 'waiting' ORDER BY id")
                .fetch_all(&*pool)
                .await?;
        for (id, channel, body, tries) in rows {
            let (Some(channel), Ok(message)) = (Channel::from_str(&channel), serde_json::from_str(&body)) else { continue };
            self.waiting.push(Delivery { id, channel, message, tries: tries as usize, due: Instant::now() });
        }
        Ok(())
    }

    async fn forget_old(&self, db: &mut sqlx::SqliteConnection) -> Result<(), sqlx::Error> {
        let old = (chrono::Utc::now() - chrono::Duration::days(KEPT_DAYS)).to_rfc3339();
        sqlx::query("DELETE FROM notices WHERE at < ?1").bind(&old).execute(&mut *db).await?;
        sqlx::query("DELETE FROM notice_messages WHERE at < ?1").bind(&old).execute(&mut *db).await?;
        Ok(())
    }

    fn collect(&mut self, item: Item) {
        match self.together.iter_mut().find(|(kind, ..)| *kind == item.kind) {
            Some((_, _, items)) => items.push(item),
            None => {
                // From when it happened, over a restart too: a service that falls
                // down every minute would else never get to tell it.
                let at = chrono::DateTime::parse_from_rfc3339(&item.at).unwrap_or_default();
                let age = (chrono::Utc::now() - at.to_utc()).to_std().unwrap_or_default();
                let left = self.inner.times.together.saturating_sub(age);
                self.together.push((item.kind, Instant::now() + left, vec![item]));
            }
        }
    }

    async fn take(&mut self, item: Item) {
        if !self.inner.wants(item.kind) {
            return;
        }
        if item.kind != Kind::JobDone {
            let new = sqlx::query("INSERT OR IGNORE INTO notices (key, kind, name, reason, at) VALUES (?1, ?2, ?3, ?4, ?5)")
                .bind(&item.key)
                .bind(item.kind.as_str())
                .bind(&item.name)
                .bind(&item.reason)
                .bind(&item.at)
                .execute(&*self.inner.pool)
                .await;
            match new {
                Ok(r) if r.rows_affected() == 0 => return,
                Ok(_) => {}
                // Better told twice than not at all.
                Err(e) => tracing::error!("Could not write down what is to be told: {}", e),
            }
        }
        self.collect(item);
    }

    /// One message, to everybody who is on.
    async fn tell(&mut self, kind: Kind, items: Vec<Item>) {
        let settings = self.inner.config.lock().notifications.active().cloned();
        let settings = settings.filter(|s| kind.is_on(s));
        let message = settings.as_ref().map(|s| text::message(kind, &items, s.language));
        if kind != Kind::JobDone {
            let channels = Channel::ALL.into_iter().filter(|c| settings.as_ref().is_some_and(|s| c.is_on(s)));
            let channels: Vec<_> = channels.collect();
            match self.write_down(&items, message.as_ref(), &channels).await {
                Ok(new) => self.waiting.extend(new),
                Err(e) => {
                    tracing::error!("Could not write down a notification, trying again: {}", e);
                    self.together.push((kind, Instant::now() + self.inner.times.together, items));
                    return;
                }
            }
        }
        let (Some(settings), Some(message)) = (settings, message) else { return };
        // Not one that an open page has shown already, after a restart either.
        self.last_id = (self.last_id + 1).max(chrono::Utc::now().timestamp_millis());
        let event = serde_json::json!({
            "id": self.last_id, "kind": message.kind, "title": message.title, "message": message.message,
        });
        self.jobs.broadcast("notice", &event.to_string());
        if settings.event_log && kind != Kind::JobDone {
            let (log, text) = (self.event_log, format!("{}\r\n\r\n{}", message.title, message.message));
            let _ = std::thread::Builder::new().name("event-log".into()).spawn(move || log(&text));
        }
    }

    async fn write_down(&self, items: &[Item], message: Option<&Message>, to: &[Channel]) -> Result<Vec<Delivery>, sqlx::Error> {
        let mut new = Vec::new();
        let mut tx = self.inner.pool.begin().await?;
        self.forget_old(&mut tx).await?;
        for item in items {
            sqlx::query("UPDATE notices SET told = 1 WHERE key = ?1").bind(&item.key).execute(&mut *tx).await?;
        }
        for (channel, message) in to.iter().filter_map(|c| Some((*c, message?))) {
            let row = sqlx::query("INSERT INTO notice_messages (channel, kind, at, body, state) VALUES (?1, ?2, ?3, ?4, 'waiting')")
                .bind(channel.as_str())
                .bind(&message.kind)
                .bind(now())
                .bind(serde_json::to_string(message).unwrap_or_default())
                .execute(&mut *tx)
                .await?;
            let id = row.last_insert_rowid();
            new.push(Delivery { id, channel, message: message.clone(), tries: 0, due: Instant::now() });
        }
        tx.commit().await?;
        Ok(new)
    }

    /// The next message of each channel whose thread is back.
    fn hand_out(&mut self, done: &mpsc::UnboundedSender<(i64, Outcome)>) {
        let now = Instant::now();
        for channel in Channel::ALL {
            if self.busy.contains(&channel) {
                continue;
            }
            let Some(d) = self.waiting.iter_mut().find(|d| d.channel == channel && d.due <= now) else { continue };
            let (inner, id, message, done) = (self.inner.clone(), d.id, d.message.clone(), done.clone());
            // Not `spawn_blocking`: a runtime that goes away waits for those.
            let thread = std::thread::Builder::new().name(format!("notify-{}", channel.as_str())).spawn(move || {
                let send = std::panic::AssertUnwindSafe(|| inner.send(channel, &message, false));
                let outcome = std::panic::catch_unwind(send)
                    .unwrap_or(Outcome::Failed { code: "unreachable", status: None, again: false });
                let _ = done.send((id, outcome));
            });
            match thread {
                Ok(_) => self.busy.push(channel),
                Err(e) => {
                    tracing::warn!("No thread to send a notification: {}", e);
                    d.due = now + self.inner.times.retries[0];
                }
            }
        }
    }

    async fn came_back(&mut self, id: i64, outcome: Outcome) {
        let Some(i) = self.waiting.iter().position(|d| d.id == id) else { return };
        let d = &mut self.waiting[i];
        self.busy.retain(|c| *c != d.channel);
        let result = match outcome {
            Outcome::Held => return,
            Outcome::Dropped => {
                self.waiting.remove(i);
                let gone = sqlx::query("DELETE FROM notice_messages WHERE id = ?1").bind(id);
                if let Err(e) = gone.execute(&*self.inner.pool).await {
                    tracing::error!("Could not remove a notification: {}", e);
                }
                return;
            }
            Outcome::Failed { again: true, .. } if d.tries + 1 < TRIES => {
                d.due = Instant::now() + self.inner.times.retries[d.tries];
                d.tries += 1;
                let tried = sqlx::query("UPDATE notice_messages SET tries = ?1 WHERE id = ?2").bind(d.tries as i64).bind(id);
                if let Err(e) = tried.execute(&*self.inner.pool).await {
                    tracing::error!("Could not write down a try: {}", e);
                }
                return;
            }
            Outcome::Failed { code, .. } => Some(code),
            Outcome::Sent => None,
        };
        let d = self.waiting.remove(i);
        if let Some(code) = result {
            tracing::warn!("A notification was not sent by {}: {}", d.channel.as_str(), code);
        }
        for pause in [100, 300, 0] {
            let written = sqlx::query("UPDATE notice_messages SET state = ?1, error = ?2, done_at = ?3 WHERE id = ?4")
                .bind(if result.is_some() { "failed" } else { "sent" })
                .bind(result)
                .bind(now())
                .bind(id)
                .execute(&*self.inner.pool)
                .await;
            match written {
                Ok(_) => return,
                Err(e) => tracing::error!("Could not write down what became of a notification: {}", e),
            }
            tokio::time::sleep(Duration::from_millis(pause)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service_handle;

    struct Nothing;

    impl SecretStore for Nothing {
        fn read(&self, _: &str) -> Result<Option<Vec<u8>>, StoreError> {
            Ok(None)
        }
        fn write(&self, _: &str, _: &[u8]) -> Result<(), StoreError> {
            Err(StoreError)
        }
        fn delete(&self, _: &str) -> Result<(), StoreError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn an_ingest_that_died_is_told_once_until_it_runs_again() {
        let root = std::env::temp_dir().join(format!("pt-died-{}", uuid::Uuid::new_v4()));
        let pool = Arc::new(db::init_pool(&root.join("t.db")).await.unwrap());
        let (events, mut heard) = tokio::sync::broadcast::channel(64);
        let handle = ServiceHandle::new();
        let ms = Duration::from_millis;
        let mut config = AppConfig::default();
        config.initialized = true;
        let deps = Deps {
            pool: pool.clone(),
            config: Arc::new(Mutex::new(config)),
            jobs: JobQueue::new_in_memory(events),
            handle: handle.clone(),
            secrets: Arc::new(Nothing),
            event_log: |_| {},
            room: |_| (true, None),
            times: Times { together: ms(50), look: ms(20), ..Times::default() },
            began: now(),
        };
        handle.notices.start(deps).await;
        let mut titles = || {
            let mut out = Vec::new();
            while let Ok(e) = heard.try_recv() {
                assert_eq!(e.event, "notice");
                let data: serde_json::Value = serde_json::from_str(&e.data).unwrap();
                out.push(data["title"].as_str().unwrap().to_string());
            }
            out
        };
        handle.run_a_dead_loop();
        tokio::time::sleep(ms(600)).await;
        assert_eq!(titles(), ["Σταμάτησε η εισαγωγή"]);
        // A person stops what is left of it, and starts it.
        service_handle::stop_processing(&handle);
        tokio::time::sleep(ms(300)).await;
        handle.run_nothing();
        tokio::time::sleep(ms(300)).await;
        assert!(titles().is_empty());
        handle.run_a_dead_loop();
        tokio::time::sleep(ms(600)).await;
        assert_eq!(titles().len(), 1);
        handle.notices.stop().await;
        pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }
}
