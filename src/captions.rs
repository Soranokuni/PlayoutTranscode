//! Subtitles and captions of a source. The finished file is a picture and its
//! sound, and CasparCG shows nothing else: what gets lost on the way there is
//! said in the QC report, with its kind and language.

use crate::bootstrap::ToolPaths;
use crate::identity::ValidationFinding;
use crate::probe::ProbeData;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
#[cfg(target_os = "windows")]
const NO_WINDOW_BELOW_NORMAL: u32 = 0x0800_0000 | 0x0000_4000;

const PATIENCE: Duration = Duration::from_secs(120);

/// The name an operator knows a subtitle stream by.
pub fn kind(codec: &str) -> String {
    match codec {
        "dvb_teletext" => "Teletext",
        "dvb_subtitle" => "DVB",
        "dvd_subtitle" => "DVD",
        "hdmv_pgs_subtitle" => "Blu-ray PGS",
        "eia_608" => "CEA-608",
        "subrip" | "srt" => "SRT",
        "ass" | "ssa" => "ASS",
        "mov_text" => "MP4 text",
        "webvtt" => "WebVTT",
        "stl" => "EBU STL",
        "ttml" => "TTML",
        "" => "?",
        other => other,
    }
    .to_string()
}

/// What of `input` is not in `output`, or no longer whole.
pub fn findings(tools: &ToolPaths, src: &ProbeData, input: &Path, output: &Path) -> Vec<ValidationFinding> {
    let mut out = Vec::new();
    let mut lost = src.subtitles.clone();
    let mut unread = false;
    for stream in &src.anc_streams {
        match anc_captions(tools, src, input, *stream) {
            Some(kinds) if !kinds.is_empty() => lost.extend(kinds),
            _ => unread = true,
        }
    }
    lost.sort();
    lost.dedup();
    if !lost.is_empty() {
        out.push(ValidationFinding::warning(
            "subtitles_dropped",
            "The source has subtitles that are not in the finished file",
            Some(lost.join(", ")),
            None,
        ));
    }
    if unread {
        out.push(ValidationFinding::info(
            "ancillary_dropped",
            "The ancillary data of the source (SMPTE 436M) is not in the finished file; no subtitles were found in the parts looked at",
        ));
    }
    if let Some((of_source, frames)) = in_the_picture(tools, input, src.duration_secs).filter(|(with, _)| *with > 0) {
        let made = in_the_picture(tools, output, src.duration_secs);
        // Each frame carries a piece of the text: they are whole only where every
        // frame of the source became one of the finished file.
        // Both rates: a raw MPEG-2 stream of 29.97 says 25 on average.
        let whole = [src.fps(), src.frame_rate()].iter().all(|rate| (rate - 25.0).abs() < 0.001)
            && made.is_some_and(|(with, all)| with > 0 && with * frames >= of_source * all);
        let measured = Some("CEA-608/708".to_string());
        out.push(if whole {
            ValidationFinding { measured, ..ValidationFinding::info("captions_kept", "The captions inside the picture are in the finished file") }
        } else {
            ValidationFinding::warning(
                "captions_broken",
                "The captions inside the picture are not whole in the finished file",
                measured,
                None,
            )
        });
    }
    out
}

/// Where to look: the start and the middle, `secs` each.
fn windows(duration_secs: f64, secs: f64) -> Vec<f64> {
    if duration_secs > 4.0 * secs { vec![0.0, (duration_secs / 2.0).floor()] } else { vec![0.0] }
}

/// Frames with CEA-608/708 inside, and frames looked at. An encoder puts some,
/// if only empty ones, into every frame of a programme that has any.
fn in_the_picture(tools: &ToolPaths, file: &Path, duration_secs: f64) -> Option<(usize, usize)> {
    let at: Vec<String> = windows(duration_secs, 2.0).iter().map(|from| format!("{from}%+2")).collect();
    let mut command = Command::new(&tools.ffprobe);
    command.args(["-v", "error", "-select_streams", "v:0", "-read_intervals", &at.join(",")]);
    command.args(["-show_entries", "frame=media_type:frame_side_data=side_data_type", "-of", "compact"]).arg(file);
    let text = String::from_utf8_lossy(&read(&mut command)?).into_owned();
    let frames: Vec<&str> = text.lines().filter(|l| l.starts_with("frame|")).collect();
    Some((frames.iter().filter(|l| l.contains("Closed Captions")).count(), frames.len()))
}

