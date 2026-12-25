//! Lifecycle rules for every FFmpeg/ffprobe child the service spawns (PL-01).
//!
//! Three gaps this closes:
//!
//! - **Orphans.** A child outlived the service. `taskkill` on stop only reaches
//!   pids someone registered, and when the service process itself died -- a
//!   crash, an SCM stop that ran past its timeout -- nothing killed anything:
//!   ffmpeg kept writing a `.tmp_` file into the library for as long as the
//!   encode took. On Windows every child is now placed in one job object with
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so the kernel kills them all when
//!   the last handle to the job -- ours -- goes away, however we exit.
//! - **Unbounded waits.** The probe, the keyframe scan and the loudness pass
//!   used `Command::output()`, which waits forever. A source on an SMB share
//!   that stops answering held a concurrency slot until the service restarted.
//!   [`output_with_timeout`] bounds them.
//! - **Uncancellable passes.** Only the encode could be cancelled; a cancel
//!   or a service stop during a two-minute loudness pass waited it out.
//!   [`output_with_timeout`] also polls the calling thread's
//!   [`interrupt_scope`], which the processor sets for the duration of a job.
//!
//! The same job object carries the CPU share the children get while Aether is
//! on air ([`limit_children`]), which reaches the ones already running.

use crate::air_guard::Limits;
use std::cell::RefCell;
use std::io::Read;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// "Should this job stop now?" -- a cancel, or the service stopping.
pub type InterruptCheck = Arc<dyn Fn() -> bool + Send + Sync>;

thread_local! {
    static INTERRUPT: RefCell<Option<InterruptCheck>> = const { RefCell::new(None) };
}

/// Restores the previous interrupt check when dropped.
pub struct InterruptScope {
    previous: Option<InterruptCheck>,
}

impl Drop for InterruptScope {
    fn drop(&mut self) {
        let previous = self.previous.take();
        INTERRUPT.with(|slot| *slot.borrow_mut() = previous);
    }
}

/// Make `check` the interrupt for every [`output_with_timeout`] call on this
/// thread until the returned guard is dropped.
///
/// Thread-local rather than a parameter because the helpers that spawn
/// children sit behind traits (`LoudnessMeasurer`, `TranscodeRunner`) whose
/// fakes are used across the test suite; a job runs start to finish on one
/// blocking thread, so the scope is exactly the job.
pub fn interrupt_scope(check: InterruptCheck) -> InterruptScope {
    let previous = INTERRUPT.with(|slot| slot.borrow_mut().replace(check));
    InterruptScope { previous }
}

/// Has this thread's job been cancelled or its run stopped? For loops that
/// do their own work rather than wait on a child.
pub fn interrupted() -> bool {
    INTERRUPT.with(|slot| slot.borrow().as_ref().map(|f| f()).unwrap_or(false))
}

/// Ends the step that runs beside this one, for when its result is not needed
/// any more.
pub struct Beside(Arc<AtomicBool>);

