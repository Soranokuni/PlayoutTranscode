//! Encoding the picture on a graphics card (`[encoding] hardware_encoder`).
//!
//! Off by default, and libx264 stays the measure. A card gets the work of a
//! profile only after [`test`] encoded films of this station on it, on this
//! computer, and they came out as good as those of libx264 and built the way
//! PlayOut expects ([`crate::conform`]). Then every single file is held to the
//! same structure, and whatever goes wrong is encoded again with libx264.
//!
//! CasparCG draws on the card, so nothing here touches it while Aether is on
//! air, or while nobody knows whether it is.

use crate::bootstrap::ToolPaths;
use crate::config::{AppConfig, ProfileConfig};
use crate::probe::ProbeData;
use crate::profiles::{EncodingProfile, ProfileId};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
#[cfg(target_os = "windows")]
const NO_WINDOW_BELOW_NORMAL: u32 = 0x0800_0000 | 0x0000_4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Card {
    #[default]
    Off,
    Nvenc,
    Qsv,
    Amf,
}

impl Card {
    pub fn is_off(&self) -> bool {
        *self == Self::Off
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "libx264",
            Self::Nvenc => "NVENC",
            Self::Qsv => "QSV",
            Self::Amf => "AMF",
        }
    }

    /// The encoder and its rate control: the quality of the profile, inside the
    /// limits of the profile. What a card makes of them, [`test`] tells.
    ///
    /// Every key frame an IDR picture, and none beside those that `-g` puts.
    pub fn args(self, limits: &ProfileConfig) -> Vec<String> {
        let quality = limits.crf.to_string();
        let most = crate::processor::parse_ffmpeg_rate_bps(&limits.maxrate).unwrap_or(0);
        // QSV knows a quality or a limit, not both.
        let average = (most * 7 / 10).to_string();
        let own: Vec<&str> = match self {
            Self::Off => Vec::new(),
            Self::Nvenc => vec![
                "-c:v", "h264_nvenc", "-preset", "p6", "-tune", "hq", "-rc", "vbr", "-cq", &quality, "-b:v", "0",
                "-spatial-aq", "1", "-no-scenecut", "1", "-forced-idr", "1", "-bf", "2",
            ],
            Self::Qsv => vec![
                "-c:v", "h264_qsv", "-preset", "slow", "-b:v", &average, "-look_ahead", "0", "-forced_idr", "1",
                "-idr_interval", "0", "-bf", "2",
            ],
            Self::Amf => vec![
                "-c:v", "h264_amf", "-usage", "transcoding", "-quality", "quality", "-rc", "qvbr", "-qvbr_quality_level",
                &quality, "-b:v", &average, "-forced_idr", "1", "-bf", "2",
            ],
        };
        own.into_iter().chain(["-maxrate", &limits.maxrate, "-bufsize", &limits.bufsize]).map(String::from).collect()
    }
}

// --- What the test found --------------------------------------------------

/// VMAF of all the frames, and of the worst hundredth.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Score {
    pub mean: f64,
    pub low: f64,
}

/// How far below libx264 a card may be. A difference of 6 is what people begin
/// to see between two pictures; a single bad moment shows more than the mean.
const MEAN_BELOW: f64 = 1.0;
const LOW_BELOW: f64 = 3.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub profile: String,
    pub passed: bool,
    /// Why not.
    pub why: Option<String>,
    /// The worst of the films, for each encoder.
    pub card: Option<Score>,
    pub libx264: Option<Score>,
    pub tested_at: String,
    /// What was tested: [`subject`].
    subject: String,
}

/// Everything the verdict hangs on: this computer, its cards and drivers, the
/// FFmpeg, and the settings of both encoders. When one of them changes, the test
/// has to be made again.
fn subject(tools: &ToolPaths, config: &AppConfig, card: Card, profile: &EncodingProfile) -> String {
    let ffmpeg = std::fs::metadata(&tools.ffmpeg).ok();
    let changed = ffmpeg.as_ref().and_then(|m| m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok());
    format!(
        "{} [{}] {} {} {} / {} {}",
        std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_default(),
        cards_and_drivers(),
        ffmpeg.map_or(0, |m| m.len()),
        changed.map_or(0, |t| t.as_secs()),
        card.args(&profile.config_for(config)).join(" "),
        config.encoding.preset,
        config.encoding.tune,
    )
}

