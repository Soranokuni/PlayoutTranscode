//! Keeping the picture of a file that is already what the encoder would make
//! (`[encoding] copy_conforming_video`, off by default).
//!
//! The picture is copied only when nothing about it is in doubt; any doubt, and
//! any step of this that fails, means a normal encode and never a failed file.
//! The sound is made again either way, by the same chain.
//!
//! Containers and ffprobe are not asked alone. Every keyframe of a file with
//! open GOPs carries the same flag as one of a closed GOP, and a seek to it
//! shows broken frames; the box of an MP4 can call a picture BT.709 that says
//! something else itself. So [`check`] reads the H.264 stream, and
//! [`same_pictures`] decodes the source and the copy and compares every frame.

use crate::analysis::Reader;
use crate::bootstrap::ToolPaths;
use crate::config::AppConfig;
use crate::probe::{ProbeData, ScanType};
use crate::profiles::{plan_video, EncodingProfile, VideoPath, TARGET_HEIGHT, TARGET_WIDTH};
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
#[cfg(target_os = "windows")]
const NO_WINDOW_BELOW_NORMAL: u32 = 0x08000000 | 0x00004000;

/// Frames from one IDR picture to the next: 2 s, as the encoder makes them and
/// as PlayOut's seek expects them.
const GOP: u64 = 50;
const FRAME_MS: i64 = 40;

/// Why a picture is encoded after all, for the QC report.
type Doubt = String;

fn doubt<T>(why: impl Into<String>) -> Result<T, Doubt> {
    Err(why.into())
}

/// What the probe alone can tell. Costs nothing, and turns most files away.
fn from_the_probe(src: &ProbeData, profile: &EncodingProfile) -> Result<(), Doubt> {
    if src.video_codec != "h264" {
        return doubt(format!("codec {}", src.video_codec));
    }
    if (src.width, src.height) != (TARGET_WIDTH, TARGET_HEIGHT) || src.sample_aspect_ratio != "1:1" {
        return doubt(format!("picture {}x{} sar {}", src.width, src.height, src.sample_aspect_ratio));
    }
    if src.pix_fmt != "yuv420p" {
        return doubt(format!("pixel format {}", src.pix_fmt));
    }
    let tags = [&src.color_space, &src.color_transfer, &src.color_primaries, &src.color_range];
    if tags != ["bt709", "bt709", "bt709", "tv"] {
        return doubt(format!("colour {}", tags.map(String::as_str).join("/")));
    }
    if (src.fps_num, src.fps_den) != (25, 1) || src.avg_fps_den <= 0 || src.avg_fps_num != 25 * src.avg_fps_den {
        return doubt(format!("frame rate {}/{}, on average {}/{}", src.fps_num, src.fps_den, src.avg_fps_num, src.avg_fps_den));
    }
    // What the encoder would do to it: nothing but encode.
    let expected = match plan_video(profile, src).path {
        VideoPath::Progressive => ScanType::Progressive,
        VideoPath::FieldPassthrough => ScanType::Tff,
        other => return doubt(format!("needs {other:?}")),
    };
    // The frames themselves, and not a verdict that fell back to the flag.
    let seen = src.idet.is_some_and(|counts| {
        [ScanType::Progressive, ScanType::Tff, ScanType::Bff].iter().all(|flag| counts.decide(*flag) == expected)
    });
    if !seen || src.container_scan() != expected {
        return doubt(format!("scan in doubt, flagged {}", src.field_order));
    }
    Ok(())
}

/// Whether the picture of `input` can be kept as it is.
pub fn check(
    tools: &ToolPaths,
    config: &AppConfig,
    input: &Path,
    src: &ProbeData,
    profile: &EncodingProfile,
) -> Result<(), Doubt> {
    from_the_probe(src, profile)?;
    let limits = profile.config_for(config);
    let rate = |text: &str| crate::processor::parse_ffmpeg_rate_bps(text).ok_or_else(|| format!("rate {text}"));
    let (maxrate, bufsize) = (rate(&limits.maxrate)?, rate(&limits.bufsize)?);
    no_side_data(tools, input)?;

    let mut command = Command::new(&tools.ffmpeg);
    command.args(["-hide_banner", "-nostats", "-nostdin", "-v", "error"]);
    // As the encode reads it, so that time 0 is the same.
    command.args(["-analyzeduration", &config.encoding.analyzeduration, "-probesize", &config.encoding.probesize]);
    command.args(["-fflags", "+genpts+discardcorrupt", "-i"]).arg(input);
    command.args(["-map", "0:v:0", "-c", "copy", "-bsf:v", "h264_mp4toannexb", "-f", "h264", "pipe:1"]);
    command.args(["-map", "0:v:0", "-c", "copy", "-f", "framecrc", "pipe:2"]);
    // Time 0 is where the first stream that is read starts, and sound that comes
    // before the picture would move it.
    if !src.audio_stream_list().is_empty() {
        command.args(["-map", "0:a", "-c", "copy", "-f", "null", "-"]);
    }
    let interlaced = profile.interlaced;
    let (status, stream, packets) = run(&mut command, src, move |pipe| read_stream(pipe, interlaced))?;
    // First: a doubt ends the reading, and FFmpeg fails for that.
    let frames = stream.ok_or("the reader failed")??;
    if !status.success() {
        return doubt("the file does not read to its end");
    }
    timing(&String::from_utf8_lossy(&packets), frames, maxrate, bufsize)
}

/// A rotation, a crop, HDR metadata: whatever a file says beside its picture
/// would be copied along, and the encoder would have acted on it.
fn no_side_data(tools: &ToolPaths, input: &Path) -> Result<(), Doubt> {
    let mut command = Command::new(&tools.ffprobe);
    command.args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream_side_data=side_data_type"]);
    command.args(["-of", "default=nw=1:nk=1"]).arg(input);
    #[cfg(target_os = "windows")]
    command.creation_flags(NO_WINDOW_BELOW_NORMAL);
    let out = crate::child::output_with_timeout(&mut command, Duration::from_secs(300)).map_err(|e| e.to_string())?;
    let said = String::from_utf8_lossy(&out.stdout);
    match said.lines().map(str::trim).find(|l| !l.is_empty() && *l != "CPB properties") {
        Some(kind) => doubt(kind),
        None if out.status.success() => Ok(()),
        None => doubt("the file does not probe"),
    }
}

type Ran<T> = (std::process::ExitStatus, Option<T>, Vec<u8>);