impl Beside {
    pub fn stop(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Two steps of a job, at the same time if `at_once` and else one after the
/// other, `beside` first.
///
/// `beside` runs on a thread of its own, under the interrupt of this one: a
/// cancel or a stop ends both. `here` can end it too. Its result is `None` if
/// it panicked.
pub fn side_by_side<A: Send, B>(
    at_once: bool,
    beside: impl FnOnce() -> A + Send,
    here: impl FnOnce(&Beside) -> B,
) -> (Option<A>, B) {
    let stop = Arc::new(AtomicBool::new(false));
    let handle = Beside(stop.clone());
    if !at_once {
        let a = beside();
        return (Some(a), here(&handle));
    }
    let check = also_interrupted_by(stop);
    std::thread::scope(|s| {
        let a = s.spawn(move || {
            let _scope = interrupt_scope(check);
            beside()
        });
        let b = here(&handle);
        (a.join().ok(), b)
    })
}

/// This thread's interrupt, or `stop`, for a thread that works for it.
pub fn also_interrupted_by(stop: Arc<AtomicBool>) -> InterruptCheck {
    let mine = INTERRUPT.with(|slot| slot.borrow().clone());
    Arc::new(move || stop.load(Ordering::SeqCst) || mine.as_ref().is_some_and(|f| f()))
}

/// CPU share of all children together, in percent. 100 is no limit.
static CPU_SHARE: AtomicU32 = AtomicU32::new(100);
/// Threads each child is told to use at most. 0 is no limit.
static THREAD_LIMIT: AtomicUsize = AtomicUsize::new(0);
static SHARE_REFUSED: AtomicBool = AtomicBool::new(false);
/// The job object carries a CPU share now.
#[cfg(windows)]
static SHARE_SET: AtomicBool = AtomicBool::new(false);

/// Hold every child, running or still to come, to `limits`; `None` lifts them.
///
/// The CPU share is a kernel limit on the job object and works at once. The
/// thread limit is for the next child, and is what is left when the system
/// refuses the share.
pub fn limit_children(limits: Option<Limits>) -> Result<(), String> {
    // Before the share is set, and lifted only after it is: a timeout that is
    // too patient costs a little time, one too short kills a good encode.
    if let Some(l) = limits {
        CPU_SHARE.store(l.cpu_percent, Ordering::SeqCst);
    }
    THREAD_LIMIT.store(limits.map_or(0, |l| l.threads), Ordering::SeqCst);
    let share = limits.map(|l| l.cpu_percent).filter(|p| *p < 100);
    #[cfg(windows)]
    let set = if share.is_some() || SHARE_SET.load(Ordering::SeqCst) {
        windows_job::set_cpu_share(share)
    } else {
        // It was never taken, so there is nothing to lift that could fail.
        Ok(())
    };
    #[cfg(windows)]
    if set.is_ok() {
        SHARE_SET.store(share.is_some(), Ordering::SeqCst);
    }
    #[cfg(not(windows))]
    let set = if share.is_some() {
        Err("only Windows can limit the CPU share".to_string())
    } else {
        Ok(())
    };
    SHARE_REFUSED.store(set.is_err(), Ordering::SeqCst);
    if limits.is_none() && set.is_ok() {
        CPU_SHARE.store(100, Ordering::SeqCst);
    }
    set
}

/// Whether this system lets the CPU share be set, as tried at startup.
static SHARE_WORKS: AtomicBool = AtomicBool::new(false);

/// Set a share and take it off again, before there is any child. An encode gets
/// more than its usual threads only where it can be held back if Aether goes on
/// air in the middle of it, and by then it is too late to find out.
pub fn try_cpu_share() -> Result<(), String> {
    #[cfg(windows)]
    let result = windows_job::set_cpu_share(Some(99)).and_then(|()| {
        // Until it is off, so that the next lift tries again if this one fails.
        SHARE_SET.store(true, Ordering::SeqCst);
        windows_job::set_cpu_share(None)?;
        SHARE_SET.store(false, Ordering::SeqCst);
        Ok(())
    });
    #[cfg(not(windows))]
    let result = Err("only Windows can limit the CPU share".to_string());
    SHARE_WORKS.store(result.is_ok(), Ordering::SeqCst);
    result
}

pub fn cpu_share_works() -> bool {
    SHARE_WORKS.load(Ordering::SeqCst)
}

/// The threads a child may use now, if there is a limit.
pub fn thread_limit() -> Option<usize> {
    Some(THREAD_LIMIT.load(Ordering::SeqCst)).filter(|n| *n > 0)
}

/// Whether the thread limit is all there is, because the CPU share was refused.
pub fn cpu_share_refused() -> bool {
    SHARE_REFUSED.load(Ordering::SeqCst)
}

/// FFmpeg options that keep an analysis pass within the thread limit. They go
/// before `-i`. Empty without a limit, and the result is the same either way.
pub fn analysis_thread_args() -> Vec<String> {
    thread_limit().map_or_else(Vec::new, |n| {
        let n = n.to_string();
        ["-filter_threads", &n, "-filter_complex_threads", &n, "-threads", &n]
            .map(String::from)
            .to_vec()
    })
}

/// Time that counts against a timeout.
///
/// A child that gets a fifth of the CPU takes up to five times as long for the
/// same work, and is not stuck for it. So a second counts as the share the
/// children had during it, also when that changes while the child runs.
pub struct Patience {
    spent: Duration,
    seen: Instant,
}

impl Default for Patience {
    fn default() -> Self {
        Self {
            spent: Duration::ZERO,
            seen: Instant::now(),
        }
    }
}

impl Patience {
    /// Ask at short intervals: what passed since the last time counts at the
    /// share there is now.
    pub fn spent(&mut self) -> Duration {
        self.spent_at(Instant::now(), CPU_SHARE.load(Ordering::SeqCst))
    }

    pub(crate) fn spent_at(&mut self, now: Instant, share: u32) -> Duration {
        self.spent += now.saturating_duration_since(self.seen) * share.min(100) / 100;
        self.seen = now;
        self.spent
    }
}

/// Notices an encode that makes no progress (PL-03). Progress is media time, so
/// a slow encode is not a stalled one.
pub struct StallWatch {
    media_ms: i64,
    waited: Patience,
    since: Instant,
}

impl Default for StallWatch {
    fn default() -> Self {
        Self {
            media_ms: -1,
            waited: Patience::default(),
            since: Instant::now(),
        }
    }
}

impl StallWatch {
    /// The encode is at `media_ms`. Says how long it has been there, once that
    /// is longer than allowed: `startup` before the first progress, `stall`
    /// after it.
    pub fn stalled(&mut self, media_ms: i64, startup: Duration, stall: Duration) -> Option<Duration> {
        let share = CPU_SHARE.load(Ordering::SeqCst);
        self.stalled_at(Instant::now(), share, media_ms, startup, stall)
    }

    fn stalled_at(
        &mut self,
        now: Instant,
        share: u32,
        media_ms: i64,
        startup: Duration,
        stall: Duration,
    ) -> Option<Duration> {
        if media_ms != self.media_ms {
            self.media_ms = media_ms;
            self.since = now;
            self.waited = Patience { spent: Duration::ZERO, seen: now };
        }
        let limit = if media_ms > 0 { stall } else { startup };
        (self.waited.spent_at(now, share) >= limit).then(|| now.saturating_duration_since(self.since))
    }
}

/// Why [`output_with_timeout`] gave up on a child.
pub const TIMED_OUT: &str = "timed out";
pub const INTERRUPTED: &str = "interrupted";

/// `Command::output()`, but bounded by `timeout` and by the thread's
/// interrupt, and with the child in the kill-on-close job.
///
/// stdout and stderr are drained on their own threads while waiting, so a
/// chatty child cannot fill a pipe and deadlock against us. On timeout or
/// interrupt the child is killed *and reaped* -- a bare `kill()` leaves a
/// zombie on Linux and a leaked handle on Windows -- and the error kind says
/// which (`TimedOut` / `Interrupted`).
pub fn output_with_timeout(cmd: &mut Command, timeout: Duration) -> std::io::Result<Output> {
    let (status, stdout, stderr) = read_with_timeout(cmd, timeout, |mut pipe| {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        buf
    })?;
    Ok(Output { status, stdout: stdout.unwrap_or_default(), stderr })
}

/// [`output_with_timeout`] for output that is worked through as it comes, on a
/// thread of its own, instead of being kept. `None` if `read` panicked.
pub fn read_with_timeout<T: Send + 'static>(
    cmd: &mut Command,
    timeout: Duration,
    read: impl FnOnce(std::process::ChildStdout) -> T + Send + 'static,
) -> std::io::Result<(std::process::ExitStatus, Option<T>, Vec<u8>)> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    adopt(&child);

