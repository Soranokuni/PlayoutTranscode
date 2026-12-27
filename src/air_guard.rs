//! Staying out of the way while Aether is on air (`PUT /api/v2/host-hint`).
//!
//! The service runs on the playout PC, and an encode takes every core it is
//! given. Aether says when it is on air; from then on one job runs at a time
//! and all FFmpeg children together get a share of the CPU, set on the job
//! object they already live in, so that it holds for the running ones too.
//! Nothing that runs is ever killed for it.
//!
//! Two rules decide the odd cases. A station whose Aether never sends a hint
//! works exactly as before. And once Aether said "on air", only Aether saying
//! otherwise, or the operator pressing "Full speed", ends the limit: silence
//! is what a crashed Aether sounds like, with CasparCG still on air.
//!
//! There is no timer here. Lost contact is worked out when somebody asks.

use crate::config::AirGuardConfig;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// Aether repeats the hint every 5 s. Three missed in a row is lost contact.
const CONTACT_LOST_AFTER: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Headroom {
    #[default]
    Ok,
    Tight,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct HostHint {
    pub on_air: bool,
    #[serde(default)]
    pub headroom: Option<Headroom>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Guarded,
    Normal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct HintAnswer {
    pub applied: bool,
    pub mode: Mode,
    pub reason: Option<&'static str>,
}

/// What survives a restart of the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Heard {
    on_air: bool,
    headroom: Headroom,
}

/// What the FFmpeg children may use while the guard is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Of the whole machine.
    pub cpu_percent: u32,
    /// Threads per child.
    pub threads: usize,
}

/// Puts the limits on the children, or takes them off. An error means the
/// system refused the CPU share; the thread limit holds regardless.
pub type ApplyLimits = Box<dyn Fn(Option<Limits>) -> Result<(), String> + Send + Sync>;

struct State {
    settings: AirGuardConfig,
    /// `None` until the first hint this registry ever got.
    heard: Option<Heard>,
    last_hint: Option<Instant>,
    /// By this run of the service, and not only read back from the last one.
    heard_in_this_run: bool,
    /// What the last run saved did not read.
    saved_is_lost: bool,
    applied: Option<Limits>,
    cpu_refused: Option<String>,
}

#[derive(Clone)]
pub struct AirGuard {
    state: Arc<Mutex<State>>,
    apply: Arc<ApplyLimits>,
    slots: Slots,
}