fn run<T: Send + 'static>(
    command: &mut Command,
    src: &ProbeData,
    read: impl FnOnce(std::process::ChildStdout) -> T + Send + 'static,
) -> Result<Ran<T>, Doubt> {
    #[cfg(target_os = "windows")]
    command.creation_flags(NO_WINDOW_BELOW_NORMAL);
    // Half the speed the programme plays at is not a slow computer any more.
    let patience = Duration::from_secs(600) + Duration::from_secs_f64(src.duration_secs.clamp(0.0, 1e6) * 2.0);
    #[cfg(test)]
    let patience = on_the_way::before(command).unwrap_or(patience);
    crate::child::read_with_timeout(command, patience, read).map_err(|e| e.to_string())
}

/// Lets a test act at the moment a file is read for the check or for the
/// comparison, and shorten the time they have.
#[cfg(test)]
pub(crate) mod on_the_way {
    use super::*;
    use std::path::PathBuf;
    type Act = Box<dyn FnMut() -> Option<Duration> + Send>;
    static ACTS: std::sync::Mutex<Vec<(PathBuf, Act)>> = std::sync::Mutex::new(Vec::new());

    pub(crate) fn when_read(file: &Path, act: impl FnMut() -> Option<Duration> + Send + 'static) {
        ACTS.lock().unwrap().push((file.to_path_buf(), Box::new(act)));
    }

    pub(super) fn before(command: &Command) -> Option<Duration> {
        let mut acts = ACTS.lock().unwrap();
        acts.iter_mut().find(|(file, _)| command.get_args().any(|a| a == file.as_os_str())).and_then(|(_, act)| act())
    }
}

// --- Packets ------------------------------------------------------------

/// Every frame 40 ms after the one before and the first at 0, each GOP starting
/// at its own frame, and no more bits than the encoder would have spent.
/// `log`: FFmpeg's `framecrc`, where a complaint of its own would be as well.
fn timing(log: &str, frames: u64, maxrate: u64, bufsize: u64) -> Result<(), Doubt> {
    let mut tb = (0i64, 0i64);
    let mut shown = Vec::new();
    let mut sizes = Vec::new();
    for line in log.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(value) = line.strip_prefix("#tb 0:") {
            tb = crate::profiles::parse_ratio(&value.trim().replace('/', ":")).ok_or("no time base")?;
        }
        if line.starts_with('#') {
            continue;
        }
        let fields: Vec<i64> = line.split(',').take(5).map_while(|f| f.trim().parse().ok()).collect();
        let [0, _, pts, _, size] = fields[..] else { return doubt(line.chars().take(120).collect::<String>()) };
        // The flags are left out where a packet is a keyframe and nothing else.
        // A copy keeps them, and a seek goes to whatever they mark: they have to
        // be on the IDR pictures alone, which `Stream` counts.
        let flags = line.split(',').find_map(|f| f.trim().strip_prefix("F=0x"));
        let flags = flags.map_or(Ok(1), |f| u32::from_str_radix(f, 16)).map_err(|e| e.to_string())?;
        let frame = shown.len() as u64;
        // 2 is a damaged packet, 4 one that is not shown.
        if flags & 7 != u32::from(frame.is_multiple_of(GOP)) {
            return doubt(format!("frame {frame} has the flags {flags:#x}"));
        }
        shown.push(pts);
        sizes.push(size.max(0) as u64 * 8);
    }
    if shown.is_empty() || shown.len() as u64 != frames {
        return doubt(format!("{} packets for {frames} frames", shown.len()));
    }
    let at = |frame: usize| frame as i128 * i128::from(FRAME_MS) * i128::from(tb.1);
    let is_at = |pts: i64, frame: usize| i128::from(pts) * 1000 * i128::from(tb.0) == at(frame);
    if let Some(first) = shown.iter().step_by(GOP as usize).enumerate().find(|(n, pts)| !is_at(**pts, n * GOP as usize)) {
        return doubt(format!("GOP {} does not start with its first frame", first.0));
    }
    shown.sort_unstable();
    if let Some(at) = shown.iter().enumerate().position(|(n, pts)| !is_at(*pts, n)) {
        return doubt(format!("frame {at} is not at {} ms", at as i64 * FRAME_MS));
    }
    // As for each GOP below: the encoder may empty the buffer once on top of the
    // rate, which in a short file is more than the rate on average.
    let all = sizes.iter().sum::<u64>();
    if all > maxrate * frames / 25 + bufsize {
        return doubt(format!("{} bit/s", all * 25 / frames));
    }
    let most = maxrate * GOP / 25 + bufsize;
    match sizes.chunks(GOP as usize).map(|g| g.iter().sum::<u64>()).position(|bits| bits > most) {
        Some(gop) => doubt(format!("the bitrate peaks at {} s", gop * 2)),
        None => Ok(()),
    }
}

// --- The H.264 stream itself --------------------------------------------

/// Reads an Annex B stream to its end, or to the first thing that is not as the
/// encoder makes it. Returns how many frames it has.
fn read_stream(mut from: impl Read, interlaced: bool) -> Result<u64, Doubt> {
    let mut stream = Stream::new(interlaced);
    let mut chunk = vec![0u8; 1 << 18];
    loop {
        match from.read(&mut chunk) {
            Ok(0) => return stream.end(),
            Ok(n) => stream.feed(&chunk[..n])?,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return doubt(e.to_string()),
        }
    }
}

/// Enough of a NAL unit for what is read of it. Parameter sets are far smaller.
const HEAD: usize = 4096;

struct Stream {
    interlaced: bool,
    /// The last two bytes, where a start code can begin.
    tail: Vec<u8>,
    /// The start of the NAL unit that is being read. `None` before the first.
    nal: Option<Vec<u8>>,
    sps: Option<(Vec<u8>, Sps)>,
    pps: HashMap<u32, Vec<u8>>,
    frames: u64,
}

impl Stream {
    fn new(interlaced: bool) -> Self {
        Self { interlaced, tail: Vec::new(), nal: None, sps: None, pps: HashMap::new(), frames: 0 }
    }

    fn feed(&mut self, chunk: &[u8]) -> Result<(), Doubt> {
        let mut buf = std::mem::take(&mut self.tail);
        buf.extend_from_slice(chunk);
        let mut from = 0;
        let mut i = 0;
        while i + 2 < buf.len() {
            // Two of three bytes need not be looked at: 00 00 01 has no other
            // byte in it than these.
            if buf[i + 2] > 1 {
                i += 3;
            } else if buf[i..i + 3] == [0, 0, 1] {
                self.take(&buf[from..i]);
                self.end_nal()?;
                self.nal = Some(Vec::new());
                i += 3;
                from = i;
            } else {
                i += 1;
            }
        }
        let keep = buf.len().saturating_sub(2).max(from);
        self.take(&buf[from..keep]);
        self.tail = buf[keep..].to_vec();
        Ok(())
    }