    let stdout = child.stdout.take().map(|pipe| std::thread::spawn(move || read(pipe)));
    let stderr = child.stderr.take().map(drain);

    let started = Instant::now();
    let mut patience = Patience::default();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let why = if interrupted() {
            Some((std::io::ErrorKind::Interrupted, INTERRUPTED))
        } else if patience.spent() >= timeout {
            Some((std::io::ErrorKind::TimedOut, TIMED_OUT))
        } else {
            None
        };
        if let Some((kind, what)) = why {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                kind,
                format!("child process {} after {:.1}s", what, started.elapsed().as_secs_f64()),
            ));
        }
        // An ffprobe takes 50 ms and there are several in a job; a long pass
        // is asked ten times a second.
        let pause = started.elapsed() / 10;
        std::thread::sleep(pause.clamp(Duration::from_millis(5), Duration::from_millis(100)));
    };

    Ok((
        status,
        stdout.and_then(|h| h.join().ok()),
        stderr.map(|h| h.join().unwrap_or_default()).unwrap_or_default(),
    ))
}

fn drain(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        buf
    })
}

/// Put `child` in the service's kill-on-close job. A no-op off Windows, and
/// best-effort on it: failing to adopt a child only means it can outlive a
/// crash, exactly as every child could before.
pub fn adopt(child: &Child) {
    #[cfg(windows)]
    windows_job::assign(child);
    #[cfg(not(windows))]
    let _ = child;
}