impl AirGuard {
    pub fn new(slots: Slots, apply: ApplyLimits) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                settings: AirGuardConfig::default(),
                heard: None,
                last_hint: None,
                heard_in_this_run: false,
                saved_is_lost: false,
                applied: None,
                cpu_refused: None,
            })),
            apply: Arc::new(apply),
            slots,
        }
    }

    /// Take over the settings, at the start and whenever they are saved. The
    /// limit of a running encode follows at once.
    pub fn configure(&self, settings: &AirGuardConfig) {
        let mut st = self.state.lock();
        st.settings = settings.clone();
        self.enforce(&mut st);
    }

    /// Continue where the previous run of the service was. Aether has the usual
    /// time to be heard before contact counts as lost: it is most likely there,
    /// on air, between two hints.
    pub fn restore(&self, saved: &str) {
        match serde_json::from_str::<Heard>(saved) {
            Ok(heard) => {
                let mut st = self.state.lock();
                st.heard = Some(heard);
                st.last_hint = Some(Instant::now());
                self.enforce(&mut st);
            }
            Err(e) => {
                tracing::warn!("Saved on-air state is not readable, ignored: {}", e);
                self.saved_is_lost();
            }
        }
    }

    /// Something may have been saved, and nobody knows what.
    pub fn saved_is_lost(&self) {
        self.state.lock().saved_is_lost = true;
    }

    /// Whether this is surely a computer where no Aether ever reported.
    pub fn is_without_aether(&self) -> bool {
        let st = self.state.lock();
        st.heard.is_none() && !st.saved_is_lost
    }

    /// The state to save, for [`Self::restore`].
    pub fn saved(&self) -> Option<String> {
        self.state
            .lock()
            .heard
            .and_then(|h| serde_json::to_string(&h).ok())
    }

    /// Take a hint. The second value says whether anything changed, and so
    /// whether there is something to save and to announce.
    pub fn hint(&self, hint: HostHint, same_host: bool) -> (HintAnswer, bool) {
        self.hint_at(hint, same_host, Instant::now())
    }

    fn hint_at(&self, hint: HostHint, same_host: bool, now: Instant) -> (HintAnswer, bool) {
        let mut st = self.state.lock();
        // Aether on another computer: encoding here costs it nothing, and it
        // does not speak for an Aether that may be on air on this one.
        if !same_host {
            let answer = HintAnswer {
                applied: false,
                mode: st.mode(),
                reason: Some("different_host"),
            };
            return (answer, false);
        }
        let heard = Heard {
            on_air: hint.on_air,
            headroom: hint.headroom.unwrap_or_default(),
        };
        let changed = st.heard != Some(heard);
        st.heard = Some(heard);
        st.last_hint = Some(now);
        // The first of a run is news too: `heard` in the status changes.
        let first = !std::mem::replace(&mut st.heard_in_this_run, true);
        if changed || st.still_limited() {
            self.enforce(&mut st);
        }
        let enabled = st.settings.enabled;
        let answer = HintAnswer {
            applied: enabled,
            mode: st.mode(),
            reason: (!enabled).then_some("disabled"),
        };
        (answer, changed || first)
    }

    /// The operator's way out when Aether is gone for good. Refused while
    /// Aether is there and says it is on air.
    pub fn release(&self) -> Result<bool, &'static str> {
        self.release_at(Instant::now())
    }

    fn release_at(&self, now: Instant) -> Result<bool, &'static str> {
        let mut st = self.state.lock();
        if st.mode() == Mode::Normal {
            return Ok(false);
        }
        if !st.contact_lost(now) {
            return Err("aether_is_on_air");
        }
        if let Some(h) = st.heard.as_mut() {
            h.on_air = false;
        }
        self.enforce(&mut st);
        Ok(true)
    }

    pub fn mode(&self) -> Mode {
        self.state.lock().mode()
    }

    /// Whether Aether is there right now and says it is not on air. Not the
    /// opposite of [`Self::mode`]: with an Aether that does not report, or that
    /// is gone, nobody knows, and the answer is no.
    pub fn aether_is_off_air(&self) -> bool {
        self.off_air_at(Instant::now())
    }

    /// On air, and Aether says that playout itself is short of time.
    pub fn playout_is_tight(&self) -> bool {
        let st = self.state.lock();
        st.mode() == Mode::Guarded && st.heard.is_some_and(|h| h.headroom == Headroom::Tight)
    }

    /// Whether an Aether ever reported to this registry, in an earlier run too.
    /// Until then nobody knows whether something is on air.
    pub fn was_ever_heard(&self) -> bool {
        self.state.lock().heard.is_some()
    }

    /// The weaker question, for the full profile: nothing says that Aether is
    /// on air.
    pub fn aether_is_not_known_on_air(&self) -> bool {
        let st = self.state.lock();
        st.can_slow_down() && st.mode() == Mode::Normal
    }

    fn off_air_at(&self, now: Instant) -> bool {
        let st = self.state.lock();
        st.can_slow_down() && st.off_air(now)
    }

    pub fn status(&self) -> serde_json::Value {
        self.status_at(Instant::now())
    }

    fn status_at(&self, now: Instant) -> serde_json::Value {
        let st = self.state.lock();
        let guarded = st.mode() == Mode::Guarded;
        serde_json::json!({
            "enabled": st.settings.enabled,
            "mode": st.mode(),
            // Null until Aether has ever been heard.
            "on_air": st.heard.map(|h| h.on_air),
            // Since this service started. `on_air` can be from the run before.
            "heard": st.heard_in_this_run,
            "headroom": st.heard.map(|h| h.headroom),
            "contact_lost": guarded && st.contact_lost(now),
            // For the installer, which would stop this service. Not the
            // opposite of `on_air`: that one can be old.
            "off_air_now": st.off_air(now),
            "cpu_percent": st.applied.map(|l| l.cpu_percent),
            // "refused": Windows did not take the CPU share; one job at a
            // time, fewer threads and low priority are what is left. "stuck":
            // it did not take it back, and is asked again at the next hint.
            "cpu_limit": match (st.applied, &st.cpu_refused) {
                (Some(_), None) => Some("applied"),
                (Some(_), Some(_)) => Some("refused"),
                (None, Some(_)) => Some("stuck"),
                (None, None) => None,
            },
        })
    }

    /// Bring the children and the slots in line with the state. Under the
    /// lock, so two changes cannot leave the limits of the older one.
    fn enforce(&self, st: &mut State) {
        let wanted = (st.mode() == Mode::Guarded).then(|| {
            let tight = st.heard.is_some_and(|h| h.headroom == Headroom::Tight);
            let percent = if tight {
                st.settings.cpu_percent_tight
            } else {
                st.settings.cpu_percent
            };
            Limits {
                cpu_percent: percent,
                threads: threads_for(crate::config::available_logical_cores(), percent),
            }
        });
        if wanted == st.applied && !st.still_limited() {
            return;
        }
        let tried_before = st.still_limited();
        st.cpu_refused = (self.apply)(wanted).err();
        st.applied = wanted;
        self.slots.one_at_a_time(wanted.is_some());
        match (wanted, &st.cpu_refused) {
            (Some(l), None) => tracing::info!(
                "Aether is on air: one job at a time, {}% of the CPU",
                l.cpu_percent
            ),
            (Some(l), Some(why)) => tracing::warn!(
                "Aether is on air: one job at a time, {} threads. The CPU share could not be set: {}",
                l.threads,
                why
            ),
            (None, None) => tracing::info!("On-air limit is off"),
            // Said once, not at every hint.
            (None, Some(_)) if tried_before => {}
            (None, Some(why)) => tracing::warn!(
                "Aether is off air, but the CPU share could not be lifted: {}",
                why
            ),
        }
    }
}

impl State {
    fn mode(&self) -> Mode {
        if self.settings.enabled && self.heard.is_some_and(|h| h.on_air) {
            Mode::Guarded
        } else {
            Mode::Normal
        }
    }

