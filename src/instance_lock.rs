//! Single-instance guard for the service's data directory (T2-5, F-17).
//!
//! Two PlayoutTranscode processes pointed at the same data directory are not a
//! configuration mistake anyone notices quickly: both open the same SQLite
//! registry, both run a watcher over the same folder, and both dispatch the
//! same file — the losing encode fails on a locked output, or worse, the two
//! publish over each other. The obvious way to reach it is an operator starting
//! the portable build while the Windows service is running, and the symptom is
//! a stream of unexplained ingest failures.
//!
//! The guard is a file, `playout-transcode.lock`, in the **data** directory and
//! not next to the executable: since T2-2 those differ, and the data directory
//! is the thing two processes actually contend over. Two installs with separate
//! data directories are a supported layout and are not blocked.
//!
//! The operating system holds the lock, for as long as the process lives and no
//! longer. A crash or a power cut can leave the file behind, never the lock, and
//! it counts for every account. The process id in the file is only there to be
//! read. It decided until 4.0.0-alpha.0, and Windows gives the number of a dead
//! process to another one: then the service refused to start until somebody
//! deleted the file.
//!
//! Version 1.0.0 writes its id and does not hold the file. It writes no end of
//! line and we do, which tells the two apart: see [`acquire_with`].

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The lock file's name inside the data directory.
pub const LOCK_FILE_NAME: &str = "playout-transcode.lock";

/// How long a lock that is held is asked for again. Windows lets go of what a
/// process held a moment after that process is gone.
const PATIENCE: Duration = Duration::from_secs(2);

/// Why a lock could not be taken.
#[derive(Debug)]
pub enum LockError {
    /// Another live process owns it. The id is what the file says.
    Held { pid: Option<u32>, path: PathBuf },
    /// The lock file could not be created or opened.
    Io { path: PathBuf, source: io::Error },
}

impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LockError::Held { pid, path } => write!(
                f,
                "another PlayoutTranscode instance{} is already using this data \
                 directory; its lock is {}. Stop that instance, or start this one with a \
                 different --data-dir.",
                pid.map(|p| format!(" (pid {p})")).unwrap_or_default(),
                path.display()
            ),
            LockError::Io { path, source } => write!(
                f,
                "cannot manage the instance lock {}: {}",
                path.display(),
                source
            ),
        }
    }
}

impl std::error::Error for LockError {}

/// A held single-instance lock. Releases on drop, and with the process.
#[derive(Debug)]
pub struct InstanceLock {
    path: PathBuf,
    pid: u32,
    file: Option<File>,
}

impl InstanceLock {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let ours = read_pid(&self.path) == Some(self.pid);
        // Windows deletes nothing that is held. If the next instance takes it in
        // between, it holds it too, and the file stays, as it should. Elsewhere a
        // held file can be deleted, and has to be: see `try_hold`.
        if cfg!(windows) {
            self.file = None;
        }
        if ours {
            if let Err(e) = std::fs::remove_file(&self.path) {
                tracing::warn!("Could not remove the instance lock {}: {}", self.path.display(), e);
            }
        }
    }
}

/// Take the lock in `dir` for the current process.
pub fn acquire(dir: &Path) -> Result<InstanceLock, LockError> {
    acquire_with(dir, std::process::id(), is_playout_transcode, PATIENCE)
}