#[cfg(windows)]
mod windows_job {
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectCpuRateControlInformation,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_CPU_RATE_CONTROL_ENABLE, JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// The job handle, as an integer because raw handles are not `Sync`. It
    /// is never closed: the kernel closes it when the process exits, and that
    /// close is what kills the children.
    static JOB: OnceLock<Option<isize>> = OnceLock::new();

    fn job() -> Option<isize> {
        *JOB.get_or_init(|| unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                tracing::warn!("CreateJobObjectW failed; children may outlive the service");
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                tracing::warn!("SetInformationJobObject failed; children may outlive the service");
                return None;
            }
            Some(handle as isize)
        })
    }

    /// Cap the children at `percent` of the whole machine, or lift the cap.
    ///
    /// A hard cap and not a weight: a weight only matters when the CPU is
    /// full, and playout is late before that.
    pub fn set_cpu_share(percent: Option<u32>) -> Result<(), String> {
        let Some(job) = job() else {
            return Err("there is no job object".into());
        };
        let ok = unsafe {
            let mut info: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION = std::mem::zeroed();
            if let Some(percent) = percent {
                info.ControlFlags =
                    JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP;
                // In hundredths of a percent.
                info.Anonymous.CpuRate = percent * 100;
            }
            SetInformationJobObject(
                job as _,
                JobObjectCpuRateControlInformation,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }

    /// The cap the kernel has on the children now.
    #[cfg(test)]
    pub fn cpu_share() -> Option<u32> {
        use windows_sys::Win32::System::JobObjects::QueryInformationJobObject;
        unsafe {
            let mut info: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION = std::mem::zeroed();
            let ok = QueryInformationJobObject(
                job().unwrap() as _,
                JobObjectCpuRateControlInformation,
                &mut info as *mut _ as *mut core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
                std::ptr::null_mut(),
            );
            assert_ne!(ok, 0);
            (info.ControlFlags & JOB_OBJECT_CPU_RATE_CONTROL_ENABLE != 0)
                .then_some(info.Anonymous.CpuRate / 100)
        }
    }

    pub fn assign(child: &std::process::Child) {
        let Some(job) = job() else { return };
        let process = child.as_raw_handle();
        let ok = unsafe { AssignProcessToJobObject(job as _, process as _) };
        if ok == 0 {
            tracing::debug!(
                "AssignProcessToJobObject failed for pid {}: {}",
                child.id(),
                std::io::Error::last_os_error()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sleeper(secs: u32) -> Command {
        #[cfg(windows)]
        {
            let mut c = Command::new("powershell");
            c.args(["-NoProfile", "-Command", &format!("Start-Sleep -Seconds {}", secs)]);
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = Command::new("sleep");
            c.arg(secs.to_string());
            c
        }
    }

    #[test]
    fn a_child_that_overruns_is_killed_and_reported_as_timed_out() {
        let started = Instant::now();
        let err = output_with_timeout(&mut sleeper(30), Duration::from_millis(500)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn an_interrupt_stops_a_child_early() {
        let _scope = interrupt_scope(Arc::new(|| true));
        let started = Instant::now();
        let err = output_with_timeout(&mut sleeper(30), Duration::from_secs(60)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// At 20% of the CPU the 120 s probe and stall limits last ten minutes, and
    /// a limit that comes or goes in the middle counts from that moment.
    #[test]
    fn a_child_with_less_cpu_gets_more_time() {
        let t0 = Instant::now();
        let mut p = Patience { spent: Duration::ZERO, seen: t0 };
        let at = |secs| t0 + Duration::from_secs(secs);
        assert_eq!(p.spent_at(at(60), 100), Duration::from_secs(60));
        assert_eq!(p.spent_at(at(260), 20), Duration::from_secs(100));
        assert_eq!(p.spent_at(at(280), 100), Duration::from_secs(120));
    }

    /// The encode watchdog: 120 s without progress, and five times that while
    /// the children have a fifth of the CPU -- but not for ever.
    #[test]
    fn a_capped_encode_is_not_taken_for_a_stalled_one() {
        let secs = Duration::from_secs;
        let t0 = Instant::now();
        let mut w = StallWatch::default();
        let mut at = |t, share, media| w.stalled_at(t0 + secs(t), share, media, secs(300), secs(120));
        assert_eq!(at(1, 100, 0), None);
        assert_eq!(at(290, 100, 0), None, "ffmpeg may take long to start");
        assert_eq!(at(300, 20, 40), None, "progress starts the count again");
        assert_eq!(at(800, 20, 40), None);
        assert_eq!(at(899, 20, 40), None);
        assert_eq!(at(901, 20, 40), Some(secs(601)), "hung all the same");
        assert_eq!(at(902, 20, 80), None);
        assert_eq!(at(1021, 100, 80), None);
        assert_eq!(at(1023, 100, 80), Some(secs(121)));
    }

    /// One test for the limits, because they belong to the whole process.
    #[test]
    fn the_limits_reach_the_children_and_come_off_again() {
        assert_eq!(try_cpu_share().is_ok(), cfg!(windows));
        assert_eq!(cpu_share_works(), cfg!(windows));
        #[cfg(windows)]
        assert_eq!(windows_job::cpu_share(), None, "only tried");
        // Running before the limit comes, and still running after it.
        let mut running = sleeper(30).spawn().unwrap();
        adopt(&running);
        let set = limit_children(Some(Limits { cpu_percent: 20, threads: 3 }));
        assert_eq!(set.is_err(), cfg!(not(windows)), "{set:?}");
        assert_eq!(cpu_share_refused(), set.is_err());
        assert_eq!(thread_limit(), Some(3));
        assert!(analysis_thread_args().ends_with(&["-threads".into(), "3".into()]));
        #[cfg(windows)]
        assert_eq!(windows_job::cpu_share(), Some(20));
        assert!(running.try_wait().unwrap().is_none(), "nothing is killed");
        // A hung child has five times as long, and is killed after that.
        let started = Instant::now();
        let err = output_with_timeout(&mut sleeper(60), Duration::from_millis(400)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        let took = started.elapsed();
        assert!(took >= Duration::from_secs(2) && took < Duration::from_secs(15), "{took:?}");

        limit_children(None).unwrap();
        assert!(thread_limit().is_none() && analysis_thread_args().is_empty());
        #[cfg(windows)]
        assert_eq!(windows_job::cpu_share(), None);
        assert!(running.try_wait().unwrap().is_none());
        let _ = running.kill();
        let _ = running.wait();
    }

    /// Every way the steps of a job can end while they run side by side.
    #[test]
    fn steps_side_by_side_end_together() {
        let pass = || output_with_timeout(&mut sleeper(30), Duration::from_secs(60)).map(|_| ());
        let kind = |r: std::io::Result<()>| r.unwrap_err().kind();
        let started = Instant::now();

        // A cancel or a stop reaches both.
        {
            let _scope = interrupt_scope(Arc::new(move || started.elapsed().as_millis() > 300));
            let (a, b) = side_by_side(true, pass, |_| pass());
            assert_eq!(kind(a.unwrap()), std::io::ErrorKind::Interrupted);
            assert_eq!(kind(b), std::io::ErrorKind::Interrupted);
        }
        // One fails for good, and ends the other.
        let (a, b) = side_by_side(true, pass, |other| {
            other.stop();
            "audio cannot be read"
        });
        assert_eq!((kind(a.unwrap()), b), (std::io::ErrorKind::Interrupted, "audio cannot be read"));
        // One panics, and the other keeps its result.
        let (a, b) = side_by_side(true, || -> u32 { panic!("on purpose") }, |_| 7);
        assert_eq!((a, b), (None, 7));
        assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());

        // One after the other, in this order.
        let order = std::sync::Mutex::new(Vec::new());
        side_by_side(false, || order.lock().unwrap().push(1), |_| order.lock().unwrap().push(2));
        assert_eq!(*order.lock().unwrap(), [1, 2]);
    }

    #[test]
    fn the_scope_is_restored_when_dropped() {
        {
            let _scope = interrupt_scope(Arc::new(|| true));
            assert!(interrupted());
        }
        assert!(!interrupted());
    }

    #[test]
    fn output_is_collected_as_command_output_would() {
        #[cfg(windows)]
        let mut c = {
            let mut c = Command::new("cmd");
            c.args(["/C", "echo hello"]);
            c
        };
        #[cfg(not(windows))]
        let mut c = {
            let mut c = Command::new("echo");
            c.arg("hello");
            c
        };
        let out = output_with_timeout(&mut c, Duration::from_secs(20)).unwrap();
        assert!(out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("hello"));
    }
}