    fn take(&mut self, bytes: &[u8]) {
        if let Some(nal) = &mut self.nal {
            let room = HEAD - nal.len();
            nal.extend_from_slice(&bytes[..bytes.len().min(room)]);
        }
    }

    fn end(mut self) -> Result<u64, Doubt> {
        let tail = std::mem::take(&mut self.tail);
        self.take(&tail);
        self.end_nal()?;
        Ok(self.frames)
    }

    fn end_nal(&mut self) -> Result<(), Doubt> {
        let Some(mut nal) = self.nal.take() else { return Ok(()) };
        // The zeros belong to the start code that follows.
        while nal.last() == Some(&0) {
            nal.pop();
        }
        let Some(kind) = nal.first().map(|b| b & 0x1f) else { return Ok(()) };
        match kind {
            1 | 5 => self.slice(&nal, kind == 5),
            7 | 8 if nal.len() >= HEAD => doubt("a parameter set of that size"),
            7 => match &self.sps {
                Some((seen, _)) if *seen == nal => Ok(()),
                Some(_) => doubt("more than one SPS"),
                None => {
                    let sps = Sps::parse(&nal)?;
                    sps.fits(self.interlaced)?;
                    self.sps = Some((nal, sps));
                    Ok(())
                }
            },
            8 => {
                let id = Bits::of(&nal).ue()?;
                match self.pps.get(&id) {
                    Some(seen) if *seen == nal => Ok(()),
                    // A seek past it would decode with the wrong one.
                    None if self.frames == 0 => {
                        self.pps.insert(id, nal);
                        Ok(())
                    }
                    _ => doubt("a PPS changes in the middle"),
                }
            }
            // Side information, the end of the access unit before, padding.
            6 | 9 | 12 => Ok(()),
            other => doubt(format!("NAL units of type {other}")),
        }
    }

    fn slice(&mut self, nal: &[u8], idr: bool) -> Result<(), Doubt> {
        let Some((_, sps)) = &self.sps else { return doubt("no SPS before the picture") };
        let mut bits = Bits::of(nal);
        let first_mb = bits.ue()?;
        let _slice_type = bits.ue()?;
        let pps = bits.ue()?;
        if !self.pps.contains_key(&pps) {
            return doubt("no PPS before the picture");
        }
        bits.u(sps.frame_num_bits)?;
        // Our own 1080i is MBAFF. Fields that are pictures of their own (PAFF)
        // were not tried in CasparCG's seek.
        if !sps.frames_only && bits.u(1)? == 1 {
            return doubt("fields coded as pictures (PAFF)");
        }
        if first_mb != 0 {
            return Ok(());
        }
        if idr != self.frames.is_multiple_of(GOP) {
            return doubt(format!("frame {} {} an IDR picture", self.frames, if idr { "is" } else { "is not" }));
        }
        self.frames += 1;
        Ok(())
    }
}

/// What a sequence parameter set says about the picture.
#[derive(Debug, Clone, PartialEq)]
struct Sps {
    profile: u32,
    level: u32,
    /// Chroma format, luma and chroma bit depth.
    format: (u32, u32, u32),
    size: (i64, i64),
    frames_only: bool,
    mbaff: bool,
    sar: Option<(u32, u32)>,
    full_range: Option<bool>,
    /// Primaries, transfer, matrix.
    colour: Option<(u32, u32, u32)>,
    /// Frames per second, as a fraction, where it says so.
    rate: Option<(u64, u64)>,
    frame_num_bits: u32,
}

impl Sps {
    fn parse(nal: &[u8]) -> Result<Self, Doubt> {
        let mut b = Bits::of(nal);
        let profile = b.u(8)?;
        b.u(8)?;
        let level = b.u(8)?;
        b.ue()?;
        let mut format = (1, 8, 8);
        // The others have more in between, or a coding of their own.
        if profile == 100 {
            format = (b.ue()?, 8 + b.ue()?, 8 + b.ue()?);
            if format.0 == 3 || b.u(1)? == 1 || b.u(1)? == 1 {
                return doubt("4:4:4, lossless or scaling lists");
            }
        } else if profile != 77 {
            return doubt(format!("H.264 profile {profile}"));
        }
        let frame_num_bits = b.ue()? + 4;
        match b.ue()? {
            0 => drop(b.ue()?),
            1 => {
                b.u(1)?;
                b.ue()?;
                b.ue()?;
                for _ in 0..b.ue()?.min(255) {
                    b.ue()?;
                }
            }
            _ => {}
        }
        b.ue()?;
        b.u(1)?;
        let (wide, high) = (i64::from(b.ue()?) + 1, i64::from(b.ue()?) + 1);
        let frames_only = b.u(1)? == 1;
        let mbaff = !frames_only && b.u(1)? == 1;
        b.u(1)?;
        let fields = if frames_only { 1 } else { 2 };
        let mut size = (wide * 16, high * 16 * fields);
        if b.u(1)? == 1 {
            let [left, right, top, bottom] = [b.ue()?, b.ue()?, b.ue()?, b.ue()?].map(i64::from);
            size.0 -= 2 * (left + right);
            size.1 -= 2 * fields * (top + bottom);
        }
        let mut sps = Self {
            profile,
            level,
            format,
            size,
            frames_only,
            mbaff,
            sar: None,
            full_range: None,
            colour: None,
            rate: None,
            frame_num_bits,
        };
        if b.u(1)? == 1 {
            if b.u(1)? == 1 {
                sps.sar = match b.u(8)? {
                    0 => None,
                    1 => Some((1, 1)),
                    255 => Some((b.u(16)?, b.u(16)?)),
                    other => Some((other, 0)),
                };
            }
            if b.u(1)? == 1 {
                b.u(1)?;
            }
            if b.u(1)? == 1 {
                b.u(3)?;
                sps.full_range = Some(b.u(1)? == 1);
                if b.u(1)? == 1 {
                    sps.colour = Some((b.u(8)?, b.u(8)?, b.u(8)?));
                }
            }
            if b.u(1)? == 1 {
                b.ue()?;
                b.ue()?;
            }
            if b.u(1)? == 1 {
                let (tick, scale) = (b.u(32)?, b.u(32)?);
                sps.rate = Some((u64::from(scale), 2 * u64::from(tick)));
            }
        }
        Ok(sps)
    }