/// The captions in a stream of ancillary data. `None` where it does not read.
fn anc_captions(tools: &ToolPaths, src: &ProbeData, input: &Path, stream: usize) -> Option<Vec<String>> {
    let mut kinds = Vec::new();
    for from in windows(src.duration_secs, 20.0) {
        let mut command = Command::new(&tools.ffmpeg);
        command.args(["-hide_banner", "-nostats", "-nostdin", "-v", "error", "-ss", &from.to_string(), "-t", "20", "-i"]).arg(input);
        command.args(["-map", &format!("0:{stream}"), "-c", "copy", "-f", "data", "pipe:1"]);
        kinds.extend(anc_kinds(&read(&mut command)?)?);
    }
    Some(kinds)
}

/// Which captions are in SMPTE 436M packets, one after another as FFmpeg writes
/// them: a count, and that many lines with a header of 14 bytes.
fn anc_kinds(data: &[u8]) -> Option<Vec<String>> {
    let number = |at: usize, bytes: usize| Some(data.get(at..at + bytes)?.iter().fold(0usize, |n, b| n << 8 | usize::from(*b)));
    let mut kinds = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let lines = number(at, 2)?;
        at += 2;
        for _ in 0..lines {
            let (coding, size) = (number(at + 3, 1)?, number(at + 6, 4)?.checked_mul(number(at + 10, 4)?)?);
            at += 14;
            let packet = data.get(at..at.checked_add(size)?)?;
            at += size;
            // Samples of 8 bits. Those of 10 are packed, and rare.
            if !(4..=6).contains(&coding) {
                return None;
            }
            let kind = match packet {
                [0x61, 0x01, ..] => "CEA-708",
                [0x61, 0x02, ..] => "CEA-608",
                [0x43, 0x02 | 0x03, ..] => "Teletext OP-47",
                _ => continue,
            };
            if !kinds.iter().any(|k| k == kind) {
                kinds.push(kind.to_string());
            }
        }
    }
    Some(kinds)
}