/// The graphics cards of this computer with the version of their drivers, as
/// Windows keeps them for its display class.
#[cfg(target_os = "windows")]
fn cards_and_drivers() -> String {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let read = |number: usize, name: &str| {
        let class = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
        let (key, name) = (wide(&format!("{class}\\{number:04}")), wide(name));
        let mut text = [0u16; 256];
        let mut bytes = std::mem::size_of_val(&text) as u32;
        // SAFETY: both names end in a NUL, and `bytes` is the size of `text`.
        let result = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ,
                std::ptr::null_mut(), text.as_mut_ptr().cast(), &mut bytes,
            )
        };
        let long = (bytes as usize / 2).saturating_sub(1).min(text.len());
        (result == 0).then(|| String::from_utf16_lossy(&text[..long]))
    };
    let mut all: Vec<String> = (0..32)
        .filter_map(|n| Some(format!("{} {}", read(n, "DriverDesc")?, read(n, "DriverVersion").unwrap_or_default())))
        .collect();
    all.sort();
    all.join(", ")
}

#[cfg(not(target_os = "windows"))]
fn cards_and_drivers() -> String {
    std::fs::read_to_string("/proc/driver/nvidia/version").unwrap_or_default().trim().to_string()
}

/// Whether a CasparCG runs on this computer, whoever started it. An Aether of
/// an older version never says that it is on air. `None`: cannot tell.
pub fn casparcg_runs() -> Option<bool> {
    any_process(|_, name| is_casparcg(name))
}