    /// Without the guard, or with all of the CPU as its share, nothing would
    /// slow a running encode down when Aether goes on air.
    fn can_slow_down(&self) -> bool {
        let g = &self.settings;
        g.enabled && g.cpu_percent.max(g.cpu_percent_tight) < 100
    }

    /// The limit is over and Windows did not take it off.
    fn still_limited(&self) -> bool {
        self.applied.is_none() && self.cpu_refused.is_some()
    }

    /// Aether is there right now and says so.
    fn off_air(&self, now: Instant) -> bool {
        self.heard_in_this_run && self.heard.is_some_and(|h| !h.on_air) && !self.contact_lost(now)
    }

    fn contact_lost(&self, now: Instant) -> bool {
        self.last_hint
            .is_none_or(|t| now.saturating_duration_since(t) >= CONTACT_LOST_AFTER)
    }
}

/// As many threads as the CPU share can keep busy.
fn threads_for(cores: usize, percent: u32) -> usize {
    (cores * percent as usize).div_ceil(100).max(1)
}

/// Whether `ip` is this computer. The whole answer to "same host": a hint may
/// come over the PC's own network address, and only a local address can be bound.
pub fn is_this_host(ip: std::net::IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_loopback() || (!ip.is_unspecified() && std::net::UdpSocket::bind((ip, 0)).is_ok())
}

/// The slots jobs run in.
///
/// Not a semaphore, because the number changes while jobs hold them: going on
/// air with two encodes running lets both finish and starts no third until
/// only the last one is gone.
#[derive(Clone, Default)]
pub struct Slots(Arc<Mutex<SlotState>>);

#[derive(Default)]
struct SlotState {
    max: usize,
    one_at_a_time: bool,
    /// Since when the operator has the queue paused.
    paused_since: Option<String>,
    running: usize,
    waiting: Vec<Waiter>,
    /// Counts the arrivals and the "now"s, to order them.
    clock: i64,
}

struct Waiter {
    job_id: String,
    priority: Priority,
    /// Within the same priority the highest goes first: who came first, but
    /// who was asked for last when it is "now".
    rank: i64,
    slot: oneshot::Sender<Slot>,
}

/// When a waiting job gets its turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
    /// The next free slot, also while the queue is paused.
    Now,
}

impl Priority {
    pub fn is_normal(&self) -> bool {
        *self == Self::Normal
    }
}

impl SlotState {
    fn has_room(&self) -> bool {
        self.running < if self.one_at_a_time { self.max.min(1) } else { self.max }
    }

    /// The one whose turn it is, if a slot were free.
    fn next(&self) -> Option<usize> {
        let mut open = (0..self.waiting.len()).filter(|&i| {
            let w = &self.waiting[i];
            !w.slot.is_closed() && (self.paused_since.is_none() || w.priority == Priority::Now)
        });
        let first = open.next()?;
        Some(open.fold(first, |best, i| {
            let key = |i: usize| (self.waiting[i].priority, self.waiting[i].rank);
            if key(i) > key(best) { i } else { best }
        }))
    }
}

/// Held for as long as a job runs.
///
/// `None` only in a slot that nobody took, which `hand_out` counts back itself.
pub struct Slot(Option<Slots>);

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(slots) = self.0.take() {
            slots.0.lock().running -= 1;
            slots.hand_out();
        }
    }
}

impl Slots {
    /// `max_concurrency`, at each start of the ingest.
    pub fn set_max(&self, max: usize) {
        self.0.lock().max = max;
        self.hand_out();
    }

    pub fn one_at_a_time(&self, on: bool) {
        self.0.lock().one_at_a_time = on;
        self.hand_out();
    }

    /// The operator's pause. What runs goes on to its end; what waits stays
    /// where it is, except a job that is asked for "now".
    pub fn pause(&self, since: Option<String>) {
        self.0.lock().paused_since = since;
        self.hand_out();
    }

    pub fn paused_since(&self) -> Option<String> {
        self.0.lock().paused_since.clone()
    }

    /// `false` when this job does not wait for a slot.
    pub fn set_priority(&self, job_id: &str, priority: Priority) -> bool {
        let found = {
            let mut st = self.0.lock();
            let clock = st.clock + 1;
            let waiter = st
                .waiting
                .iter_mut()
                .find(|w| w.job_id == job_id && !w.slot.is_closed());
            if let Some(w) = waiter {
                if priority == Priority::Now {
                    w.rank = clock;
                } else if w.priority == Priority::Now {
                    // Its place by arrival is gone; the end of its class.
                    w.rank = -clock;
                }
                w.priority = priority;
                st.clock = clock;
                true
            } else {
                false
            }
        };
        self.hand_out();
        found
    }