fn read(command: &mut Command) -> Option<Vec<u8>> {
    #[cfg(target_os = "windows")]
    command.creation_flags(NO_WINDOW_BELOW_NORMAL);
    let out = crate::child::output_with_timeout(command, PATIENCE);
    match out {
        Ok(out) if out.status.success() => Some(out.stdout),
        Ok(out) => {
            tracing::warn!("Looking for captions failed: {}", String::from_utf8_lossy(&out.stderr).chars().take(200).collect::<String>());
            None
        }
        Err(e) => {
            tracing::warn!("Looking for captions failed: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Severity;

    /// One SMPTE 436M packet of the lines in `with`: coding, then the samples.
    fn anc(with: &[(u8, &[u8])]) -> Vec<u8> {
        let mut out = (with.len() as u16).to_be_bytes().to_vec();
        for (coding, samples) in with {
            let size = samples.len() as u32;
            out.extend([0, 11, 1, *coding, 0, size as u8]);
            out.extend([size.to_be_bytes(), 1u32.to_be_bytes()].concat());
            out.extend(*samples);
        }
        out
    }

    #[test]
    fn ancillary_data_is_captions_only_where_it_says_so() {
        let camera: &[u8] = &[0x43, 0x05, 0x21, 0x02];
        assert_eq!(anc_kinds(&anc(&[(4, camera)])), Some(vec![]));
        assert_eq!(anc_kinds(&[]), Some(vec![]));
        let op47: &[u8] = &[0x43, 0x02, 0x01, 0x51];
        let packets = [anc(&[(4, camera), (4, op47)]), anc(&[]), anc(&[(4, op47), (5, &[0x61, 0x01, 0, 0])]), anc(&[(4, &[0x61, 0x02])])];
        assert_eq!(anc_kinds(&packets.concat()).unwrap(), ["Teletext OP-47", "CEA-708", "CEA-608"]);
        // Not read, and not said to be none.
        assert_eq!(anc_kinds(&anc(&[(7, op47)])), None);
        assert_eq!(anc_kinds(&anc(&[(4, op47)])[..16]), None, "cut short");
        assert_eq!(anc_kinds(&[0, 1, 0, 11, 1, 4, 0, 1, 255, 255, 255, 255, 255, 255, 255, 255]), None);
    }

    #[test]
    fn a_look_at_the_start_and_the_middle() {
        assert_eq!(windows(7.0, 2.0), [0.0]);
        assert_eq!(windows(3601.0, 2.0), [0.0, 1800.0]);
        assert_eq!(windows(f64::NAN, 2.0), [0.0]);
    }

    #[test]
    #[ignore = "needs FFmpeg and the sample files: set PLAYOUT_TEST_FFMPEG and PLAYOUT_TEST_FATE to their folders and pass --include-ignored"]
    fn real_files_say_what_they_lose() {
        let folder = |name: &str| std::path::PathBuf::from(std::env::var_os(name).expect(name));
        let exe = |name: &str| folder("PLAYOUT_TEST_FFMPEG").join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let tools = ToolPaths { ffmpeg: exe("ffmpeg"), ffprobe: exe("ffprobe") };
        let fate = folder("PLAYOUT_TEST_FATE");
        let dir = std::env::temp_dir().join(format!("captions-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let make = |args: &[&str], to: &str| {
            let to = dir.join(to);
            let out = Command::new(&tools.ffmpeg).args(["-v", "error", "-y"]).args(args).arg(&to).output().unwrap();
            assert!(out.status.success(), "{to:?}: {}", String::from_utf8_lossy(&out.stderr));
            to
        };
        let rollup = fate.join("Closedcaption_rollup.m2v");
        let rollup = rollup.to_str().unwrap();
        // The same pictures at our rate, and a film with subtitles beside it.
        let at_25 = make(&["-r", "25", "-i", rollup, "-c:v", "libx264", "-preset", "ultrafast"], "at25.mp4");
        std::fs::write(dir.join("a.srt"), "1\n00:00:00,500 --> 00:00:01,500\nKalimera\n").unwrap();
        let srt = dir.join("a.srt");
        let film = "testsrc2=s=1280x720:r=25:d=3";
        let beside = make(
            &["-f", "lavfi", "-i", film, "-i", srt.to_str().unwrap(), "-i", srt.to_str().unwrap(), "-map", "0", "-map", "1", "-map", "2",
              "-metadata:s:s:0", "language=ell", "-c:v", "libx264", "-preset", "ultrafast", "-c:s:0", "srt", "-c:s:1", "ass"],
            "beside.mkv",
        );
        let in_mp4 = make(
            &["-f", "lavfi", "-i", film, "-i", srt.to_str().unwrap(), "-map", "0", "-map", "1", "-c:v", "libx264", "-preset", "ultrafast",
              "-c:s", "mov_text", "-metadata:s:s:0", "language=eng"],
            "text.mp4",
        );
        let sony = fate.join("SonyXAVC_LongGOP_green_pixelation_early_Frames.MXF");
        let plain = make(&["-f", "lavfi", "-i", film, "-c:v", "libx264", "-preset", "ultrafast"], "plain.mp4");

        type Wanted<'a> = &'a [(&'a str, Severity, Option<&'a str>)];
        let all: [(&Path, Wanted); 6] = [
            (Path::new(rollup), &[("captions_broken", Severity::Warning, Some("CEA-608/708"))]),
            (&at_25, &[("captions_kept", Severity::Info, Some("CEA-608/708"))]),
            (&beside, &[("subtitles_dropped", Severity::Warning, Some("ASS, SRT (ell)"))]),
            (&in_mp4, &[("subtitles_dropped", Severity::Warning, Some("MP4 text (eng)"))]),
            (&sony, &[("ancillary_dropped", Severity::Info, None)]),
            (&plain, &[]),
        ];
        for (input, wanted) in all {
            let mut src = crate::probe::probe_media(&tools, input).unwrap();
            src.idet = crate::probe::detect_scan(&tools, input, src.duration_secs);
            let mut config = crate::config::AppConfig::default();
            config.encoding.preset = "ultrafast".into();
            let output = dir.join("out.mp4");
            let args = crate::profiles::EncodingProfile::by_id(src.profile_id())
                .build_ffmpeg_args_with_audio(
                    &config, &input.to_string_lossy(), &output.to_string_lossy(), &src, &config.effective_audio_policy(), None,
                )
                .unwrap();
            assert!(Command::new(&tools.ffmpeg).args(args).output().unwrap().status.success());
            let found = findings(&tools, &src, input, &output);
            println!("{input:?}: {found:?}");
            let found: Vec<_> = found.iter().map(|f| (f.code.as_str(), f.severity, f.measured.as_deref())).collect();
            assert_eq!(found, wanted, "{input:?}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
