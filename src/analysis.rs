//! Black, silence and freeze in the programme (`analysis` on the asset).
//!
//! No pass of its own. The three detectors sit at the end of the encode's own
//! filter chains, look at every frame on its way to the encoder and change
//! nothing, so they see exactly what goes on air and cost no second decode.
//! Off unless `[performance] analysis` asks for it, and then not in the
//! arguments at all. A help for the operator, never a reason to refuse a file.

use serde::{Deserialize, Serialize};

const VIDEO: &str = ",blackdetect=d=0.5:pix_th=0.10,freezedetect=n=-60dB:d=2";
const AUDIO: &str = ",silencedetect=n=-60dB:d=1";

/// More than this of one kind says nothing useful, and has to be stored and sent.
const MAX_SPANS: usize = 500;

/// `[from, to]` in milliseconds from the start of the file, like the trims.
pub type Span = [i64; 2];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Analysis {
    pub black: Vec<Span>,
    pub silence: Vec<Span>,
    pub freeze: Vec<Span>,
}

impl Analysis {
    /// Where the programme starts and ends, when the file has black and silence
    /// before or after it. Both have to be there: a picture without sound and
    /// sound over black can be meant. On whole frames, and never cutting one
    /// that has something. `None` when there is nothing to cut.
    pub fn suggested_trim(&self, duration_ms: i64, fps_num: i64, fps_den: i64) -> Option<(i64, i64)> {
        // A first or last frame may be missing from what the detectors say.
        const NEAR_MS: i64 = 100;
        let head = |spans: &[Span]| {
            spans.iter().filter(|s| s[0] <= NEAR_MS).map(|s| s[1]).max().unwrap_or(0)
        };
        let tail = |spans: &[Span]| {
            let last = spans.iter().filter(|s| s[1] >= duration_ms - NEAR_MS);
            last.map(|s| s[0]).min().unwrap_or(duration_ms)
        };
        let from = head(&self.black).min(head(&self.silence));
        let to = tail(&self.black).max(tail(&self.silence));
        if fps_num <= 0 || fps_den <= 0 || (from <= 0 && to >= duration_ms) || to - from < 1_000 {
            return None;
        }
        // The start of a frame, in milliseconds, is rounded like the trims are.
        let frame_ms = |frame: i64| (frame * 1000 * fps_den + fps_num / 2) / fps_num;
        let first = (0..).map(|i| from * fps_num / (1000 * fps_den) + 1 - i).find(|f| frame_ms(*f) <= from)?;
        let last = (0..).map(|i| to * fps_num / (1000 * fps_den) + i).find(|f| frame_ms(*f) >= to)?;
        Some((frame_ms(first).max(0), frame_ms(last).min(duration_ms)))
    }
}

/// Put the detectors into the arguments of an encode. The answer reads its log.
pub fn add_detectors(args: &mut [String]) -> Reader {
    let mut add = |flag: &str, put: &dyn Fn(&str) -> Option<String>| {
        if let Some(at) = args.iter().position(|a| a == flag) {
            if let Some(new) = args.get(at + 1).and_then(|v| put(v)) {
                args[at + 1] = new;
            }
        }
    };
    add("-vf", &|v| Some(format!("{v}{VIDEO}")));
    add("-filter_complex", &|v| {
        v.strip_suffix("[aout]").map(|v| format!("{v}{AUDIO}[aout]"))
    });
    // Without audio in the source the output gets a silent track, and there is
    // no chain to look at.
    let has_audio = args.iter().any(|a| a == "-filter_complex");
    Reader {
        silence_from: (!has_audio).then_some(0.0),
        ..Default::default()
    }
}

/// The detectors of the picture alone, for one that is not encoded.
pub fn video_detectors() -> &'static str {
    &VIDEO[1..]
}

/// The same look at a file that was published without it. Decodes everything
/// and writes nothing.
pub fn args_for_a_file(path: &str) -> Vec<String> {
    [
        "-v", "info", "-nostats", "-threads", "2", "-i", path,
        "-map", "0:v:0", "-vf", video_detectors(), "-map", "0:a:0?", "-af", &AUDIO[1..], "-f", "null", "-",
    ]
    .map(String::from)
    .to_vec()
}

/// Reads what the detectors say from FFmpeg's log.
#[derive(Debug, Clone, Default)]
pub struct Reader {
    found: Analysis,
    silence_from: Option<f64>,
    freeze_from: Option<f64>,
}

impl Reader {
    /// `true` for a line of a detector. Those are kept out of the log, where
    /// they would push out the lines that explain a failure.
    pub fn take(&mut self, line: &str) -> bool {
        if !line.starts_with('[') || !line.contains("detect") {
            return false;
        }
        let value = |key: &str| -> Option<f64> {
            let rest = line.split_once(key)?.1.trim_start();
            rest.split([' ', '|']).next()?.parse().ok()
        };
        if let (Some(from), Some(to)) = (value("black_start:"), value("black_end:")) {
            push(&mut self.found.black, from, to);
        } else if let Some(from) = value("silence_start:") {
            self.silence_from = Some(from);
        } else if let Some(to) = value("silence_end:") {
            if let Some(from) = self.silence_from.take() {
                push(&mut self.found.silence, from, to);
            }
        } else if let Some(from) = value("freeze_start:") {
            self.freeze_from = Some(from);
        } else if let Some(to) = value("freeze_end:") {
            if let Some(from) = self.freeze_from.take() {
                push(&mut self.found.freeze, from, to);
            }
        } else {
            return line.contains("freeze_duration:");
        }
        true
    }