    /// Put a waiting job right before or after another one, with the priority of
    /// that one, which it is told. `None` when either does not wait.
    ///
    /// Next to a "now" it becomes the first of the high ones instead: moving a
    /// job must never be what starts it during a pause.
    pub fn place(&self, job_id: &str, neighbour: &str, before: bool) -> Option<Priority> {
        let mut st = self.0.lock();
        let find = |id: &str| st.waiting.iter().position(|w| w.job_id == id && !w.slot.is_closed());
        let (job, next_to) = (find(job_id)?, find(neighbour)?);
        if job == next_to {
            return None;
        }
        let priority = st.waiting[next_to].priority.min(Priority::High);
        let mut order: Vec<usize> = (0..st.waiting.len())
            .filter(|&i| i != job && st.waiting[i].priority == priority && !st.waiting[i].slot.is_closed())
            .collect();
        order.sort_by_key(|&i| std::cmp::Reverse(st.waiting[i].rank));
        let at = order.iter().position(|&i| i == next_to).map_or(0, |at| at + usize::from(!before));
        order.insert(at, job);
        // The same ranks in the new order. No new ones, so they stay unique and
        // below them is still room for who comes next.
        let mut ranks: Vec<i64> = order.iter().map(|&i| st.waiting[i].rank).collect();
        ranks.sort_unstable_by_key(|r| std::cmp::Reverse(*r));
        for (i, rank) in order.into_iter().zip(ranks) {
            st.waiting[i].rank = rank;
        }
        st.waiting[job].priority = priority;
        Some(priority)
    }

    /// The jobs that wait, in the order they will start.
    pub fn order(&self) -> Vec<String> {
        let st = self.0.lock();
        let mut open: Vec<&Waiter> = st.waiting.iter().filter(|w| !w.slot.is_closed()).collect();
        open.sort_by_key(|w| std::cmp::Reverse((w.priority, w.rank)));
        open.iter().map(|w| w.job_id.clone()).collect()
    }

    /// Whether at most one job runs and none is about to start.
    pub fn quiet(&self) -> bool {
        let st = self.0.lock();
        st.running <= 1 && st.next().is_none()
    }

    /// Whether no job runs and none is about to start.
    pub fn idle(&self) -> bool {
        let st = self.0.lock();
        st.running == 0 && st.next().is_none()
    }

    pub fn try_acquire(&self) -> Option<Slot> {
        let mut st = self.0.lock();
        let free = st.has_room() && st.paused_since.is_none() && st.next().is_none();
        free.then(|| {
            st.running += 1;
            Slot(Some(self.clone()))
        })
    }

    /// Whether this job is in the queue already.
    pub fn waits(&self, job_id: &str) -> bool {
        let st = self.0.lock();
        st.waiting.iter().any(|w| w.job_id == job_id && !w.slot.is_closed())
    }

    /// Take a cancelled job out of the queue. Its [`Self::acquire`] answers
    /// `None`.
    pub fn forget(&self, job_id: &str) {
        self.0.lock().waiting.retain(|w| w.job_id != job_id);
    }