    fn fits(&self, interlaced: bool) -> Result<(), Doubt> {
        if self.level > 42 || self.format != (1, 8, 8) || self.size != (TARGET_WIDTH, TARGET_HEIGHT) {
            return doubt(format!("H.264 level {}, format {:?}, {:?}", self.level, self.format, self.size));
        }
        if self.sar != Some((1, 1)) {
            return doubt(format!("the stream says SAR {:?}", self.sar));
        }
        if self.full_range != Some(false) || self.colour != Some((1, 1, 1)) {
            return doubt(format!("the stream says colour {:?}, full range {:?}", self.colour, self.full_range));
        }
        if self.rate.is_some_and(|(n, d)| d == 0 || n != 25 * d) {
            return doubt(format!("the stream says {:?} frames a second", self.rate));
        }
        if interlaced != self.mbaff || interlaced == self.frames_only {
            return doubt(format!("the stream says frames only: {}, MBAFF: {}", self.frames_only, self.mbaff));
        }
        Ok(())
    }
}

/// The bits of a NAL unit after its first byte, without the bytes that only
/// keep start codes out of it.
struct Bits {
    bytes: Vec<u8>,
    at: usize,
}

impl Bits {
    fn of(nal: &[u8]) -> Self {
        let mut bytes = Vec::with_capacity(nal.len());
        let mut zeros = 0;
        for &b in nal.iter().skip(1) {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            bytes.push(b);
        }
        Self { bytes, at: 0 }
    }

    fn u(&mut self, bits: u32) -> Result<u32, Doubt> {
        let mut value = 0u32;
        for _ in 0..bits {
            let byte = self.bytes.get(self.at / 8).ok_or("a header ends early")?;
            value = (value << 1) | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Ok(value)
    }

    /// Unsigned Exp-Golomb. A signed one has the same length.
    fn ue(&mut self) -> Result<u32, Doubt> {
        let mut zeros = 0;
        while self.u(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return doubt("a number that is none");
            }
        }
        Ok((1u32 << zeros) - 1 + self.u(zeros)?)
    }
}

// --- The pictures -------------------------------------------------------

/// Decodes both files whole and compares every frame, and when it is shown.
/// The source can be looked at for black and freeze on the way.
pub fn same_pictures(
    tools: &ToolPaths,
    src: &ProbeData,
    source: &Path,
    copy: &Path,
    look: bool,
    at_once: bool,
) -> Result<Option<Reader>, Doubt> {
    let (of_source, of_copy) = crate::child::side_by_side(
        at_once,
        || decode(tools, src, source, &[], look.then(crate::analysis::video_detectors)),
        |beside| {
            // By the clock of the file: beside its sound, a picture that starts
            // late is late.
            // A frame that is not flagged like the rest falls out, and the count
            // is another one: a deinterlacer goes by that flag.
            let scan = if EncodingProfile::by_id(src.profile_id()).interlaced { 1 } else { 0 };
            let copy = decode(tools, src, copy, &["-copyts"], Some(&format!("select=eq(interlace_type\\,{scan})")));
            if copy.is_err() {
                beside.stop();
            }
            copy
        },
    );
    let (copy, _) = of_copy?;
    let (source, found) = of_source.ok_or("the decode failed")??;
    if source.len() != copy.len() {
        return doubt(format!("{} frames became {}", source.len(), copy.len()));
    }
    match source.iter().zip(&copy).position(|(a, b)| a != b) {
        Some(frame) => doubt(format!("frame {frame} is another one")),
        None => Ok(found.filter(|_| look)),
    }
}

/// What each frame looks like, in the order they are shown.
fn decode(tools: &ToolPaths, src: &ProbeData, file: &Path, how: &[&str], filter: Option<&str>) -> Result<(Vec<String>, Option<Reader>), Doubt> {
    let mut command = Command::new(&tools.ffmpeg);
    // With the level in front of each line: the detectors speak at `info`.
    command.args(["-hide_banner", "-nostats", "-nostdin", "-v", "level+info"]);
    command.args(crate::child::analysis_thread_args());
    command.args(how).arg("-i").arg(file).args(["-map", "0:v:0"]);
    if let Some(filter) = filter {
        command.args(["-vf", filter]);
    }
    // Not MD5, which is slower than the decoder: 121 frames a second against
    // 387. This is 128 bits as well, and nobody forges a frame here.
    command.args(["-fps_mode", "passthrough", "-f", "framehash", "-hash", "murmur3", "pipe:1"]);
    let (status, frames, log) = run(&mut command, src, |pipe| read_frames(std::io::BufReader::new(pipe)))?;
    let log = String::from_utf8_lossy(&log);
    let mut found = Reader::default();
    for line in log.lines() {
        if !found.take(line) && ["[error]", "[fatal]", "[panic]"].iter().any(|level| line.contains(level)) {
            return doubt(line.chars().take(200).collect::<String>());
        }
    }
    if !status.success() {
        return doubt("the decoder failed");
    }
    Ok((frames.ok_or("the reader failed")??, Some(found)))
}