    /// Take the picture from another reader, which saw it where this one could
    /// not.
    pub fn with_picture_of(self, other: Reader) -> Self {
        let found = Analysis { silence: self.found.silence, ..other.found };
        Self { found, silence_from: self.silence_from, freeze_from: other.freeze_from }
    }

    /// What was found, within the file. A picture that is still frozen at the
    /// end has no end of its own in the log.
    pub fn finish(mut self, duration_ms: i64) -> Analysis {
        let end = duration_ms as f64 / 1000.0;
        if let Some(from) = self.silence_from {
            push(&mut self.found.silence, from, end);
        }
        if let Some(from) = self.freeze_from {
            push(&mut self.found.freeze, from, end);
        }
        for spans in [
            &mut self.found.black,
            &mut self.found.silence,
            &mut self.found.freeze,
        ] {
            for s in spans.iter_mut() {
                *s = s.map(|ms| ms.clamp(0, duration_ms));
            }
            spans.retain(|s| s[0] < s[1]);
        }
        self.found
    }
}

fn push(spans: &mut Vec<Span>, from: f64, to: f64) {
    let ms = |s: f64| (s * 1000.0).round() as i64;
    if from.is_finite() && to.is_finite() && spans.len() < MAX_SPANS {
        spans.push([ms(from), ms(to)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trim_is_suggested_only_where_it_is_black_and_silent() {
        let suggest = |black: &[Span], silence: &[Span], fps: (i64, i64)| {
            Analysis { black: black.to_vec(), silence: silence.to_vec(), freeze: vec![] }
                .suggested_trim(60_000, fps.0, fps.1)
        };
        let pal = (25, 1);
        assert_eq!(suggest(&[[0, 2_000], [58_000, 60_000]], &[[0, 1_515], [57_000, 60_000]], pal), Some((1_480, 58_000)));
        assert_eq!(suggest(&[[0, 2_000]], &[[0, 3_000]], pal), Some((2_000, 60_000)));
        assert_eq!(suggest(&[[57_990, 60_000]], &[[57_000, 59_950]], pal), Some((0, 58_000)), "no frame is lost");
        assert_eq!(suggest(&[[0, 2_000]], &[], pal), None, "sound over black");
        assert_eq!(suggest(&[], &[[0, 2_000]], pal), None, "picture without sound");
        assert_eq!(suggest(&[[20_000, 25_000]], &[[20_000, 25_000]], pal), None, "in the middle");
        assert_eq!(suggest(&[[0, 60_000]], &[[0, 60_000]], pal), None, "nothing else in the file");
        assert_eq!(suggest(&[[0, 2_000]], &[[0, 2_000]], (0, 0)), None);
        let (from, to) = suggest(&[[0, 2_002]], &[[0, 2_002]], (30_000, 1_001)).unwrap();
        assert_eq!((from, to), (2_002, 60_000));
    }

    #[test]
    fn the_log_of_the_detectors_becomes_spans_inside_the_file() {
        let mut r = Reader::default();
        for line in [
            "[Parsed_freezedetect_3 @ 000001e22fb8d840] lavfi.freezedetect.freeze_start: 0",
            "[Parsed_silencedetect_5 @ 000001e22fb8c140] silence_start: -0.02",
            "[Parsed_blackdetect_2 @ 000001e22fb8c540] black_start:0 black_end:3.04 black_duration:3.04",
            "[Parsed_freezedetect_3 @ 000001e22fb8d840] lavfi.freezedetect.freeze_duration: 3",
            "[Parsed_freezedetect_3 @ 000001e22fb8d840] lavfi.freezedetect.freeze_end: 3",
            "[Parsed_silencedetect_5 @ 000001e22fb8c140] silence_end: 5.5 | silence_duration: 3",
            "[Parsed_freezedetect_3 @ 000001e22fb8d840] lavfi.freezedetect.freeze_start: 7.2",
        ] {
            assert!(r.take(line), "{line}");
        }
        for line in [
            "[libx264 @ 000001e2] profile High, level 4.0",
            "Input #0, mov, from 'black_start:1 black_end:2 detect.mp4':",
            "[mp4 @ 000001e2] No space left on device",
        ] {
            assert!(!r.take(line), "{line}");
        }
        let a = r.finish(9_000);
        assert_eq!(a.black, [[0, 3_040]]);
        assert_eq!(a.silence, [[0, 5_500]]);
        assert_eq!(a.freeze, [[0, 3_000], [7_200, 9_000]], "frozen to the end");

        let mut r = Reader::default();
        r.take("[Parsed_blackdetect_2 @ 0] black_start:9.5 black_end:12 black_duration:2.5");
        assert!(r.finish(9_000).black.is_empty(), "past the end of the file");
    }

    #[test]
    fn the_detectors_go_last_in_the_chains() {
        let mut args: Vec<String> = ["-vf", "fps=25/1", "-filter_complex", "[0:a:0]anull[aout]", "out"]
            .map(String::from)
            .to_vec();
        add_detectors(&mut args);
        assert!(args[1].starts_with("fps=25/1,blackdetect="), "{}", args[1]);
        assert!(args[3].starts_with("[0:a:0]anull,silencedetect=") && args[3].ends_with("[aout]"));
        assert_eq!(args[4], "out");

        // A source without audio has no audio chain.
        let mut args = vec!["-vf".to_string(), "fps=25/1".to_string(), "out".to_string()];
        let r = add_detectors(&mut args);
        assert_eq!(args.len(), 3);
        assert_eq!(r.finish(4_000).silence, [[0, 4_000]], "silent from start to end");
    }
}