/// Injectable form: `pid` is the owner to record, and `runs` says whether the
/// owner that 1.0.0 has written is still there.
pub fn acquire_with(
    dir: &Path,
    pid: u32,
    runs: impl Fn(u32) -> bool,
    patience: Duration,
) -> Result<InstanceLock, LockError> {
    let path = dir.join(LOCK_FILE_NAME);
    if let Err(source) = std::fs::create_dir_all(dir) {
        return Err(LockError::Io { path, source });
    }

    let began = Instant::now();
    let mut file = loop {
        match try_hold(&path) {
            Ok(Some(file)) => break file,
            _ if began.elapsed() < patience => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => return Err(LockError::Held { pid: read_pid(&path), path }),
            Err(source) => return Err(LockError::Io { path, source }),
        }
    };

    // It is ours. What it says is of a run that has ended, unless 1.0.0 wrote it.
    let mut said = String::new();
    let _ = file.read_to_string(&mut said);
    if !said.ends_with('\n') {
        if let Some(owner) = parse_pid(&said).filter(|owner| *owner != pid && runs(*owner)) {
            return Err(LockError::Held { pid: Some(owner), path });
        }
    }
    if !said.is_empty() {
        // Evidence of an unclean stop.
        tracing::warn!(
            "Taking over a stale instance lock at {} (previous owner {}); the last run did not \
             shut down cleanly",
            path.display(),
            parse_pid(&said).map(|p| p.to_string()).unwrap_or_else(|| "unknown".into())
        );
    }
    // Only for people, scripts and 1.0.0 to read: without it the lock holds all the same.
    // Again for a while too: a backup that reads it lets nobody write.
    while let Err(e) = std::fs::write(&path, format!("{pid}\n")) {
        if began.elapsed() >= patience {
            tracing::warn!("Could not write the process id in {}: {}", path.display(), e);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(InstanceLock { path, pid, file: Some(file) })
}

/// Opens the file, or makes it, and locks it. `None`: somebody else has it.
///
/// Others can read it, also those that let nobody write meanwhile (as .NET does),
/// so it is not open for writing here. They cannot delete it: 1.0.0 does that when
/// it cannot see the owner, which can be the process of another account.
#[cfg(windows)]
fn try_hold(path: &Path) -> io::Result<Option<File>> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, GENERIC_READ};
    use windows_sys::Win32::Storage::FileSystem::{
        LockFileEx, FILE_SHARE_READ, FILE_SHARE_WRITE, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    };
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .access_mode(GENERIC_READ)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)?;
    // SAFETY: a handle that is open, and a structure of numbers. The byte is far
    // behind the text: nobody can read one that is locked.
    let ok = unsafe {
        let mut at: windows_sys::Win32::System::IO::OVERLAPPED = std::mem::zeroed();
        at.Anonymous.Anonymous.OffsetHigh = 1;
        let how = LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY;
        LockFileEx(file.as_raw_handle() as _, how, 0, 1, 0, &mut at)
    };
    match io::Error::last_os_error() {
        _ if ok != 0 => Ok(Some(file)),
        e if e.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) => Ok(None),
        e => Err(e),
    }
}