    /// Wait for a slot: by priority, and first come first served within one. In
    /// the queue as soon as this returns, not when it is first awaited.
    pub fn acquire(
        &self,
        job_id: &str,
        priority: Priority,
    ) -> impl std::future::Future<Output = Option<Slot>> + Send + 'static {
        let (tx, rx) = oneshot::channel();
        {
            let mut st = self.0.lock();
            // Those of an earlier run, which nobody takes out during a pause.
            st.waiting.retain(|w| !w.slot.is_closed());
            st.clock += 1;
            let rank = -st.clock;
            st.waiting.push(Waiter {
                job_id: job_id.to_string(),
                priority,
                rank,
                slot: tx,
            });
        }
        self.hand_out();
        async move { rx.await.ok() }
    }

    fn hand_out(&self) {
        loop {
            let next = {
                let mut st = self.0.lock();
                if !st.has_room() {
                    return;
                }
                let Some(next) = st.next() else {
                    return;
                };
                st.running += 1;
                st.waiting.remove(next).slot
            };
            // Outside the lock, which a receiver dropping its slot takes. A slot
            // that comes back is not dropped here: after a stop everybody has
            // gone, and one drop inside the other for each of them would
            // overflow the stack.
            if let Err(mut unwanted) = next.send(Slot(Some(self.clone()))) {
                unwanted.0 = None;
                self.0.lock().running -= 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Calls = Arc<Mutex<Vec<Option<Limits>>>>;

    fn guard(refuse: bool) -> (AirGuard, Calls, Slots) {
        let calls: Calls = Default::default();
        let slots = Slots::default();
        slots.set_max(3);
        let seen = calls.clone();
        let g = AirGuard::new(
            slots.clone(),
            Box::new(move |l| {
                seen.lock().push(l);
                if refuse {
                    Err("access denied".into())
                } else {
                    Ok(())
                }
            }),
        );
        (g, calls, slots)
    }

    fn hint(on_air: bool, headroom: Option<Headroom>) -> HostHint {
        HostHint { on_air, headroom }
    }

    /// The condition for an encode to take the whole computer.
    #[test]
    fn only_an_aether_that_is_there_and_off_air_counts_as_off_air() {
        let (g, _, _) = guard(false);
        let t0 = Instant::now();
        assert!(!g.off_air_at(t0), "never heard: the Aether of an older version");
        assert!(g.is_without_aether());
        assert!(g.aether_is_not_known_on_air(), "which is enough for the full profile");
        g.hint_at(hint(false, None), false, t0);
        assert!(!g.off_air_at(t0), "another computer");
        assert_eq!(g.status_at(t0)["heard"], false);
        let (_, news) = g.hint_at(hint(false, None), true, t0);
        assert!(news && g.status_at(t0)["heard"] == true);
        assert!(!g.is_without_aether());
        let broken = AirGuard::new(Slots::default(), Box::new(|_| Ok(())));
        broken.restore("{ not what was saved");
        assert!(!broken.is_without_aether(), "nobody knows is not never");
        assert!(g.off_air_at(t0 + Duration::from_secs(14)));
        assert!(!g.off_air_at(t0 + Duration::from_secs(15)), "gone");
        g.hint_at(hint(true, None), true, t0);
        assert!(!g.off_air_at(t0));
        g.hint_at(hint(false, None), true, t0);
        g.configure(&AirGuardConfig { enabled: false, ..Default::default() });
        assert!(!g.off_air_at(t0), "nothing would slow it down on air");
        g.configure(&AirGuardConfig { cpu_percent: 100, ..Default::default() });
        assert!(!g.off_air_at(t0) && !g.aether_is_not_known_on_air(), "nor here");

        // A restart remembers the state, and has not heard from anybody.
        let saved = g.saved().unwrap();
        let (g, _, _) = guard(false);
        g.restore(&saved);
        assert!(!g.off_air_at(Instant::now()));
        let (_, news) = g.hint(hint(false, None), true);
        assert!(news, "the same as was saved, and still told: `heard` changes");
        assert!(g.off_air_at(Instant::now()));
        assert!(!g.hint(hint(false, None), true).1, "only the first");
    }

    #[tokio::test]
    async fn quiet_means_one_job_and_nobody_waiting() {
        let slots = Slots::default();
        slots.set_max(2);
        let a = slots.try_acquire().unwrap();
        assert!(slots.quiet());
        let b = slots.try_acquire().unwrap();
        assert!(!slots.quiet());
        slots.one_at_a_time(true);
        drop(b);
        let waiting = tokio::spawn({
            let slots = slots.clone();
            async move { slots.acquire("", Priority::Normal).await }
        });
        tokio::task::yield_now().await;
        assert!(!slots.quiet());
        waiting.abort();
        let _ = waiting.await;
        assert!(slots.quiet());
        drop(a);
    }

    /// A moved job lands where it was dropped, the others keep their order, and
    /// who comes later comes last.
    #[test]
    fn a_job_is_placed_next_to_another() {
        let slots = Slots::default();
        let mut turns: Vec<_> = ["a", "b", "c", "d"].map(|id| slots.acquire(id, Priority::Normal)).into();
        turns.push(slots.acquire("high", Priority::High));
        assert_eq!(slots.order(), ["high", "a", "b", "c", "d"]);

        assert_eq!(slots.place("d", "b", true), Some(Priority::Normal));
        assert_eq!(slots.order(), ["high", "a", "d", "b", "c"]);
        assert_eq!(slots.place("a", "c", false), Some(Priority::Normal));
        assert_eq!(slots.order(), ["high", "d", "b", "c", "a"]);
        turns.push(slots.acquire("new", Priority::Normal));
        assert_eq!(slots.order(), ["high", "d", "b", "c", "a", "new"]);

        // Into another class and back.
        assert_eq!(slots.place("c", "high", false), Some(Priority::High));
        assert_eq!(slots.order(), ["high", "c", "d", "b", "a", "new"]);
        assert_eq!(slots.place("high", "new", true), Some(Priority::Normal));
        assert_eq!(slots.order(), ["c", "d", "b", "a", "high", "new"]);
        turns.push(slots.acquire("high 2", Priority::High));
        assert_eq!(slots.order(), ["c", "high 2", "d", "b", "a", "high", "new"]);

        for (job, neighbour) in [("a", "a"), ("a", "gone"), ("gone", "a")] {
            assert_eq!(slots.place(job, neighbour, true), None);
        }
        // One that nobody waits for any more is no neighbour.
        drop(turns.remove(1));
        assert_eq!(slots.place("a", "b", true), None);
        assert_eq!(slots.order(), ["c", "high 2", "d", "a", "high", "new"]);
        let ranks: std::collections::HashSet<i64> = slots.0.lock().waiting.iter().map(|w| w.rank).collect();
        assert_eq!(ranks.len(), slots.0.lock().waiting.len());
    }

    /// Next to a "now", also as one, a job waits as "high" and does not start.
    #[tokio::test]
    async fn placing_never_starts_a_job_during_a_pause() {
        let slots = Slots::default();
        slots.pause(Some("since".into()));
        // No slot yet, or a "now" would be gone at once.
        let _now = slots.acquire("now", Priority::Now);
        let _other = slots.acquire("other", Priority::High);
        let mut moved = Box::pin(slots.acquire("moved", Priority::Low));
        for before in [true, false] {
            assert_eq!(slots.place("moved", "now", before), Some(Priority::High));
            assert_eq!(slots.order(), ["now", "moved", "other"]);
        }
        slots.forget("now");
        slots.set_max(1);
        slots.place("moved", "other", false);
        slots.place("moved", "other", true);
        assert!(tokio::time::timeout(Duration::from_millis(50), &mut moved).await.is_err());
        assert_eq!(slots.order(), ["moved", "other"]);
    }

    fn percents(calls: &Calls) -> Vec<Option<u32>> {
        calls.lock().iter().map(|l| l.map(|l| l.cpu_percent)).collect()
    }

    /// The baseline Aether knows nothing of hints.
    #[test]
    fn without_a_hint_nothing_is_touched() {
        let (g, calls, slots) = guard(false);
        g.configure(&AirGuardConfig::default());
        assert_eq!(g.mode(), Mode::Normal);
        assert_eq!(g.saved(), None);
        assert!(calls.lock().is_empty(), "no limit is set, and none is lifted");
        let held: Vec<_> = (0..3).map(|_| slots.try_acquire()).collect();
        assert!(held.iter().all(|s| s.is_some()));
        let s = g.status();
        assert_eq!((&s["on_air"], &s["contact_lost"]), (&serde_json::Value::Null, &false.into()));
    }

    #[test]
    fn a_hint_limits_and_the_next_one_lifts_it() {
        let (g, calls, _) = guard(false);
        let (answer, changed) = g.hint(hint(true, None), true);
        assert_eq!(
            serde_json::to_value(answer).unwrap(),
            serde_json::json!({"applied": true, "mode": "guarded", "reason": null})
        );
        assert!(changed);
        // Every 5 s the same thing: nothing to apply and nothing to write.
        assert!(!g.hint(hint(true, Some(Headroom::Ok)), true).1);
        assert!(g.hint(hint(true, Some(Headroom::Tight)), true).1);
        assert!(g.hint(hint(false, None), true).1);
        assert_eq!(percents(&calls), [Some(40), Some(20), None]);
        assert_eq!(g.mode(), Mode::Normal);
    }

    #[test]
    fn lost_contact_keeps_the_limit_until_the_operator_lifts_it() {
        let (g, _, _) = guard(false);
        let t0 = Instant::now();
        g.hint_at(hint(true, None), true, t0);
        let soon = t0 + Duration::from_secs(14);
        assert_eq!(g.status_at(soon)["contact_lost"], false);
        assert_eq!(g.release_at(soon), Err("aether_is_on_air"));

        let late = t0 + Duration::from_secs(16);
        assert_eq!(g.status_at(late)["contact_lost"], true);
        assert_eq!(g.mode(), Mode::Guarded, "silence lifts nothing");
        assert!(!g.aether_is_not_known_on_air(), "for the full profile neither");
        assert_eq!(g.release_at(late), Ok(true));
        assert_eq!(g.mode(), Mode::Normal);
        assert_eq!(g.release_at(late), Ok(false), "nothing left to lift");
        // Aether comes back, still on air.
        assert!(g.hint_at(hint(true, None), true, late).1);
        assert_eq!(g.mode(), Mode::Guarded);
    }

    /// The installer stops this service without asking only on this word.
    #[test]
    fn off_air_now_is_only_said_while_aether_is_heard() {
        let (g, _, _) = guard(false);
        let t0 = Instant::now();
        let now = |g: &AirGuard, s: u64| g.status_at(t0 + Duration::from_secs(s))["off_air_now"].clone();
        assert_eq!(now(&g, 0), false, "no Aether");
        g.hint_at(hint(false, None), true, t0);
        assert_eq!((now(&g, 14), now(&g, 16)), (true.into(), false.into()), "gone since then");
        g.hint_at(hint(true, None), true, t0);
        assert_eq!(now(&g, 1), false);
        g.hint_at(hint(false, None), true, t0);
        let (after, _, _) = guard(false);
        after.restore(&g.saved().unwrap());
        assert_eq!(now(&after, 0), false, "of the run before");
        // With the limit switched off it is just as true.
        g.configure(&AirGuardConfig { enabled: false, ..Default::default() });
        assert_eq!(now(&g, 1), true);
    }

    #[test]
    fn the_state_survives_a_restart() {
        let (before, _, _) = guard(false);
        before.hint(hint(true, Some(Headroom::Tight)), true);
        let saved = before.saved().unwrap();

        let (after, calls, _) = guard(false);
        after.restore(&saved);
        assert_eq!(after.mode(), Mode::Guarded);
        assert_eq!(percents(&calls), [Some(20)]);
        // Aether is most likely still there, between two hints.
        assert_eq!(after.release(), Err("aether_is_on_air"));
        let late = Instant::now() + Duration::from_secs(16);
        assert_eq!(after.status_at(late)["contact_lost"], true);
        assert_eq!(after.release_at(late), Ok(true));

        let (bad, calls, _) = guard(false);
        bad.restore("not json");
        assert_eq!((bad.mode(), calls.lock().len()), (Mode::Normal, 0));
    }

    #[test]
    fn another_computer_changes_nothing_in_either_direction() {
        let (g, calls, _) = guard(false);
        let (a, changed) = g.hint(hint(true, None), false);
        assert_eq!((a.applied, a.mode, a.reason), (false, Mode::Normal, Some("different_host")));
        assert!(!changed && calls.lock().is_empty() && g.saved().is_none());

        g.hint(hint(true, None), true);
        let (a, _) = g.hint(hint(false, None), false);
        assert_eq!((a.mode, g.mode()), (Mode::Guarded, Mode::Guarded));
    }

    #[test]
    fn switched_off_it_answers_and_does_nothing() {
        let (g, calls, _) = guard(false);
        let off = AirGuardConfig {
            enabled: false,
            ..Default::default()
        };
        g.configure(&off);
        let (a, _) = g.hint(hint(true, None), true);
        assert_eq!((a.applied, a.mode, a.reason), (false, Mode::Normal, Some("disabled")));
        assert!(calls.lock().is_empty());
        // Saving the setting works on what is running, in both directions.
        g.configure(&AirGuardConfig::default());
        g.configure(&AirGuardConfig {
            cpu_percent: 60,
            ..Default::default()
        });
        g.configure(&off);
        assert_eq!(percents(&calls), [Some(40), Some(60), None]);
    }

    #[test]
    fn a_refusal_by_windows_leaves_the_rest_of_the_limit() {
        let (g, _, slots) = guard(true);
        g.hint(hint(true, None), true);
        let s = g.status();
        assert_eq!((&s["mode"], &s["cpu_limit"]), (&"guarded".into(), &"refused".into()));
        let _one = slots.try_acquire().unwrap();
        assert!(slots.try_acquire().is_none(), "still one at a time");
    }

    /// Windows takes the limit and will not give it back: said, and tried again.
    #[test]
    fn a_limit_that_does_not_come_off_is_tried_again() {
        let fails = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let f = fails.clone();
        let g = AirGuard::new(
            Slots::default(),
            Box::new(move |l| {
                if l.is_none() && f.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err("busy".into());
                }
                Ok(())
            }),
        );
        g.hint(hint(true, None), true);
        g.hint(hint(false, None), true);
        assert_eq!(g.status()["cpu_limit"], "stuck");
        fails.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(!g.hint(hint(false, None), true).1, "the same hint as before");
        assert_eq!(g.status()["cpu_limit"], serde_json::Value::Null);
    }

    /// The button against the hints of an Aether that is there: never wins.
    #[test]
    fn full_speed_cannot_slip_in_between_two_hints() {
        let (g, _, _) = guard(false);
        g.hint(hint(true, None), true);
        std::thread::scope(|s| {
            s.spawn(|| {
                for i in 0..500 {
                    let headroom = if i % 2 == 0 { Headroom::Tight } else { Headroom::Ok };
                    g.hint(hint(true, Some(headroom)), true);
                }
            });
            s.spawn(|| {
                for _ in 0..500 {
                    assert!(g.release().is_err());
                }
            });
        });
        assert_eq!(g.mode(), Mode::Guarded);
    }

    #[test]
    fn the_thread_limit_follows_the_share() {
        assert_eq!(threads_for(12, 40), 5);
        assert_eq!(threads_for(12, 20), 3);
        assert_eq!(threads_for(2, 20), 1);
    }

    #[test]
    fn only_this_computer_is_this_host() {
        assert!(is_this_host("127.0.0.1".parse().unwrap()));
        assert!(is_this_host("::1".parse().unwrap()));
        assert!(is_this_host("::ffff:127.0.0.1".parse().unwrap()));
        // TEST-NET-1 belongs to nobody.
        assert!(!is_this_host("192.0.2.7".parse().unwrap()));
        assert!(!is_this_host("0.0.0.0".parse().unwrap()));
        // Its own address on the network. `connect` on UDP sends nothing.
        let socket = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        if socket.connect("192.0.2.7:9").is_ok() {
            assert!(is_this_host(socket.local_addr().unwrap().ip()));
        }
    }

    /// A stop during a first ingest of a very large folder: the tasks that
    /// waited are gone, and the running job gives its slot back after them.
    #[test]
    fn a_stop_with_very_many_waiting_does_not_overflow_the_stack() {
        let slots = Slots::default();
        slots.set_max(1);
        let running = slots.try_acquire().unwrap();
        for rank in 0..100_000 {
            let (slot, _) = oneshot::channel();
            let (job_id, priority) = (String::new(), Priority::Normal);
            slots.0.lock().waiting.push(Waiter { job_id, priority, rank, slot });
        }
        drop(running);
        assert!(slots.try_acquire().is_some(), "none of them is in the way");
    }

    #[test]
    fn a_job_that_panics_gives_its_slot_back() {
        let slots = Slots::default();
        slots.set_max(1);
        let slot = slots.try_acquire().unwrap();
        let job = std::thread::spawn(move || {
            let _slot = slot;
            panic!("on purpose");
        });
        assert!(job.join().is_err());
        assert!(slots.try_acquire().is_some());
    }

    /// Going on air with encodes running: they finish, and no new one starts
    /// until only one would be running.
    #[tokio::test]
    async fn running_jobs_finish_and_the_next_waits_its_turn() {
        let (g, _, slots) = guard(false);
        let a = slots.try_acquire().unwrap();
        let b = slots.try_acquire().unwrap();
        g.hint(hint(true, None), true);
        let order: Arc<Mutex<Vec<u32>>> = Default::default();
        let waiter = |n: u32| {
            let (slots, order) = (slots.clone(), order.clone());
            tokio::spawn(async move {
                let slot = slots.acquire("", Priority::Normal).await.unwrap();
                order.lock().push(n);
                slot
            })
        };
        let first = waiter(1);
        tokio::task::yield_now().await;
        let second = waiter(2);
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(a);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(order.lock().is_empty(), "one is still running");
        drop(b);
        let slot = first.await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(*order.lock(), [1]);
        // Off air: the second need not wait for the first any more.
        g.hint(hint(false, None), true);
        let _second = second.await.unwrap();
        assert_eq!(*order.lock(), [1, 2]);
        drop(slot);
    }

    #[tokio::test]
    async fn a_task_that_stops_waiting_takes_no_slot_with_it() {
        let slots = Slots::default();
        slots.set_max(1);
        let held = slots.try_acquire().unwrap();
        let gone = tokio::spawn({
            let slots = slots.clone();
            async move { slots.acquire("", Priority::Normal).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        gone.abort();
        let _ = gone.await;
        drop(held);
        let _again = slots.try_acquire().expect("the slot is free");
        assert!(slots.try_acquire().is_none());
    }

    /// Starts to wait and is in the queue when this returns.
    async fn wait_in(slots: &Slots, id: &str) -> tokio::task::JoinHandle<Option<Slot>> {
        let task = tokio::spawn({
            let (slots, id) = (slots.clone(), id.to_string());
            async move { slots.acquire(&id, Priority::Normal).await }
        });
        while !slots.order().iter().any(|w| w == id) && !task.is_finished() {
            tokio::task::yield_now().await;
        }
        task
    }

    #[tokio::test]
    async fn the_turn_goes_by_priority_and_then_by_arrival() {
        let slots = Slots::default();
        slots.set_max(1);
        let running = slots.try_acquire().unwrap();
        let mut tasks = std::collections::HashMap::new();
        for id in ["a", "b", "c", "d", "e"] {
            tasks.insert(id.to_string(), wait_in(&slots, id).await);
        }
        assert_eq!(slots.order(), ["a", "b", "c", "d", "e"]);
        assert!(slots.set_priority("a", Priority::Low));
        assert!(slots.set_priority("d", Priority::High));
        assert!(slots.set_priority("c", Priority::Now));
        assert!(slots.set_priority("e", Priority::Now));
        assert!(!slots.set_priority("x", Priority::Now), "not waiting");
        let order = slots.order();
        assert_eq!(order, ["e", "c", "d", "b", "a"], "the last \"now\" first");
        assert_eq!(slots.0.lock().running, 1, "now does not go over max_concurrency");
        let mut held = running;
        for id in order {
            drop(held);
            held = tasks.remove(&id).unwrap().await.unwrap().unwrap();
        }
        assert!(tasks.is_empty());
    }

    #[tokio::test]
    async fn a_paused_queue_starts_nothing_but_what_is_asked_for_now() {
        let slots = Slots::default();
        slots.set_max(2);
        let running = slots.try_acquire().unwrap();
        slots.pause(Some("now".into()));
        assert!(slots.try_acquire().is_none());
        let a = wait_in(&slots, "a").await;
        let b = wait_in(&slots, "b").await;
        drop(running);
        assert_eq!(slots.order(), ["a", "b"], "still there with every slot free");
        assert!(slots.quiet(), "they are not about to start");

        slots.set_priority("b", Priority::Now);
        let b = b.await.unwrap().unwrap();
        drop(b);
        assert_eq!(slots.order(), ["a"], "the end of one job does not end the pause");
        slots.pause(None);
        assert!(a.await.unwrap().is_some());
    }

    #[tokio::test]
    async fn now_waits_its_turn_while_aether_is_on_air() {
        let slots = Slots::default();
        slots.set_max(3);
        slots.one_at_a_time(true);
        let running = slots.try_acquire().unwrap();
        let a = wait_in(&slots, "a").await;
        slots.set_priority("a", Priority::Now);
        tokio::task::yield_now().await;
        assert_eq!(slots.order(), ["a"]);
        drop(running);
        assert!(a.await.unwrap().is_some());
    }

    /// Stop the service with a paused queue, start it: nobody of the first run
    /// is left in the way.
    #[tokio::test]
    async fn waiters_of_a_stopped_run_are_forgotten() {
        let slots = Slots::default();
        slots.set_max(1);
        slots.pause(Some("now".into()));
        for i in 0..50 {
            let t = wait_in(&slots, &i.to_string()).await;
            t.abort();
            let _ = t.await;
        }
        let a = wait_in(&slots, "a").await;
        assert_eq!(slots.order(), ["a"]);
        assert_eq!(slots.0.lock().waiting.len(), 1);
        slots.pause(None);
        assert!(a.await.unwrap().is_some());
        assert_eq!(slots.0.lock().running, 0);
    }

    #[tokio::test]
    async fn a_cancelled_job_leaves_the_queue_at_once() {
        let slots = Slots::default();
        slots.pause(Some("now".into()));
        slots.set_max(1);
        let a = slots.acquire("a", Priority::Normal);
        let b = slots.acquire("b", Priority::High);
        assert!(slots.waits("a") && slots.waits("b"), "before anybody awaits them");
        assert_eq!(slots.order(), ["b", "a"]);
        slots.forget("b");
        assert!(b.await.is_none());
        assert_eq!((slots.order(), slots.waits("b")), (vec!["a".to_string()], false));
        slots.pause(None);
        assert!(a.await.is_some());
    }
}