fn read_frames(from: impl std::io::BufRead) -> Result<Vec<String>, Doubt> {
    let mut tb = (0i64, 0i64);
    let mut frames = Vec::new();
    for line in from.lines() {
        let line = line.map_err(|e| e.to_string())?;
        if let Some(value) = line.strip_prefix("#tb 0:") {
            tb = crate::profiles::parse_ratio(&value.trim().replace('/', ":")).ok_or("no time base")?;
        }
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split(',').map(str::trim).collect();
        let (Some(Ok(pts)), Some(hash)) = (fields.get(2).map(|f| f.parse::<i64>()), fields.get(5)) else {
            return doubt("a frame without a hash");
        };
        let due = frames.len() as i128 * i128::from(FRAME_MS) * i128::from(tb.1);
        if i128::from(pts) * 1000 * i128::from(tb.0) != due {
            return doubt(format!("frame {} is shown at another time", frames.len()));
        }
        frames.push(hash.to_string());
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[derive(Default)]
    struct Writer(Vec<u8>, usize);

    impl Writer {
        fn u(&mut self, bits: u32, value: u32) -> &mut Self {
            for i in (0..bits).rev() {
                if self.1.is_multiple_of(8) {
                    self.0.push(0);
                }
                *self.0.last_mut().unwrap() |= ((value >> i & 1) as u8) << (7 - self.1 % 8);
                self.1 += 1;
            }
            self
        }
        fn ue(&mut self, value: u32) -> &mut Self {
            let bits = 32 - (value + 1).leading_zeros();
            self.u(bits - 1, 0).u(bits, value + 1)
        }
        /// With the start code, the first byte, and the bytes that keep start
        /// codes out of the rest.
        fn nal(&mut self, first: u8) -> Vec<u8> {
            self.u(1, 1);
            let mut out = vec![0, 0, 0, 1, first];
            let mut zeros = 0;
            for &b in &self.0 {
                if zeros == 2 && b <= 3 {
                    out.push(3);
                    zeros = 0;
                }
                zeros = if b == 0 { zeros + 1 } else { 0 };
                out.push(b);
            }
            out
        }
    }

    /// An SPS as x264 writes ours, with one thing changed.
    fn sps(is: &Sps) -> Vec<u8> {
        let mut w = Writer::default();
        w.u(8, is.profile).u(8, 0).u(8, is.level).ue(0);
        if is.profile == 100 {
            w.ue(is.format.0).ue(is.format.1 - 8).ue(is.format.2 - 8).u(2, 0);
        }
        w.ue(is.frame_num_bits - 4).ue(0).ue(2).ue(4).u(1, 0);
        let fields = if is.frames_only { 1 } else { 2 };
        let high = (is.size.1 as u32).div_ceil(16 * fields);
        w.ue(is.size.0 as u32 / 16 - 1).ue(high - 1).u(1, is.frames_only.into());
        if !is.frames_only {
            w.u(1, is.mbaff.into());
        }
        w.u(1, 1).u(1, 1).ue(0).ue(0).ue(0).ue((high * 16 * fields - is.size.1 as u32) / (2 * fields));
        w.u(1, 1);
        match is.sar {
            None => w.u(1, 0),
            Some((1, 1)) => w.u(1, 1).u(8, 1),
            Some((n, d)) => w.u(1, 1).u(8, 255).u(16, n).u(16, d),
        };
        w.u(1, 0);
        match is.full_range {
            None => w.u(1, 0),
            Some(full) => {
                w.u(1, 1).u(3, 5).u(1, full.into());
                match is.colour {
                    None => w.u(1, 0),
                    Some((p, t, m)) => w.u(1, 1).u(8, p).u(8, t).u(8, m),
                }
            }
        };
        w.u(1, 0);
        match is.rate {
            None => w.u(1, 0),
            Some((n, d)) => w.u(1, 1).u(32, d as u32).u(32, 2 * n as u32).u(1, 1),
        };
        w.nal(0x67)
    }

    fn ours() -> Sps {
        Sps {
            profile: 100,
            level: 42,
            format: (1, 8, 8),
            size: (1920, 1080),
            frames_only: true,
            mbaff: false,
            sar: Some((1, 1)),
            full_range: Some(false),
            colour: Some((1, 1, 1)),
            rate: Some((25, 1)),
            frame_num_bits: 4,
        }
    }
    fn pps(id: u32, more: u32) -> Vec<u8> {
        Writer::default().ue(id).ue(0).u(8, more).nal(0x68)
    }
    fn slice(sps: &Sps, idr: bool, first_mb: u32, field: bool) -> Vec<u8> {
        let mut w = Writer::default();
        w.ue(first_mb).ue(7).ue(0).u(sps.frame_num_bits, 0);
        if !sps.frames_only {
            w.u(1, field.into());
        }
        w.u(32, 0).u(32, 0x0000_0102).nal(if idr { 0x65 } else { 0x41 })
    }
    /// `frames` frames of two slices, with an IDR picture every `gop`.
    fn stream(with: &Sps, frames: usize, gop: usize) -> Vec<u8> {
        let mut out = [sps(with), pps(0, 1)].concat();
        for n in 0..frames {
            out.extend(slice(with, n % gop == 0, 0, false));
            out.extend(slice(with, n % gop == 0, 4080, false));
        }
        out
    }
    fn read(stream: &[u8], interlaced: bool) -> Result<u64, Doubt> {
        let whole = read_stream(stream, interlaced);
        // The same wherever the pipe cuts it.
        let mut cut = Stream::new(interlaced);
        let in_bits = stream.chunks(3).try_for_each(|c| cut.feed(c)).and_then(|()| cut.end());
        assert_eq!(whole, in_bits);
        whole
    }

    #[test]
    fn the_stream_has_to_say_it_itself() {
        type Change = fn(&mut Sps);
        assert_eq!(read(&stream(&ours(), 120, 50), false), Ok(120));
        let fine: [Change; 3] = [|s| s.level = 40, |s| s.profile = 77, |s| s.rate = None];
        for change in fine {
            let mut with = ours();
            change(&mut with);
            assert_eq!(read(&stream(&with, 60, 50), false), Ok(60), "{with:?}");
        }
        let doubts: [Change; 17] = [
            |s| s.profile = 110,
            |s| s.profile = 66,
            |s| s.level = 50,
            |s| s.format = (2, 8, 8),
            |s| s.format = (1, 10, 10),
            |s| s.size = (1920, 1072),
            |s| s.size = (1280, 720),
            |s| s.sar = None,
            |s| s.sar = Some((4, 3)),
            |s| s.full_range = None,
            |s| s.full_range = Some(true),
            |s| s.colour = None,
            |s| s.colour = Some((1, 1, 6)),
            |s| s.colour = Some((9, 16, 9)),
            |s| s.rate = Some((50, 1)),
            |s| s.rate = Some((30_000, 1001)),
            |s| s.frames_only = false,
        ];
        for change in doubts {
            let mut with = ours();
            change(&mut with);
            assert!(read(&stream(&with, 60, 50), false).is_err(), "{with:?}");
        }
    }

    #[test]
    fn interlaced_only_the_way_we_make_it() {
        let mbaff = Sps { frames_only: false, mbaff: true, ..ours() };
        assert_eq!(read(&stream(&mbaff, 60, 50), true), Ok(60));
        assert!(read(&stream(&mbaff, 60, 50), false).is_err(), "it was seen as progressive");
        assert!(read(&stream(&ours(), 60, 50), true).is_err());
        assert!(read(&stream(&Sps { mbaff: false, ..mbaff.clone() }, 60, 50), true).is_err());
        // One picture of fields among the frames.
        let mut paff = stream(&mbaff, 60, 50);
        paff.extend(slice(&mbaff, false, 0, true));
        assert!(read(&paff, true).unwrap_err().contains("PAFF"));
    }

    #[test]
    fn a_gop_is_two_seconds_and_begins_with_an_idr_picture() {
        for gop in [25, 49, 51, 100, usize::MAX] {
            assert!(read(&stream(&ours(), 120, gop), false).is_err(), "{gop}");
        }
        let start = stream(&ours(), 0, 50);
        // A recovery point is no IDR picture, whatever the container calls it.
        assert!(read(&[start.clone(), slice(&ours(), false, 0, false)].concat(), false).is_err());
        assert!(read(&slice(&ours(), true, 0, false), false).is_err(), "no parameter sets");

        let whole = stream(&ours(), 60, 50);
        let same_again = [whole.clone(), sps(&ours()), pps(0, 1)].concat();
        assert_eq!(read(&same_again, false), Ok(60));
        let others = [sps(&Sps { level: 41, ..ours() }), pps(0, 2), pps(1, 1), vec![0, 0, 1, 20, 1], vec![0, 0, 1, 2, 1]];
        for other in others {
            assert!(read(&[whole.clone(), other].concat(), false).is_err());
        }
    }

    fn packets(frames: i64, change: impl Fn(i64, &mut i64, &mut i64)) -> String {
        let mut out = "#software: x\n#tb 0: 1/12800\n#media_type 0: video\n".to_string();
        for n in 0..frames {
            let (mut pts, mut size) = (n * 512, 50_000);
            change(n, &mut pts, &mut size);
            out += &format!("0, {:10}, {pts:10}, {:8}, {size:8}, 0x480a7e29{}\n", n * 512 - 1024, 512, if n % 50 == 0 { "" } else { ", F=0x0" });
        }
        out
    }

    #[test]
    fn every_frame_in_its_place_and_no_more_bits_than_allowed() {
        let ok = |log: &str| timing(log, 120, 20_000_000, 30_000_000);
        assert_eq!(ok(&packets(120, |_, _, _| {})), Ok(()));
        // B-frames are stored after the one that they need.
        let b_frames = |n: i64, pts: &mut i64, _: &mut i64| match n % 50 {
            1 => *pts += 512,
            2 => *pts -= 512,
            _ => {}
        };
        assert_eq!(ok(&packets(120, b_frames)), Ok(()));
        // A leading picture of an open GOP.
        let open = |n: i64, pts: &mut i64, _: &mut i64| match n {
            50 => *pts += 512,
            51 => *pts -= 512,
            _ => {}
        };
        assert!(ok(&packets(120, open)).unwrap_err().contains("GOP 1"));
        assert!(ok(&packets(120, |_, pts, _| *pts += 512)).is_err(), "it starts late");
        assert!(ok(&packets(120, |_, pts, _| *pts -= 25 * 512)).is_err(), "an edit list hides some");
        assert!(ok(&packets(120, |n, pts, _| *pts += i64::from(n > 70) * 512)).is_err(), "a gap");
        assert!(ok(&packets(120, |n, pts, _| *pts += i64::from(n == 70))).is_err(), "not on its 40 ms");
        // A recovery point is a keyframe to a player too, and no IDR picture.
        let with = |from: &str, to: &str| ok(&packets(120, |_, _, _| {}).replace(from, to));
        let row = |n: i64, flags: &str| format!("{:8}, {:8}, 0x480a7e29{flags}\n", 512, 50_000 + n);
        let marked = |n: i64, flags: &str| {
            let log = packets(120, |at, _, size| *size += if at == n { n } else { 0 });
            let usual = if n % 50 == 0 { "" } else { ", F=0x0" };
            assert!(log.contains(&row(n, usual)));
            ok(&log.replace(&row(n, usual), &row(n, flags)))
        };
        assert_eq!(marked(110, ", F=0x10"), Ok(()), "no other frame needs it");
        assert!(marked(110, "").unwrap_err().contains("frame 110"));
        assert!(marked(110, ", F=0x2").is_err(), "damaged");
        assert!(marked(100, ", F=0x0").is_err());
        assert!(marked(100, ", F=0x5").is_err(), "not shown");
        assert!(with("F=0x0", "F=0xzz").is_err());
        assert!(ok(&packets(119, |_, _, _| {})).is_err());
        assert!(ok("").is_err());
        assert!(ok(&(packets(120, |_, _, _| {}) + "[h264 @ 0x1] missing picture in access unit\n")).is_err());

        // 100 kB a frame are 20 Mbit/s, and 120 of them may be 30 Mbit more.
        assert_eq!(ok(&packets(120, |_, _, size| *size = 100_000)), Ok(()));
        assert!(ok(&packets(120, |_, _, size| *size = 131_300)).unwrap_err().contains("bit/s"));
        // One GOP takes 2 s at the most and the buffer: 70 Mbit.
        let peak = |bits: i64| packets(120, move |n, _, size| *size = if n == 60 { bits / 8 } else { 0 });
        let gently = |log: &str| timing(log, 120, 20_000_000, 30_000_000);
        assert_eq!(gently(&peak(70_000_000)), Ok(()));
        assert!(gently(&peak(70_000_800)).unwrap_err().contains("peaks at 2 s"));
    }

    #[test]
    fn frames_count_where_they_are_shown() {
        let log = |third: &str| format!("#tb 0: 1/25\n0, 0, 0, 1, 9, aa\n0, 1, 1, 1, 9, bb\n0, 2, {third}, 1, 9, cc\n");
        assert_eq!(read_frames(log("2").as_bytes()).unwrap(), ["aa", "bb", "cc"]);
        assert!(read_frames(log("3").as_bytes()).is_err());
        assert!(read_frames("#tb 0: 1/25\n0, 0, 0, 1\n".as_bytes()).is_err());
    }

    #[test]
    fn the_probe_turns_most_files_away() {
        let a = EncodingProfile::by_id(crate::profiles::ProfileId::ProfileA);
        let b = EncodingProfile::by_id(crate::profiles::ProfileId::ProfileB);
        let counts = |tff, progressive| Some(crate::probe::IdetCounts { tff, progressive, ..Default::default() });
        let good = ProbeData { avg_fps_num: 25, avg_fps_den: 1, idet: counts(0, 250), ..ProbeData::conforming_mezzanine_for_tests() };
        assert_eq!(from_the_probe(&good, a), Ok(()));
        let inter = ProbeData { field_order: "tt".into(), idet: counts(250, 0), ..good.clone() };
        assert_eq!(inter.profile_id(), crate::profiles::ProfileId::ProfileB);
        assert_eq!(from_the_probe(&inter, b), Ok(()));

        type Change = fn(&mut ProbeData);
        let doubts: [Change; 15] = [
            |p| p.video_codec = "hevc".into(),
            |p| p.width = 1440,
            |p| p.sample_aspect_ratio = "4:3".into(),
            |p| p.sample_aspect_ratio = String::new(),
            |p| p.pix_fmt = "yuv422p".into(),
            |p| p.color_space = String::new(),
            |p| p.color_transfer = "smpte2084".into(),
            |p| p.color_primaries = "bt470bg".into(),
            |p| p.color_range = "pc".into(),
            |p| (p.fps_num, p.avg_fps_num) = (50, 50),
            |p| (p.avg_fps_num, p.avg_fps_den) = (2499, 100),
            |p| (p.avg_fps_num, p.avg_fps_den) = (0, 0),
            |p| p.idet = None,
            |p| p.idet = Some(crate::probe::IdetCounts { undetermined: 250, ..Default::default() }),
            |p| p.field_order = "tt".into(),
        ];
        for (n, change) in doubts.into_iter().enumerate() {
            let mut with = good.clone();
            change(&mut with);
            assert!(from_the_probe(&with, EncodingProfile::by_id(with.profile_id())).is_err(), "{n}");
        }
        let mut bff = inter.clone();
        bff.field_order = "bb".into();
        bff.idet = Some(crate::probe::IdetCounts { bff: 250, ..Default::default() });
        assert!(from_the_probe(&bff, b).is_err());
    }

    // --- With the real FFmpeg -------------------------------------------

    fn ffmpeg(tools: &ToolPaths, args: &str) {
        let args = args.split_whitespace();
        let out = Command::new(&tools.ffmpeg).args(["-v", "error", "-y"]).args(args.clone()).output().unwrap();
        assert!(out.status.success(), "{:?}: {}", args.collect::<Vec<_>>(), String::from_utf8_lossy(&out.stderr));
    }

    /// Frames and length of the picture, packets and length of the sound.
    fn lengths(tools: &ToolPaths, file: &Path) -> Vec<String> {
        let out = Command::new(&tools.ffprobe)
            .args(["-v", "error", "-count_packets", "-show_entries", "stream=codec_type,nb_read_packets,duration,start_time", "-of", "csv=p=0"])
            .arg(file)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().to_string()).collect()
    }

    struct Tried {
        kept: Result<(), Doubt>,
        /// Of the copy and of the normal encode, where it was kept.
        lengths: Option<[Vec<String>; 2]>,
        copy: PathBuf,
        src: ProbeData,
    }

    fn try_it(tools: &ToolPaths, config: &AppConfig, input: &Path) -> Tried {
        let mut src = crate::probe::probe_media(tools, input).unwrap();
        src.idet = crate::probe::detect_scan(tools, input, src.duration_secs);
        let profile = EncodingProfile::by_id(src.profile_id());
        let kept = check(tools, config, input, &src, profile);
        let copy = PathBuf::from(format!("{}.copy.mp4", input.display()));
        let mut both = None;
        if kept.is_ok() {
            let make = |keep: bool, to: &Path| {
                let with = ProbeData { keep_video: keep, ..src.clone() };
                let policy = config.effective_audio_policy();
                let args = profile
                    .build_ffmpeg_args_with_audio(config, &input.to_string_lossy(), &to.to_string_lossy(), &with, &policy, None)
                    .unwrap();
                let out = Command::new(&tools.ffmpeg).args(args).output().unwrap();
                assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
                lengths(tools, to)
            };
            both = Some([make(true, &copy), make(false, &PathBuf::from(format!("{}.normal.mp4", input.display())))]);
        }
        Tried { kept, lengths: both, copy, src }
    }

    #[test]
    #[ignore = "needs FFmpeg: set PLAYOUT_TEST_FFMPEG to its folder and pass --include-ignored"]
    fn real_files_are_copied_only_when_they_are_ours() {
        let bin = PathBuf::from(std::env::var_os("PLAYOUT_TEST_FFMPEG").expect("the folder of FFmpeg"));
        let exe = |name: &str| bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let tools = ToolPaths { ffmpeg: exe("ffmpeg"), ffprobe: exe("ffprobe") };
        let dir = std::env::temp_dir().join(format!("conform-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let at = |name: &str| dir.join(name).to_string_lossy().into_owned();

        let tags = "setsar=1,format=yuv420p,setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709";
        let picture = |rate: u32| format!("-f lavfi -i testsrc2=s=1920x1080:r={rate}:d=8 -f lavfi -i sine=d=8:r=48000");
        let x264 = "-c:v libx264 -preset ultrafast -bf 2 -crf 26 -profile:v high -level 4.2 -g 50 -keyint_min 50 -sc_threshold 0";
        let made = [
            ("good", 25, tags.to_string(), "open-gop=0"),
            ("open", 25, tags.to_string(), "open-gop=1:b-pyramid=0"),
            ("inter", 50, format!("interlace=scan=tff:lowpass=complex,{tags}"), "open-gop=0:interlaced=1:tff=1:pic-struct=1"),
            ("bare", 25, "setsar=1,format=yuv420p".to_string(), "open-gop=0"),
            ("cuts", 25, tags.to_string(), "open-gop=0:keyint=25:min-keyint=25"),
            // A cut at frame 127: a recovery point, after the last IDR picture.
            ("point", 25, format!("negate=enable='gte(n\\,127)',trim=end_frame=149,{tags}"), "open-gop=1:keyint=250:min-keyint=5:scenecut=40"),
        ];
        std::thread::scope(|s| {
            for (name, rate, filter, params) in &made {
                let fields = if *name == "inter" { "-flags +ilme+ildct -field_order tt" } else { "" };
                let forced = if *name == "point" { "-preset veryfast -sc_threshold 40 -force_key_frames expr:eq(mod(n,50),0) -forced-idr 1" } else { "" };
                let args = format!("{} -vf {filter} {x264} -x264-params {params} {fields} {forced} -c:a aac {}.mp4", picture(*rate), at(name));
                let tools = &tools;
                s.spawn(move || ffmpeg(tools, &args));
            }
        });
        let good = at("good.mp4");
        let quick = [
            // The run-in of the AAC becomes sound of its own there, 21 ms before
            // the picture.
            format!("-i {good} -c copy {}", at("early.ts")),
            format!("-i {good} -map 0:v -c copy {}", at("good.ts")),
            format!("-i {good} -c copy -output_ts_offset 5 {}", at("later.mkv")),
            format!("-i {good} -map 0:v -c copy {}", at("silent.mp4")),
            format!("-i {good} -t 5 -i {good} -map 0:v -map 1:a -c copy {}", at("short.mp4")),
            format!("-i {good} -f lavfi -i sine=d=11:r=48000 -map 0:v -map 1:a -c:v copy -c:a aac {}", at("long.mp4")),
            format!("-ss 1 -i {good} -c copy {}", at("edit.mp4")),
            format!("-i {good} -c copy -bsf:v setts=pts=PTS+gte(N\\,70)*512:dts=DTS+gte(N\\,70)*512 {}", at("gap.mp4")),
            format!("-i {good} -i {good} -itsoffset 0.5 -i {good} -map 2:v -map 1:a -c copy {}", at("late.mp4")),
            format!("-display_rotation 180 -i {good} -c copy {}", at("rotated.mp4")),
            format!("-i {good} -c copy -bsf:v h264_metadata=video_full_range_flag=1 {}", at("range.mp4")),
            format!("-i {good} -c copy -bsf:v h264_metadata=matrix_coefficients=6 {}", at("matrix.mp4")),
            format!("-i {good} -c copy -bsf:v noise=amount=100000:drop=eq(n\\,120) {}", at("lost.mp4")),
        ];
        std::thread::scope(|s| quick.iter().for_each(|args| drop(s.spawn(|| ffmpeg(&tools, args)))));

        let mut config = AppConfig::default();
        config.encoding.preset = "ultrafast".into();
        let files = [
            ("good.mp4", true), ("good.ts", true), ("early.ts", false), ("later.mkv", true), ("silent.mp4", true), ("short.mp4", true),
            ("long.mp4", true), ("inter.mp4", true), ("open.mp4", false), ("bare.mp4", false), ("cuts.mp4", false), ("point.mp4", false),
            ("edit.mp4", false), ("gap.mp4", false), ("late.mp4", false), ("rotated.mp4", false), ("range.mp4", false),
            ("matrix.mp4", false), ("lost.mp4", false),
        ];
        let mut tried = HashMap::new();
        for some in files.chunks(4) {
            std::thread::scope(|s| {
                let each: Vec<_> = some
                    .iter()
                    .map(|(name, wanted)| (name, wanted, s.spawn({ let (tools, config, file) = (&tools, &config, dir.join(name)); move || try_it(tools, config, &file) })))
                    .collect();
                for (name, wanted, it) in each {
                    let it = it.join().unwrap();
                    println!("{name}: {:?} {:?}", it.kept, it.lengths);
                    assert_eq!(it.kept.is_ok(), *wanted, "{name}: {:?}", it.kept);
                    // Exactly as long as the normal encode, picture and sound.
                    if let Some([copy, normal]) = &it.lengths {
                        if it.src.audio_codec == "none" {
                            // `-shortest` ends the silence of the encode some
                            // packets late, how many depends on the threads.
                            // Ours has to end with the picture all the same.
                            assert_eq!((&copy[0], copy[1].as_str()), (&normal[0], "audio,0.000000,8.000000,376"));
                            let late = normal[1].split(',').nth(2).unwrap().parse::<f64>().unwrap() - 8.0;
                            assert!((0.0..0.5).contains(&late), "{normal:?}");
                        } else {
                            assert_eq!(copy, normal, "{name}");
                        }
                        same_pictures(&tools, &it.src, &dir.join(name), &it.copy, false, true).unwrap();
                        let made = crate::probe::probe_media(&tools, &it.copy).unwrap();
                        assert_eq!(made.field_order, if *name == "inter.mp4" { "tt" } else { "progressive" });
                    }
                    tried.insert(*name, it);
                }
            });
        }

        // The peak counts and not only the average.
        let it = &tried["good.mp4"];
        let mut tight = config.clone();
        tight.profile_a.bufsize = "1k".into();
        tight.profile_a.maxrate = "1500k".into();
        let profile = EncodingProfile::by_id(it.src.profile_id());
        println!("{:?}", check(&tools, &tight, &dir.join("good.mp4"), &it.src, profile).unwrap_err());

        // Another film, one that is shorter, and one whose decoder complains.
        ffmpeg(&tools, &format!("-i {} -vf hflip {x264} -an {}", good, at("other.mp4")));
        ffmpeg(&tools, &format!("-i {good} -t 7 -c copy {}", at("less.mp4")));
        for other in ["other.mp4", "less.mp4", "lost.mp4"] {
            let r = same_pictures(&tools, &it.src, &dir.join("good.mp4"), &dir.join(other), false, true);
            println!("{other}: {:?}", r.as_ref().map(|_| ()));
            assert!(r.is_err(), "{other}");
        }

        // The same pictures, and the second half says it is progressive.
        let inter = dir.join("inter.mp4.copy.mp4");
        let mut bytes = std::fs::read(&inter).unwrap();
        let half = bytes.len() / 2;
        let mut changed = 0;
        for at in half..bytes.len() - 4 {
            // An SEI with the picture timing alone, one byte: pic_struct 3.
            if bytes[at..at + 3] == [6, 1, 1] && bytes[at + 3] >> 4 == 3 && bytes[at + 4] == 0x80 {
                bytes[at + 3] &= 0x0f;
                changed += 1;
            }
        }
        assert!(changed > 50, "{changed}");
        std::fs::write(at("mixed.mp4"), bytes).unwrap();
        let mixed = same_pictures(&tools, &tried["inter.mp4"].src, &inter, &dir.join("mixed.mp4"), false, true);
        println!("mixed: {:?}", mixed.as_ref().map(|_| ()));
        assert!(mixed.is_err());

        // The detectors see the source where nothing is encoded.
        let black = at("black.mp4");
        ffmpeg(&tools, &format!("-i {good} -vf drawbox=c=black:t=fill:enable='lt(t\\,2)' {x264} -c:a copy {black}"));
        let seen = same_pictures(&tools, &it.src, Path::new(&black), Path::new(&black), true, true).unwrap().unwrap();
        assert_eq!(seen.finish(8_000).black, [[0, 2_000]]);

        // Cancelled, it ends at once and says no.
        let _scope = crate::child::interrupt_scope(std::sync::Arc::new(|| true));
        let started = std::time::Instant::now();
        assert!(check(&tools, &config, &dir.join("good.mp4"), &it.src, profile).is_err());
        assert!(same_pictures(&tools, &it.src, &dir.join("good.mp4"), &it.copy, false, true).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
