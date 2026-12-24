// Stand-in for ffmpeg.exe / ffprobe.exe, used only by measure-ingest.ps1.
//
// The service is pointed at two copies of this program through
// `[toolchain_policy]`. Each one runs the real tool with the same arguments and
// the same stdin/stdout/stderr, then appends one line to PT_SHIM_LOG: when it
// ran, what it cost and what it was asked to do. That is how a run counts and
// times every child process without changing the service, so the same script
// measures any build of it, the return point included.
//
// Built by the script with plain `rustc`; not part of the crate.

use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FileTime {
    low: u32,
    high: u32,
}

impl FileTime {
    fn ms(self) -> u64 {
        (((self.high as u64) << 32) | self.low as u64) / 10_000
    }
}

#[repr(C)]
#[derive(Default)]
struct MemoryCounters {
    cb: u32,
    page_faults: u32,
    peak_working_set: usize,
    working_set: usize,
    rest: [usize; 6],
}

/// JOBOBJECT_EXTENDED_LIMIT_INFORMATION, 64-bit layout. Only the flags are used.
#[repr(C)]
#[derive(Default)]
struct JobLimits {
    process_time: i64,
    job_time: i64,
    flags: u32,
    rest: [u64; 15],
}

#[link(name = "kernel32")]
extern "system" {
    fn GetProcessTimes(
        process: *mut std::ffi::c_void,
        creation: *mut FileTime,
        exit: *mut FileTime,
        kernel: *mut FileTime,
        user: *mut FileTime,
    ) -> i32;
    fn CreateJobObjectW(
        security: *const std::ffi::c_void,
        name: *const u16,
    ) -> *mut std::ffi::c_void;
    fn SetInformationJobObject(
        job: *mut std::ffi::c_void,
        class: i32,
        info: *const JobLimits,
        size: u32,
    ) -> i32;
    fn AssignProcessToJobObject(
        job: *mut std::ffi::c_void,
        process: *mut std::ffi::c_void,
    ) -> i32;
    fn K32GetProcessMemoryInfo(
        process: *mut std::ffi::c_void,
        counters: *mut MemoryCounters,
        size: u32,
    ) -> i32;
}

/// The service ends a tool that takes too long by killing this process. The real
/// tool has to end with it, or it would go on using CPU next to later stages.
/// The job handle is left open on purpose: Windows closes it when we die.
fn die_with_us(process: *mut std::ffi::c_void) {
    const _: () = assert!(std::mem::size_of::<JobLimits>() == 144);
    let limits = JobLimits {
        flags: 0x2000, // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        ..Default::default()
    };
    // SAFETY: `process` is a live child handle and `limits` outlives the calls.
    let ok = unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        SetInformationJobObject(job, 9, &limits, std::mem::size_of::<JobLimits>() as u32) != 0
            && AssignProcessToJobObject(job, process) != 0
    };
    assert!(ok, "the real tool could not be tied to this process");
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn json(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn main() {
    let exe = std::env::current_exe().expect("own path");
    let name = exe.file_name().expect("own name").to_owned();
    let real_dir = std::env::var_os("PT_SHIM_REAL_DIR").expect("PT_SHIM_REAL_DIR is not set");
    let args: Vec<_> = std::env::args_os().skip(1).collect();

    let start = now_ms();
    let mut child = Command::new(std::path::Path::new(&real_dir).join(&name))
        .args(&args)
        .spawn()
        .expect("the real tool must start");
    die_with_us(child.as_raw_handle() as *mut std::ffi::c_void);
    let status = child.wait().expect("the real tool must be waitable");
    let end = now_ms();

    let handle = child.as_raw_handle() as *mut std::ffi::c_void;
    let (mut c, mut e, mut k, mut u) = Default::default();
    let mut mem = MemoryCounters::default();
    mem.cb = std::mem::size_of::<MemoryCounters>() as u32;
    // SAFETY: `child` still owns the handle, and every out-pointer is a live local.
    unsafe {
        GetProcessTimes(handle, &mut c, &mut e, &mut k, &mut u);
        K32GetProcessMemoryInfo(handle, &mut mem, mem.cb);
    }

    if let Some(log) = std::env::var_os("PT_SHIM_LOG") {
        let args: Vec<String> = args.iter().map(|a| json(&a.to_string_lossy())).collect();
        let line = format!(
            "{{\"tool\":{},\"start_ms\":{},\"end_ms\":{},\"cpu_ms\":{},\"peak_mb\":{},\"exit\":{},\"args\":[{}]}}\n",
            json(&std::path::Path::new(&name).file_stem().unwrap().to_string_lossy()),
            start,
            end,
            k.ms() + u.ms(),
            mem.peak_working_set / (1024 * 1024),
            status.code().unwrap_or(-1),
            args.join(",")
        );
        // One write per line, so two tools finishing together do not interleave.
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
            let _ = f.write_all(line.as_bytes());
        }
    }
    std::process::exit(status.code().unwrap_or(1));
}