/// Whether `wanted` says yes to the id and the name of a process of this
/// computer, whoever started it. `None`: cannot tell.
#[cfg(target_os = "windows")]
pub(crate) fn any_process(wanted: impl Fn(u32, &str) -> bool) -> Option<bool> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    // SAFETY: the entry says its own size, and the snapshot is closed once.
    unsafe {
        let all = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if all == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        let mut more = Process32FirstW(all, &mut entry) != 0;
        while more && !found {
            let name = &entry.szExeFile;
            let long = name.iter().position(|c| *c == 0).unwrap_or(name.len());
            found = wanted(entry.th32ProcessID, &String::from_utf16_lossy(&name[..long]));
            more = Process32NextW(all, &mut entry) != 0;
        }
        let whole = found || GetLastError() == ERROR_NO_MORE_FILES;
        CloseHandle(all);
        whole.then_some(found)
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn any_process(wanted: impl Fn(u32, &str) -> bool) -> Option<bool> {
    Some(std::fs::read_dir("/proc").ok()?.flatten().any(|p| {
        let id = p.file_name().to_str().and_then(|id| id.parse().ok());
        let name = std::fs::read_to_string(p.path().join("comm"));
        id.zip(name.ok()).is_some_and(|(id, name)| wanted(id, name.trim()))
    }))
}

fn is_casparcg(name: &str) -> bool {
    name.to_ascii_lowercase().starts_with("casparcg")
}

/// Whether `runs` says for sure that there is none. Asked again when the last
/// answer is older than `every`: this is called many times a second.
pub fn no_casparcg(runs: impl Fn() -> Option<bool> + Send + Sync, every: Duration) -> impl Fn() -> bool + Send + Sync {
    let last = parking_lot::Mutex::new(None::<(std::time::Instant, bool)>);
    move || {
        let mut last = last.lock();
        match *last {
            Some((when, none)) if when.elapsed() < every => none,
            _ => {
                let none = runs() == Some(false);
                *last = Some((std::time::Instant::now(), none));
                none
            }
        }
    }
}

/// Where the verdicts are.
pub fn kept() -> PathBuf {
    crate::paths::data_dir().join("hardware-test.json")
}

/// The pieces and what is made of them, a few hundred MB while a test runs.
fn work_folder(kept: &Path) -> PathBuf {
    kept.with_extension("tmp.d")
}

/// At the start of the service: what a test left that ended with the service.
pub fn sweep() {
    let _ = std::fs::remove_dir_all(work_folder(&kept()));
}

fn verdicts(kept: &Path) -> Vec<Verdict> {
    std::fs::read(kept).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn keep(kept: &Path, new: &[Verdict]) -> Result<(), String> {
    let mut all = verdicts(kept);
    all.retain(|old| new.iter().all(|n| n.profile != old.profile));
    all.extend_from_slice(new);
    let staged = kept.with_extension("tmp");
    std::fs::write(&staged, serde_json::to_vec_pretty(&all).map_err(|e| e.to_string())?)
        .and_then(|()| std::fs::rename(&staged, kept))
        .map_err(|e| e.to_string())
}

/// 1080i stays with libx264: today's cards make fields as pictures of their own
/// or none at all, and PlayOut's seek was only proven with ours.
fn can_make(profile: &EncodingProfile) -> Result<(), String> {
    if profile.interlaced { Err("1080i is made by libx264 only".into()) } else { Ok(()) }
}

/// Whether the card of the settings may encode a file of this profile now. The
/// answer is `Err` with the reason, for the QC report.
pub fn may_encode(kept: &Path, tools: &ToolPaths, config: &AppConfig, profile: &EncodingProfile, free: bool) -> Result<Card, String> {
    let card = config.encoding.hardware_encoder;
    can_make(profile)?;
    let subject = subject(tools, config, card, profile);
    match verdicts(kept).into_iter().find(|v| v.profile == short(profile.id)) {
        None => Err("not tested on this computer".into()),
        Some(v) if v.subject != subject => Err("the settings, the driver or FFmpeg changed after the test".into()),
        Some(v) if !v.passed => Err(format!("the test failed: {}", v.why.unwrap_or_default())),
        Some(_) if !free => Err("Aether or CasparCG is on air, or may be".into()),
        Some(_) => Ok(card),
    }
}

fn short(id: ProfileId) -> &'static str {
    match id {
        ProfileId::ProfileA => "a",
        ProfileId::ProfileB => "b",
        ProfileId::ProfileC => "c",
    }
}

/// For `GET /api/v2/hardware-test`.
pub fn status(kept: &Path, tools: Option<&ToolPaths>, config: &AppConfig, free: bool) -> serde_json::Value {
    let card = config.encoding.hardware_encoder;
    let all = verdicts(kept);
    let profiles: Vec<_> = [ProfileId::ProfileA, ProfileId::ProfileB, ProfileId::ProfileC]
        .into_iter()
        .map(|id| {
            let profile = EncodingProfile::by_id(id);
            let now = match tools {
                _ if card.is_off() => Err("hardware_encoder is off".to_string()),
                None => Err("no FFmpeg".to_string()),
                Some(tools) => may_encode(kept, tools, config, profile, free),
            };
            let tested = all.iter().find(|v| v.profile == short(id));
            serde_json::json!({
                "profile": short(id),
                "used_now": now.is_ok(),
                "why_not": now.err(),
                "passed": tested.map(|v| v.passed),
                "vmaf": tested.and_then(|v| v.card),
                "vmaf_libx264": tested.and_then(|v| v.libx264),
                "tested_at": tested.map(|v| &v.tested_at),
            })
        })
        .collect();
    serde_json::json!({ "hardware_encoder": card, "running": RUNNING.load(Ordering::SeqCst), "profiles": profiles })
}

// --- The test -------------------------------------------------------------

static RUNNING: AtomicBool = AtomicBool::new(false);

/// One test at a time. The next can start when this is dropped.
pub struct Turn(());

pub fn turn() -> Option<Turn> {
    (!RUNNING.swap(true, Ordering::SeqCst)).then_some(Turn(()))
}

impl Drop for Turn {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

const FILMS: usize = 3;
const SECONDS: f64 = 8.0;

/// Encodes `input` the way the service would. `Card::Off` is libx264.
type Encode<'a> = &'a dyn Fn(Card, &Path, &Path, &ProbeData, &EncodingProfile) -> Result<(), String>;

/// Encodes 8 s of up to three films on the card and with libx264, for each
/// profile a card can do, and keeps the verdicts. `films`: finished ones of this
/// service, the latest first. `free` is asked all the time; when it says no,
/// everything ends at once and nothing is kept.
pub fn test(
    kept: &Path,
    tools: &ToolPaths,
    config: &AppConfig,
    films: &[PathBuf],
    free: Arc<dyn Fn() -> bool + Send + Sync>,
) -> Result<Vec<Verdict>, String> {
    let encode = |card: Card, input: &Path, output: &Path, src: &ProbeData, profile: &EncodingProfile| {
        let with = ProbeData { card, ..src.clone() };
        let args = profile.build_ffmpeg_args_with_audio(
            config, &input.to_string_lossy(), &output.to_string_lossy(), &with, &config.effective_audio_policy(), None,
        )?;
        ffmpeg(tools, None, &args).map(drop)
    };
    test_with(kept, tools, config, films, free, &encode)
}

fn test_with(
    kept: &Path,
    tools: &ToolPaths,
    config: &AppConfig,
    films: &[PathBuf],
    free: Arc<dyn Fn() -> bool + Send + Sync>,
    encode: Encode,
) -> Result<Vec<Verdict>, String> {
    // Once it was not free, the test is over: what was cut short then is no
    // verdict, even if it is free again a moment later.
    let taken = AtomicBool::new(false);
    let free: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
        if !free() {
            taken.store(true, Ordering::SeqCst);
        }
        !taken.load(Ordering::SeqCst)
    });
    let asked = free.clone();
    let _scope = crate::child::interrupt_scope(Arc::new(move || !asked()));
    let dir = work_folder(kept);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let _gone_at_the_end = Folder(dir.clone());

    // The same pieces for each profile, without a loss of their own.
    let mut pieces = Vec::new();
    for film in films {
        if pieces.len() == FILMS || !free() {
            break;
        }
        let Ok(probe) = crate::probe::probe_media(tools, film) else { continue };
        if probe.is_interlaced() || probe.duration_secs < SECONDS + 2.0 {
            continue;
        }
        let piece = dir.join(format!("piece{}.mkv", pieces.len()));
        let from = ((probe.duration_secs - SECONDS) / 2.0).floor().to_string();
        let (film, to, long) = (film.to_string_lossy(), piece.to_string_lossy(), SECONDS.to_string());
        let args = ["-ss", &from, "-t", &long, "-i", &film, "-map", "0:v:0", "-c:v", "libx264", "-preset", "ultrafast", "-qp", "0", &to];
        ffmpeg(tools, None, &args.map(String::from))?;
        pieces.push(piece);
    }
    if free() && pieces.is_empty() {
        return Err("no finished 25p film of 10 s or more to test with".into());
    }

    let mut out = Vec::new();
    for id in [ProfileId::ProfileA, ProfileId::ProfileC] {
        let profile = EncodingProfile::by_id(id);
        if !profile.config_for(config).enabled {
            continue;
        }
        let (mut card, mut libx264) = (None, None);
        let tried = pieces.iter().try_for_each(|piece| {
            let (on_card, on_cpu) = one_film(&dir, tools, config, piece, profile, encode)?;
            let worst = |so_far: &mut Option<Score>, new: Score| {
                let old = so_far.unwrap_or(new);
                *so_far = Some(Score { mean: old.mean.min(new.mean), low: old.low.min(new.low) });
            };
            worst(&mut card, on_card);
            worst(&mut libx264, on_cpu);
            good_enough(on_card, on_cpu)
        });
        // Not a verdict about the card.
        if !free() {
            return Err("Aether went on air, CasparCG started, or the service stops: the test ended without a result".into());
        }
        out.push(Verdict {
            profile: short(id).to_string(),
            passed: tried.is_ok(),
            why: tried.err(),
            card,
            libx264,
            tested_at: chrono::Utc::now().to_rfc3339(),
            subject: subject(tools, config, config.encoding.hardware_encoder, profile),
        });
    }
    keep(kept, &out)?;
    Ok(out)
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn one_film(
    dir: &Path,
    tools: &ToolPaths,
    config: &AppConfig,
    piece: &Path,
    profile: &EncodingProfile,
    encode: Encode,
) -> Result<(Score, Score), String> {
    let src = crate::probe::probe_media(tools, piece)?;
    let score = |card: Card, name: &str| {
        let made = dir.join(name);
        encode(card, piece, &made, &src, profile)?;
        if !card.is_off() {
            built_like_ours(tools, config, &made, profile)?;
        }
        vmaf(dir, tools, &made, piece)
    };
    Ok((score(config.encoding.hardware_encoder, "card.mp4")?, score(Card::Off, "x264.mp4")?))
}

fn good_enough(card: Score, libx264: Score) -> Result<(), String> {
    if card.mean < libx264.mean - MEAN_BELOW || card.low < libx264.low - LOW_BELOW {
        return Err(format!(
            "VMAF {:.1} (lowest {:.1}), libx264 {:.1} (lowest {:.1})",
            card.mean, card.low, libx264.mean, libx264.low
        ));
    }
    Ok(())
}

/// What is asked of a file whose picture is kept: an IDR picture every 50
/// frames and nowhere else, every frame in its place, the colours in the stream
/// itself, no peak above the limits.
pub fn built_like_ours(tools: &ToolPaths, config: &AppConfig, made: &Path, profile: &EncodingProfile) -> Result<(), String> {
    let mut probe = crate::probe::probe_media(tools, made)?;
    // Our own filters gave it whole frames, and `check` reads in the stream
    // that they are. Looking at them says nothing about a still picture.
    probe.idet = Some(crate::probe::IdetCounts { tff: 0, bff: 0, progressive: crate::probe::IDET_FRAMES.into(), undetermined: 0 });
    crate::conform::check(tools, config, made, &probe, profile)
}

fn vmaf(dir: &Path, tools: &ToolPaths, made: &Path, reference: &Path) -> Result<Score, String> {
    // With other colour tags on one of them, FFmpeg would convert it first and
    // compare that.
    let same_clock = |n: u8, name: &str| {
        format!(
            "[{n}:v]settb=AVTB,setpts=PTS-STARTPTS,\
             setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709,format=yuv420p[{name}]"
        )
    };
    let threads = crate::child::thread_limit().unwrap_or(4);
    let graph = format!(
        "{};{};[made][ref]libvmaf=log_fmt=json:log_path=vmaf.json:n_threads={threads}",
        same_clock(0, "made"),
        same_clock(1, "ref")
    );
    let (made, reference) = (made.to_string_lossy(), reference.to_string_lossy());
    let args = ["-i", &made, "-i", &reference, "-lavfi", &graph, "-an", "-f", "null", "-"].map(String::from);
    let log = dir.join("vmaf.json");
    let _ = std::fs::remove_file(&log);
    // In the folder itself: a drive letter has a colon, which the filter's own
    // options would be cut at.
    ffmpeg(tools, Some(dir), &args).map_err(|e| format!("VMAF: {e}"))?;
    score_from(&std::fs::read(&log).map_err(|e| format!("VMAF: {e}"))?)
}

fn score_from(log: &[u8]) -> Result<Score, String> {
    let log: serde_json::Value = serde_json::from_slice(log).map_err(|e| format!("VMAF: {e}"))?;
    let frames = log["frames"].as_array().ok_or("VMAF: no frames")?;
    let mut all: Vec<f64> = frames.iter().filter_map(|f| f["metrics"]["vmaf"].as_f64()).filter(|v| v.is_finite()).collect();
    // Fewer than were encoded: something is missing at the end of one of them.
    if (all.len() as f64) < SECONDS * 25.0 - 1.0 {
        return Err(format!("VMAF: only {} frames were compared", all.len()));
    }
    all.sort_by(f64::total_cmp);
    let worst = &all[..(all.len() / 100).max(1)];
    let mean = |of: &[f64]| of.iter().sum::<f64>() / of.len() as f64;
    Ok(Score { mean: mean(&all), low: mean(worst) })
}

fn ffmpeg(tools: &ToolPaths, dir: Option<&Path>, args: &[String]) -> Result<Vec<u8>, String> {
    let mut command = Command::new(&tools.ffmpeg);
    command.args(["-hide_banner", "-nostats", "-nostdin", "-y", "-v", "error"]);
    // The arguments of a job ask for more than the errors.
    let loud = args.iter().position(|a| a == "-loglevel").unwrap_or(args.len());
    command.args(&args[..loud]).args(args.iter().skip(loud + 2));
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    #[cfg(target_os = "windows")]
    command.creation_flags(NO_WINDOW_BELOW_NORMAL);
    let out = crate::child::output_with_timeout(&mut command, Duration::from_secs(600)).map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    // The first line is the cause; those after it say who heard of it.
    let said = String::from_utf8_lossy(&out.stderr);
    let cause = said.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("FFmpeg failed");
    Err(cause.chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(card: Card) -> AppConfig {
        let mut config = AppConfig::default();
        config.encoding.hardware_encoder = card;
        config
    }

    fn passed(profile: &EncodingProfile, tools: &ToolPaths, config: &AppConfig) -> Verdict {
        Verdict {
            profile: short(profile.id).into(),
            passed: true,
            why: None,
            card: None,
            libx264: None,
            tested_at: String::new(),
            subject: subject(tools, config, config.encoding.hardware_encoder, profile),
        }
    }

    #[test]
    fn a_card_works_only_after_its_own_test_and_off_air() {
        let dir = std::env::temp_dir().join(format!("pt-card-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let kept = dir.join("hardware-test.json");
        let tools = ToolPaths { ffmpeg: dir.join("ffmpeg"), ffprobe: dir.join("ffprobe") };
        std::fs::write(&tools.ffmpeg, "one").unwrap();
        let config = settings(Card::Nvenc);
        let [a, b, c] = [ProfileId::ProfileA, ProfileId::ProfileB, ProfileId::ProfileC].map(EncodingProfile::by_id);
        let ask = |config: &AppConfig, profile: &EncodingProfile, free: bool| may_encode(&kept, &tools, config, profile, free);

        assert!(ask(&config, a, true).unwrap_err().contains("not tested"));
        std::fs::write(&kept, "{ not a list").unwrap();
        assert!(ask(&config, a, true).is_err(), "a broken file is no test");
        keep(&kept, &[passed(a, &tools, &config), passed(b, &tools, &config)]).unwrap();
        assert_eq!(ask(&config, a, true), Ok(Card::Nvenc));
        assert!(ask(&config, a, false).unwrap_err().contains("on air"));
        assert!(ask(&config, b, true).unwrap_err().contains("1080i"), "whatever the file says");
        assert!(ask(&config, c, true).unwrap_err().contains("not tested"), "each profile for itself");

        // Another card, other settings, another FFmpeg.
        assert!(ask(&settings(Card::Qsv), a, true).unwrap_err().contains("changed"));
        let changes: [fn(&mut AppConfig); 3] =
            [|c| c.profile_a.crf -= 1, |c| c.encoding.preset = "veryslow".into(), |c| c.encoding.tune = "grain".into()];
        for change in changes {
            let mut other = config.clone();
            change(&mut other);
            assert!(ask(&other, a, true).unwrap_err().contains("changed"));
        }
        std::fs::write(&tools.ffmpeg, "another").unwrap();
        assert!(ask(&config, a, true).unwrap_err().contains("changed"));

        // A later test takes the place of the one before, and leaves the others.
        let failed = Verdict { passed: false, why: Some("VMAF 80".into()), ..passed(a, &tools, &config) };
        keep(&kept, &[failed, passed(c, &tools, &config)]).unwrap();
        assert!(ask(&config, a, true).unwrap_err().contains("VMAF 80"));
        assert_eq!(ask(&config, c, true), Ok(Card::Nvenc));
        assert_eq!(verdicts(&kept).len(), 3);
        let said = status(&kept, Some(&tools), &config, true);
        assert_eq!((said["profiles"][0]["used_now"].as_bool(), said["profiles"][2]["used_now"].as_bool()), (Some(false), Some(true)));
        let off = status(&kept, Some(&tools), &settings(Card::Off), true);
        assert!(off["profiles"].as_array().unwrap().iter().all(|p| p["used_now"] == false));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_closed_switch_changes_neither_the_settings_nor_the_encode() {
        let json = serde_json::to_string(&settings(Card::Off).encoding).unwrap();
        assert!(!json.contains("hardware"), "{json}");
        for id in [ProfileId::ProfileA, ProfileId::ProfileC] {
            let profile = EncodingProfile::by_id(id);
            let args = |card: Card| {
                let src = ProbeData { card, ..ProbeData::conforming_mezzanine_for_tests() };
                let config = settings(card);
                profile.build_ffmpeg_args_with_audio(&config, "in", "out", &src, &config.effective_audio_policy(), None).unwrap()
            };
            let after = |args: &[String], name: &str| args.iter().position(|a| a == name).map(|i| args[i + 1].clone());
            let ours = args(Card::Off);
            assert_eq!(after(&ours, "-c:v").as_deref(), Some("libx264"));
            assert!(after(&ours, "-x264-params").is_some());
            for card in [Card::Nvenc, Card::Qsv, Card::Amf] {
                let with = args(card);
                assert!(!with.iter().any(|a| a.contains("x264") || a == "-crf" || a == "-tune" && card != Card::Nvenc), "{with:?}");
                // What the two have to agree in: the picture, the GOP, the
                // limits, the colours and the sound.
                for same in ["-vf", "-g", "-r", "-maxrate", "-bufsize", "-profile:v", "-colorspace", "-color_trc", "-color_primaries", "-color_range", "-movflags", "-c:a", "-ar", "-b:a"] {
                    assert_eq!(after(&with, same), after(&ours, same), "{card:?} {same}");
                }
                assert_eq!(with.last().unwrap(), "out");
            }
        }
    }

    #[test]
    fn as_good_as_libx264_means_every_moment() {
        let x264 = Score { mean: 96.0, low: 90.0 };
        assert!(good_enough(Score { mean: 95.0, low: 87.0 }, x264).is_ok());
        assert!(good_enough(Score { mean: 94.9, low: 90.0 }, x264).unwrap_err().contains("94.9"));
        assert!(good_enough(Score { mean: 97.0, low: 86.9 }, x264).is_err(), "one bad moment");

        let log = |scores: &[f64]| {
            let frames: Vec<_> = scores.iter().map(|v| serde_json::json!({ "metrics": { "vmaf": v } })).collect();
            serde_json::to_vec(&serde_json::json!({ "frames": frames })).unwrap()
        };
        let mut scores = vec![95.0; 200];
        (scores[7], scores[90]) = (40.0, 60.0);
        let s = score_from(&log(&scores)).unwrap();
        assert_eq!((s.low, (s.mean * 100.0).round()), (50.0, 9455.0));
        assert!(score_from(&log(&scores[..150])).unwrap_err().contains("150"));
        assert!(score_from(b"{}").is_err());
        assert!(score_from(b"nothing").is_err());
    }

    #[test]
    fn a_casparcg_that_runs_or_may_run_has_the_card() {
        use std::sync::atomic::AtomicUsize;
        assert!(["casparcg.exe", "CasparCG.exe", "casparcg"].iter().all(|n| is_casparcg(n)));
        assert!(!is_casparcg("PlayoutTranscode.exe"));
        // Whatever runs here, this can be told.
        assert!(casparcg_runs().is_some());

        let config = |card: Card, alone: bool| crate::config::EncodingConfig {
            hardware_encoder: card,
            hardware_without_aether: alone,
            ..Default::default()
        };
        let service = crate::service_handle::ServiceHandle::new();
        // 0: none, 1: one, 2: cannot tell.
        let (now, asked) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let free = |config: &crate::config::EncodingConfig, every: u64| {
            let (now, asked) = (now.clone(), asked.clone());
            let runs = move || {
                asked.fetch_add(1, Ordering::SeqCst);
                [Some(false), Some(true), None][now.load(Ordering::SeqCst)]
            };
            service.card_is_free_beside(config, no_casparcg(runs, Duration::from_millis(every)))
        };
        let on = config(Card::Nvenc, true);
        let is_free = free(&on, 0);
        assert!(is_free());
        now.store(1, Ordering::SeqCst);
        assert!(!is_free(), "it started in the middle");
        assert!(!free(&on, 0)(), "it runs already");
        now.store(2, Ordering::SeqCst);
        assert!(!is_free(), "nobody knows");
        now.store(0, Ordering::SeqCst);
        assert!(is_free());

        // Seldom, and only with both switches on.
        asked.store(0, Ordering::SeqCst);
        let seldom = free(&on, 60_000);
        assert!((0..50).all(|_| seldom()));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert!(!free(&config(Card::Off, true), 0)() && !free(&config(Card::Nvenc, false), 0)());
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn one_test_at_a_time() {
        let first = turn().unwrap();
        assert!(turn().is_none());
        drop(first);
        assert!(turn().is_some());
    }

    /// The whole test, with libx264 in the place of the card: no such card is
    /// needed for that.
    #[test]
    #[ignore = "needs FFmpeg: set PLAYOUT_TEST_FFMPEG to its folder and pass --include-ignored"]
    fn the_test_lets_only_a_good_card_through() {
        let bin = PathBuf::from(std::env::var_os("PLAYOUT_TEST_FFMPEG").expect("the folder of FFmpeg"));
        let exe = |name: &str| bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let tools = ToolPaths { ffmpeg: exe("ffmpeg"), ffprobe: exe("ffprobe") };
        let dir = std::env::temp_dir().join(format!("pt-card-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let kept = dir.join("hardware-test.json");
        let film = dir.join("film.mp4");
        let make = "-f lavfi -i testsrc2=s=1920x1080:r=25:d=11 -c:v libx264 -preset ultrafast -crf 18 -pix_fmt yuv420p";
        let to = film.to_string_lossy().into_owned();
        ffmpeg(&tools, None, &make.split(' ').chain([to.as_str()]).map(String::from).collect::<Vec<_>>()).unwrap();

        let mut config = settings(Card::Amf);
        // The fastest one makes a Baseline stream, whatever else is asked.
        config.encoding.preset = "superfast".into();
        config.profile_c.enabled = false;
        let films = [dir.join("gone.mp4"), film.clone()];
        let a = EncodingProfile::by_id(ProfileId::ProfileA);
        let run = |swap: &dyn Fn(Card, &mut Vec<String>), free: Arc<dyn Fn() -> bool + Send + Sync>| {
            test_with(&kept, &tools, &config, &films, free, &|card, input, output, src, profile| {
                let args = profile.build_ffmpeg_args_with_audio(
                    &config, &input.to_string_lossy(), &output.to_string_lossy(), src, &config.effective_audio_policy(), None,
                );
                let mut args = args?;
                swap(card, &mut args);
                ffmpeg(&tools, None, &args).map(drop)
            })
        };
        let set = |args: &mut Vec<String>, name: &str, value: &str| {
            let at = args.iter().position(|a| a == name).unwrap();
            args[at + 1] = value.into();
        };
        let always = || -> Arc<dyn Fn() -> bool + Send + Sync> { Arc::new(|| true) };

        let good = run(&|_, _| {}, always()).unwrap();
        println!("good: {good:?}");
        assert!(good[0].passed && good.len() == 1, "{good:?}");
        assert!(good[0].libx264.unwrap().mean > 90.0, "the film has no colour tags, and that is no difference: {good:?}");
        assert_eq!(may_encode(&kept, &tools, &config, a, true), Ok(Card::Amf));

        assert!(!work_folder(&kept).exists());

        // Nothing is kept of a test that Aether ended, even if it was on air for
        // a moment only, and the old one stands.
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let ended = run(&|_, _| {}, Arc::new(move || asked.fetch_add(1, Ordering::SeqCst) != 6));
        assert!(ended.unwrap_err().contains("on air"));
        assert!(may_encode(&kept, &tools, &config, a, true).is_ok());

        let coarse = run(&|card, args| if !card.is_off() { set(args, "-crf", "45") }, always()).unwrap();
        println!("coarse: {coarse:?}");
        assert!(!coarse[0].passed && coarse[0].why.as_ref().unwrap().contains("VMAF"));
        assert!(may_encode(&kept, &tools, &config, a, true).unwrap_err().contains("VMAF"));

        let long_gop = "open-gop=0:keyint=100:min-keyint=100:scenecut=0";
        let built = run(&|card, args| if !card.is_off() { set(args, "-x264-params", long_gop) }, always()).unwrap();
        println!("long GOP: {built:?}");
        assert!(built[0].why.as_ref().unwrap().contains("IDR"));

        // The real arguments, on a computer without that card.
        let real = test(&kept, &tools, &config, &films, always()).unwrap();
        println!("no card: {real:?}");
        assert!(!real[0].passed && !real[0].why.as_ref().unwrap().contains("Input"), "the cause, not the first line: {real:?}");
        let none = test(&kept, &tools, &config, &[], always());
        assert!(none.unwrap_err().contains("no finished"));

        // A still picture is no fault of the card.
        let bars = dir.join("bars.mp4");
        let make = "-f lavfi -i smptehdbars=s=1920x1080:r=25:d=11 -c:v libx264 -preset ultrafast -pix_fmt yuv420p";
        let to = bars.to_string_lossy().into_owned();
        ffmpeg(&tools, None, &make.split(' ').chain([to.as_str()]).map(String::from).collect::<Vec<_>>()).unwrap();
        let still = test_with(&kept, &tools, &config, &[bars], always(), &|_, input, output, src, profile| {
            let args = profile.build_ffmpeg_args_with_audio(
                &config, &input.to_string_lossy(), &output.to_string_lossy(), src, &config.effective_audio_policy(), None,
            );
            ffmpeg(&tools, None, &args?).map(drop)
        });
        println!("still: {still:?}");
        assert!(still.unwrap()[0].passed);
        assert!(!work_folder(&kept).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