#[cfg(not(windows))]
fn try_hold(path: &Path) -> io::Result<Option<File>> {
    use std::os::unix::fs::MetadataExt;
    let file = File::options().read(true).write(true).create(true).truncate(false).open(path)?;
    match file.try_lock() {
        // The one that had it may have deleted it since it was opened here.
        Ok(()) => Ok(std::fs::metadata(path).is_ok_and(|m| Some(m.ino()) == file.metadata().ok().map(|f| f.ino())).then_some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

fn read_pid(path: &Path) -> Option<u32> {
    parse_pid(&std::fs::read_to_string(path).ok()?)
}

fn parse_pid(text: &str) -> Option<u32> {
    text.trim().parse().ok()
}

/// Whether this process is there and is one of ours, whichever account it has.
fn is_playout_transcode(pid: u32) -> bool {
    crate::card::any_process(|id, name| id == pid && name.to_ascii_lowercase().starts_with("playouttranscod"))
        == Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};

    const NOW: Duration = Duration::ZERO;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pt-lock-{}-{}", name, uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn held_by(result: Result<InstanceLock, LockError>) -> Option<u32> {
        match result.expect_err("must refuse") {
            e @ LockError::Held { pid, .. } => {
                assert!(e.to_string().contains("already using this data directory"));
                pid
            }
            other => panic!("expected Held, got {other:?}"),
        }
    }

    /// What 1.0.0 does.
    fn acquire_as_1_0_0(dir: &Path, pid: u32, alive: impl Fn(u32) -> bool) -> Result<(), LockError> {
        let path = dir.join(LOCK_FILE_NAME);
        for _ in 0..2 {
            match File::options().write(true).create_new(true).open(&path) {
                Ok(mut f) => return io::Write::write_all(&mut f, pid.to_string().as_bytes()).map_err(|source| LockError::Io { path, source }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => match read_pid(&path) {
                    Some(owner) if owner != pid && alive(owner) => return Err(LockError::Held { pid: Some(owner), path }),
                    _ => std::fs::remove_file(&path).map_err(|source| LockError::Io { path: path.clone(), source })?,
                },
                Err(source) => return Err(LockError::Io { path, source }),
            }
        }
        unreachable!()
    }

    /// Not a test: the other process of those below, which kill it.
    #[test]
    #[ignore = "started by the other tests"]
    fn a_process_that_has_the_lock() {
        let Ok(dir) = std::env::var("PT_LOCK_TEST_DIR").map(PathBuf::from) else { return };
        let _held = match std::env::var("PT_LOCK_TEST_AS").as_deref() {
            Ok("1.0.0") => acquire_as_1_0_0(&dir, std::process::id(), |_| false).map(|()| None),
            _ => acquire(&dir).map(Some),
        }
        .unwrap();
        std::fs::write(dir.join("ready"), "").unwrap();
        std::thread::sleep(Duration::from_secs(60));
    }

    struct Other(Child);
    impl Drop for Other {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// This program again, under the name that the real one has.
    fn start(dir: &Path, version: &str) -> Other {
        let exe = dir.join(if cfg!(windows) { "PlayoutTranscode.exe" } else { "PlayoutTranscode" });
        let me = std::env::current_exe().unwrap();
        std::fs::hard_link(&me, &exe).or_else(|_| std::fs::copy(&me, &exe).map(|_| ())).unwrap();
        let child = Command::new(&exe)
            .args(["--ignored", "--exact", "instance_lock::tests::a_process_that_has_the_lock"])
            .env("PT_LOCK_TEST_DIR", dir)
            .env("PT_LOCK_TEST_AS", version)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let other = Other(child);
        let began = Instant::now();
        while !dir.join("ready").exists() {
            assert!(began.elapsed() < Duration::from_secs(30), "the other process did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        other
    }

    #[test]
    fn a_first_instance_takes_the_lock_and_writes_its_pid() {
        let dir = tmpdir("first");
        let lock = acquire_with(&dir, 4242, |_| true, NOW).expect("first acquire");
        assert_eq!(read_pid(lock.path()), Some(4242));
        drop(lock);
        // Released on drop, so the next process can start.
        assert!(!dir.join(LOCK_FILE_NAME).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_live_instance_is_refused_whatever_the_file_says() {
        let dir = tmpdir("second");
        let held = acquire_with(&dir, 4242, |_| true, NOW).expect("first acquire");
        assert_eq!(held_by(acquire_with(&dir, 5353, |_| false, NOW)), Some(4242));
        std::fs::write(held.path(), "").unwrap();
        assert_eq!(held_by(acquire_with(&dir, 5353, |_| false, NOW)), None);
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn of_many_at_once_one_starts() {
        let dir = tmpdir("many");
        for leftover in [None, Some("9999"), Some("9999\n")] {
            if let Some(text) = leftover {
                std::fs::write(dir.join(LOCK_FILE_NAME), text).unwrap();
            }
            let gate = std::sync::Barrier::new(8);
            let started: Vec<_> = std::thread::scope(|s| {
                let all: Vec<_> = (1..=8)
                    .map(|pid| {
                        let (dir, gate) = (&dir, &gate);
                        s.spawn(move || {
                            gate.wait();
                            acquire_with(dir, pid, |_| false, NOW).ok()
                        })
                    })
                    .collect();
                all.into_iter().filter_map(|t| t.join().unwrap()).collect()
            });
            assert_eq!(started.len(), 1, "{leftover:?}");
            assert_eq!(read_pid(started[0].path()), Some(started[0].pid()));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows has given the number to something else since the power went.
    #[test]
    fn a_leftover_with_the_pid_of_another_program_does_not_stop_the_start() {
        let dir = tmpdir("recycled");
        let (program, args): (_, &[&str]) =
            if cfg!(windows) { ("ping", &["-n", "60", "127.0.0.1"]) } else { ("sleep", &["60"]) };
        let stranger = Other(Command::new(program).args(args).stdout(Stdio::null()).spawn().unwrap());
        for text in [format!("{}", stranger.0.id()), format!("{}\n", stranger.0.id())] {
            std::fs::write(dir.join(LOCK_FILE_NAME), &text).unwrap();
            let lock = acquire(&dir).unwrap_or_else(|e| panic!("{text:?}: {e}"));
            assert_eq!(read_pid(lock.path()), Some(std::process::id()));
        }
        // Of ours, and it is another PlayoutTranscode that has the number now.
        std::fs::write(dir.join(LOCK_FILE_NAME), "9999\n").unwrap();
        acquire_with(&dir, 5353, |_| true, NOW).expect("what we have written does not count without the lock");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn after_a_kill_the_next_one_starts_at_once() {
        let dir = tmpdir("killed");
        let mut other = start(&dir, "");
        assert_eq!(held_by(acquire_with(&dir, 5353, |_| false, NOW)), Some(other.0.id()));
        other.0.kill().unwrap();
        let lock = acquire(&dir).expect("the lock must end with its process");
        assert_eq!(read_pid(lock.path()), Some(std::process::id()));
        drop((lock, other));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_1_0_0_that_runs_is_seen_and_a_dead_one_is_not() {
        let dir = tmpdir("old");
        let mut other = start(&dir, "1.0.0");
        assert_eq!(held_by(acquire(&dir)), Some(other.0.id()));
        assert_eq!(read_pid(&dir.join(LOCK_FILE_NAME)), Some(other.0.id()), "its file is as it was");
        other.0.kill().unwrap();
        other.0.wait().unwrap();
        acquire(&dir).expect("it is gone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_1_0_0_does_not_start_beside_us() {
        let dir = tmpdir("back");
        let lock = acquire_with(&dir, 4242, |_| false, NOW).unwrap();
        match acquire_as_1_0_0(&dir, 5353, |pid| pid == 4242) {
            Err(LockError::Held { pid, .. }) => assert_eq!(pid, Some(4242)),
            other => panic!("{other:?}"),
        }
        // It does not see a process of another account, and wants to delete the file.
        #[cfg(windows)]
        assert!(matches!(acquire_as_1_0_0(&dir, 5353, |_| false), Err(LockError::Io { .. })));
        drop(lock);
        acquire_as_1_0_0(&dir, 5353, |_| true).expect("nothing is left in its way");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_or_empty_lock_file_is_treated_as_stale() {
        let dir = tmpdir("corrupt");
        for text in [&b"not a pid"[..], b"", b"\0\0\0\0", b"\xff\xfe1\x002\x00", b"99999999999"] {
            std::fs::write(dir.join(LOCK_FILE_NAME), text).unwrap();
            let lock = acquire_with(&dir, 5353, |_| true, NOW).unwrap_or_else(|e| panic!("{text:?}: {e}"));
            assert_eq!(read_pid(lock.path()), Some(5353));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_leftover_that_cannot_be_written_does_not_stop_the_start() {
        let dir = tmpdir("readonly");
        let path = dir.join(LOCK_FILE_NAME);
        std::fs::write(&path, "9999").unwrap();
        let writable = std::fs::metadata(&path).unwrap().permissions();
        let mut only = writable.clone();
        only.set_readonly(true);
        // Elsewhere it has to be opened for writing.
        if cfg!(windows) {
            std::fs::set_permissions(&path, only).unwrap();
        }
        let lock = acquire_with(&dir, 5353, |_| false, NOW).expect("the lock is not in the text");
        held_by(acquire_with(&dir, 6464, |_| false, NOW));
        std::fs::set_permissions(&path, writable).unwrap();
        drop(lock);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The backup of Aether reads it so, and so does `[IO.File]::ReadAllText`.
    #[cfg(windows)]
    #[test]
    fn it_can_be_read_and_not_deleted_while_it_is_held() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tmpdir("read");
        let lock = acquire_with(&dir, 4242, |_| true, NOW).unwrap();
        let mut said = String::new();
        let mut file = File::options().read(true).share_mode(1).open(lock.path()).expect("shares only reading");
        file.read_to_string(&mut said).unwrap();
        assert_eq!(said, "4242\n");
        drop(file);
        assert!(std::fs::remove_file(lock.path()).is_err());
        drop(lock);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn the_pid_is_written_when_a_backup_has_read_the_leftover() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tmpdir("backup");
        let path = dir.join(LOCK_FILE_NAME);
        std::fs::write(&path, "9999\n").unwrap();
        let backup = File::options().read(true).share_mode(1).open(&path).unwrap();
        let reads = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(backup);
        });
        let lock = acquire_with(&dir, 5353, |_| true, Duration::from_secs(20)).unwrap();
        assert_eq!(read_pid(lock.path()), Some(5353));
        reads.join().unwrap();
        drop(lock);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropping_a_lock_that_someone_else_has_written_leaves_the_file_alone() {
        let dir = tmpdir("stolen");
        let lock = acquire_with(&dir, 4242, |_| true, NOW).expect("first acquire");
        std::fs::write(dir.join(LOCK_FILE_NAME), "7777").unwrap();
        drop(lock);
        assert_eq!(read_pid(&dir.join(LOCK_FILE_NAME)), Some(7777));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
