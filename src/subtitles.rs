//! Subtitles of a source that are text, kept as `.srt` files among the sidecars.
//!
//! The finished film has no place for them. They get the name of its file and
//! their language, `clip_<uuid>.ell.srt` beside `clip_<uuid>.uuid.json`, so they
//! stay with that file whichever asset plays it, and go when it is deleted.
//! Nothing here can fail a film: what is not saved is said to be lost.

use crate::bootstrap::ToolPaths;
use crate::config::AppConfig;
use crate::probe::ProbeData;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
#[cfg(target_os = "windows")]
const NO_WINDOW_BELOW_NORMAL: u32 = 0x0800_0000 | 0x0000_4000;

/// A subtitle stream of a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stream {
    pub index: usize,
    pub codec: String,
    /// As the file has it. `None` where it does not say.
    pub language: Option<String>,
}

impl Stream {
    /// For people: kind and language.
    pub fn label(&self) -> String {
        let kind = crate::captions::kind(&self.codec);
        self.language.as_ref().map_or(kind.clone(), |l| format!("{kind} ({l})"))
    }

    /// How FFmpeg writes it into an SRT. The colours and places of the other two
    /// would come out as tags that few programmes read.
    fn encoder(&self) -> Option<&'static str> {
        match self.codec.as_str() {
            "subrip" | "srt" => Some("srt"),
            "ass" | "ssa" | "mov_text" => Some("text"),
            _ => None,
        }
    }

    /// Three letters as a rule. It becomes a part of a file name.
    fn language_in_a_name(&self) -> String {
        let tag = self.language.as_deref().unwrap_or_default().to_ascii_lowercase();
        if is_language(&tag) { tag } else { "und".into() }
    }
}

fn is_language(tag: &str) -> bool {
    (2..=8).contains(&tag.len()) && tag.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') && tag.starts_with(|c: char| c != '-')
}

/// The files of one job. Those still here when it ends are deleted, unless
/// [`Self::keep`] was called: the film they belong to was not published.
#[derive(Default)]
pub struct Saved {
    files: Vec<(Stream, PathBuf)>,
}

impl Saved {
    pub fn has(&self, stream: &Stream) -> bool {
        self.files.iter().any(|(s, _)| s == stream)
    }

    pub fn labels(&self) -> Vec<String> {
        let mut all: Vec<_> = self.files.iter().map(|(s, _)| s.label()).collect();
        all.sort();
        all.dedup();
        all
    }

    /// Give them the names that belong to `media`. Those that cannot have it are
    /// deleted, and are not saved any more: their labels.
    pub fn place(&mut self, media: &Path) -> Vec<String> {
        let mut taken = Vec::new();
        let mut lost = Vec::new();
        self.files.retain_mut(|(stream, file)| {
            let language = stream.language_in_a_name();
            let number = taken.iter().filter(|l| **l == language).count() + 1;
            let to = name_for(media, &language, number);
            taken.push(language);
            if *file == to {
                return true;
            }
            match std::fs::rename(&*file, &to) {
                Ok(()) => {
                    *file = to;
                    true
                }
                Err(e) => {
                    tracing::warn!("Could not keep the subtitles {}: {}", to.display(), e);
                    let _ = std::fs::remove_file(&*file);
                    lost.push(stream.label());
                    false
                }
            }
        });
        lost
    }

    pub fn keep(mut self) {
        self.files.clear();
    }
}

impl Drop for Saved {
    fn drop(&mut self) {
        for (_, file) in &self.files {
            let _ = std::fs::remove_file(file);
        }
    }
}

fn folder_and_stem(media: &Path) -> (PathBuf, String) {
    let sidecar = crate::identity::sidecar_path_for(media);
    let folder = sidecar.parent().unwrap_or(Path::new(".")).to_path_buf();
    (folder, media.file_stem().unwrap_or_default().to_string_lossy().into_owned())
}

fn name_for(media: &Path, language: &str, number: usize) -> PathBuf {
    let (folder, stem) = folder_and_stem(media);
    let number = if number > 1 { format!(".{number}") } else { String::new() };
    folder.join(format!("{stem}.{language}{number}.srt"))
}

/// The subtitle files of `media`, by their names.
pub fn files_of(media: &Path) -> std::io::Result<Vec<PathBuf>> {
    let (folder, stem) = folder_and_stem(media);
    let entries = match std::fs::read_dir(folder) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut all = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // `a.ell.srt` is of `a.mp4`, and `a.ell.und.srt` of `a.ell.mp4`.
        let rest = name.strip_prefix(&stem).and_then(|n| n.strip_prefix('.')).and_then(|n| n.strip_suffix(".srt"));
        let ours = rest.is_some_and(|rest| match rest.split_once('.') {
            Some((language, number)) => is_language(language) && number.parse::<usize>().is_ok(),
            None => is_language(rest),
        });
        if ours {
            all.push(entry.path());
        }
    }
    all.sort();
    Ok(all)
}

/// Delete the subtitle files of `media`, which is being deleted for good.
pub fn remove(media: &Path) -> std::io::Result<()> {
    for file in files_of(media)? {
        std::fs::remove_file(file)?;
    }
    Ok(())
}

/// Delete what jobs that were cut off left in `sidecars`. By its whole name: the
/// sidecars are there too.
pub fn sweep(sidecars: &Path, max_age_secs: u64) -> usize {
    crate::processor::remove_old_files(sidecars, max_age_secs, |_, name| name.starts_with(".tmp_") && name.ends_with(".srt"))
}

/// `text` as FFmpeg wrote it, on the clock of the picture, where a text may lie
/// before zero, as `00:00:-1,-500`. One that was over before the first picture is
/// left out, and one that was still there starts with it. `None` without any.
fn on_time(text: &str) -> Option<String> {
    let millis = |time: &str| {
        let (clock, part) = time.split_once(',')?;
        let mut all = 0;
        for piece in clock.split(':') {
            all = all * 60 + piece.parse::<i64>().ok()?;
        }
        Some(all * 1000 + part.parse::<i64>().ok()?)
    };
    let times = |line: &str| {
        let (from, to) = line.split_once(" --> ")?;
        Some((millis(from)?, millis(to.split(' ').next()?)?))
    };
    let clock = |ms: i64| format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    let lines: Vec<&str> = text.lines().collect();
    // FFmpeg counts them. Any other number is a part of a text.
    let mut starts: Vec<usize> = Vec::new();
    for n in 1..lines.len() {
        if lines[n - 1].parse() == Ok(starts.len() + 1) && times(lines[n]).is_some() {
            starts.push(n);
        }
    }
    let mut out = String::new();
    let mut count = 0;
    for (n, start) in starts.iter().enumerate() {
        let (from, to) = times(lines[*start])?;
        let end = starts.get(n + 1).map_or(lines.len(), |next| next - 1);
        let body = lines[start + 1..end].join("\n");
        if to <= 0 || body.trim().is_empty() {
            continue;
        }
        count += 1;
        out += &format!("{count}\n{} --> {}\n{}\n\n", clock(from.max(0)), clock(to), body.trim_end());
    }
    (count > 0).then_some(out)
}

/// Write the text subtitles of `input` beside the sidecar that `media` will have,
/// under names of their own until [`Saved::place`]. Their time starts where that
/// of the encode does: FFmpeg counts both from the start of the file.
pub fn save(tools: &ToolPaths, config: &AppConfig, src: &ProbeData, input: &Path, media: &Path, uuid: &str) -> Saved {
    let mut saved = Saved::default();
    let wanted: Vec<_> = src.subtitles.iter().filter_map(|s| Some((s, s.encoder()?))).collect();
    if wanted.is_empty() {
        return saved;
    }
    let (folder, _) = folder_and_stem(media);
    if let Err(e) = std::fs::create_dir_all(&folder) {
        tracing::warn!("Could not make {}: {}", folder.display(), e);
        return saved;
    }
    let mut command = Command::new(&tools.ffmpeg);
    command.args(["-hide_banner", "-nostats", "-nostdin", "-y", "-v", "error"]);
    command.args(["-analyzeduration", &config.encoding.analyzeduration, "-probesize", &config.encoding.probesize]);
    command.args(["-fflags", "+genpts+discardcorrupt", "-i"]).arg(input);
    for (stream, encoder) in wanted {
        let file = folder.join(format!(".tmp_{uuid}_{}.srt", stream.index));
        command.args(["-map", &format!("0:{}", stream.index), "-c:s", encoder]);
        // Or it moves them all until the first is at zero.
        command.args(["-avoid_negative_ts", "disabled", "-f", "srt"]).arg(&file);
        // Before it is there: whatever happens, `Saved` removes it.
        saved.files.push((stream.clone(), file));
    }
    #[cfg(target_os = "windows")]
    command.creation_flags(NO_WINDOW_BELOW_NORMAL);
    // They lie between the pictures, so all of the file may be read.
    let patience = Duration::from_secs(600) + Duration::from_secs_f64(src.duration_secs.clamp(0.0, 1e6) * 2.0);
    let failed = match crate::child::output_with_timeout(&mut command, patience) {
        // It leaves out a text that it cannot read, says so, and ends well.
        Ok(out) if out.status.success() && out.stderr.iter().all(u8::is_ascii_whitespace) => None,
        Ok(out) => Some(String::from_utf8_lossy(&out.stderr).trim().chars().take(300).collect()),
        Err(e) => Some(e.to_string()),
    };
    if let Some(why) = failed {
        tracing::warn!("The subtitles of {} were not saved: {}", input.display(), why);
        return Saved::default();
    }
    saved.files.retain(|(stream, file)| {
        let text = std::fs::read_to_string(&file).ok().and_then(|text| on_time(&text));
        let good = text.is_some_and(|text| std::fs::write(&*file, text).is_ok());
        if !good {
            tracing::warn!("The subtitles {} of {} could not be saved", stream.label(), input.display());
            let _ = std::fs::remove_file(file);
        }
        good
    });
    saved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(index: usize, codec: &str, language: Option<&str>) -> Stream {
        Stream { index, codec: codec.into(), language: language.map(Into::into) }
    }

    fn folder() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pt-srt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("sidecars")).unwrap();
        std::fs::create_dir_all(dir.join("videos")).unwrap();
        dir
    }

    fn names(files: &[PathBuf]) -> Vec<String> {
        files.iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn each_file_finds_its_own_subtitles_and_no_others() {
        let dir = folder();
        for name in ["a.ell.srt", "a.ell.2.srt", "a.uuid.json", "a.ell.und.srt", "ab.ell.srt", "a.srt", "a.12.srt", "a.ell.x.srt", "a.ell.txt"] {
            std::fs::write(dir.join("sidecars").join(name), "x").unwrap();
        }
        let of = |media: &str| names(&files_of(&dir.join("videos").join(media)).unwrap());
        assert_eq!(of("a.mp4"), ["a.ell.2.srt", "a.ell.srt"]);
        assert_eq!(of("a.ell.mp4"), ["a.ell.und.srt"]);
        assert_eq!(of("c.mp4"), Vec::<String>::new());
        assert!(files_of(Path::new("Z:/no/such/videos/a.mp4")).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_language_never_leads_out_of_the_folder() {
        for (tag, name) in [("ELL", "ell"), ("pt-br", "pt-br"), ("..\\..\\x", "und"), ("a/b", "und"), ("", "und"), ("ελλ", "und"), ("2", "und")] {
            assert_eq!(stream(0, "ass", Some(tag)).language_in_a_name(), name, "{tag}");
        }
    }

    #[test]
    fn a_text_before_the_picture_moves_no_other() {
        let made = "1\r\n00:00:-3,000 --> 00:00:-1,-500\r\nover\r\n\r\n2\r\n00:-1:-1,000 --> 00:00:01,000\r\nstill there\r\n\r\n\
                    3\n00:00:02,040 --> 00:00:03,000\n7\n00:00:09,000 --> 00:00:10,000\n\ntwo --> lines\n\n4\n00:00:05,000 --> 00:00:06,000\n\n\n\
                    5\n100:00:00,000 --> 100:00:01,000\nend\n\n";
        let right = "1\n00:00:00,000 --> 00:00:01,000\nstill there\n\n2\n00:00:02,040 --> 00:00:03,000\n7\n00:00:09,000 --> 00:00:10,000\n\ntwo --> lines\n\n\
                     3\n100:00:00,000 --> 100:00:01,000\nend\n\n";
        assert_eq!(on_time(made).as_deref(), Some(right));
        assert_eq!(on_time(""), None);
        assert_eq!(on_time("1\n00:-20:00,000 --> 00:-10:00,000\nover\n\n"), None);
    }

    #[test]
    fn the_sweep_at_the_start_leaves_every_sidecar() {
        let dir = folder().join("sidecars");
        for name in ["clip.uuid.json", "clip.ell.srt", ".tmp_1_2.srt", ".clip.json", "clip.tmp_json"] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        assert_eq!(sweep(&dir, 600), 0, "a job may still be at it");
        assert_eq!(sweep(&dir, 0), 1);
        assert!(!dir.join(".tmp_1_2.srt").exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 4);
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn the_files_of_a_job_that_did_not_publish_are_deleted() {
        let dir = folder();
        let media = dir.join("videos").join("clip_1.mp4");
        let job = || {
            let mut saved = Saved::default();
            for (n, language) in [Some("ell"), None, Some("ell")].into_iter().enumerate() {
                let file = dir.join("sidecars").join(format!(".tmp_1_{n}.srt"));
                std::fs::write(&file, n.to_string()).unwrap();
                saved.files.push((stream(n, "subrip", language), file));
            }
            saved
        };
        let left = || std::fs::read_dir(dir.join("sidecars")).unwrap().count();
        drop(job());
        assert_eq!(left(), 0);
        let mut placed = job();
        placed.place(&media);
        // The job may come by here twice.
        placed.place(&media);
        assert_eq!(names(&files_of(&media).unwrap()), ["clip_1.ell.2.srt", "clip_1.ell.srt", "clip_1.und.srt"]);
        assert_eq!(placed.labels(), ["SRT", "SRT (ell)"]);
        drop(placed);
        assert_eq!(left(), 0);
        let mut kept = job();
        std::fs::remove_file(dir.join("sidecars").join(".tmp_1_1.srt")).unwrap();
        assert_eq!(kept.place(&media), ["SRT"]);
        assert_eq!(kept.labels(), ["SRT (ell)"], "one that is not there is not said to be saved");
        kept.keep();
        assert_eq!(left(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "needs FFmpeg: set PLAYOUT_TEST_FFMPEG to its folder and pass --include-ignored"]
    fn the_texts_come_out_whole_and_at_the_time_of_the_picture() {
        let bin = PathBuf::from(std::env::var_os("PLAYOUT_TEST_FFMPEG").expect("the folder of FFmpeg"));
        let exe = |name: &str| bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let tools = ToolPaths { ffmpeg: exe("ffmpeg"), ffprobe: exe("ffprobe") };
        let dir = folder();
        let text = dir.join("in.srt");
        std::fs::write(&text, "1\n00:00:00,500 --> 00:00:01,500\n<i>Καλημέρα</i>\nδύο\n\n2\n00:00:08,000 --> 00:00:09,000\nΤέλος\n").unwrap();
        let latin = dir.join("latin.srt");
        std::fs::write(&latin, b"1\n00:00:00,500 --> 00:00:01,500\n\xca\xe1\xeb\xe7\n").unwrap();
        let make = |to: &str, args: &str| {
            let to = dir.join(to);
            let args = args.replace("SRT", text.to_str().unwrap()).replace("LATIN", latin.to_str().unwrap());
            let video = "-f lavfi -i testsrc2=s=320x240:r=25:d=10 -f lavfi -i sine=d=10";
            let out = Command::new(&tools.ffmpeg)
                .args(["-v", "error", "-y"])
                .args(video.split(' '))
                .args(args.split(' '))
                .args(["-map", "0", "-map", "1", "-c:v", "libx264", "-preset", "ultrafast"])
                .arg(&to)
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            to
        };
        let config = AppConfig::default();
        let saved = |input: &Path| {
            let src = crate::probe::probe_media(&tools, input).unwrap();
            let media = dir.join("videos").join(input.with_extension("mp4").file_name().unwrap());
            let mut saved = save(&tools, &config, &src, input, &media, "job");
            saved.place(&media);
            let files = files_of(&media).unwrap();
            let texts: Vec<_> = files.iter().map(|f| std::fs::read_to_string(f).unwrap().replace('\r', "")).collect();
            (names(&files), texts)
        };
        let plain = "1\n00:00:00,500 --> 00:00:01,500\nΚαλημέρα\nδύο\n\n2\n00:00:08,000 --> 00:00:09,000\nΤέλος\n\n";
        let tagged = plain.replace("Καλημέρα", "<i>Καλημέρα</i>");

        // The clock of the first one starts at ten seconds.
        let two = make(
            "two.mkv",
            "-i SRT -i SRT -map 2 -map 3 -c:s:0 srt -c:s:1 ass -metadata:s:s:0 language=ell -metadata:s:s:1 language=eng -output_ts_offset 10",
        );
        assert_eq!(saved(&two), (vec!["two.ell.srt".into(), "two.eng.srt".into()], vec![tagged, plain.into()]));
        let mp4 = make("text.mp4", "-i SRT -map 2 -c:s mov_text -metadata:s:s:0 language=ell");
        assert_eq!(saved(&mp4), (vec!["text.ell.srt".into()], vec![plain.into()]));
        // Cut out of a longer film without encoding: the first text began before
        // the first picture.
        let whole = make("whole.mp4", "-i SRT -map 2 -c:s mov_text -metadata:s:s:0 language=ell -g 25");
        let cut = dir.join("cut.mp4");
        let out = Command::new(&tools.ffmpeg)
            .args(["-v", "error", "-ss", "1", "-i"])
            .arg(&whole)
            .args(["-map", "0", "-c", "copy"])
            .arg(&cut)
            .output()
            .unwrap();
        assert!(out.status.success());
        let (files, texts) = saved(&cut);
        assert_eq!(files, ["cut.ell.srt"]);
        let packets = Command::new(&tools.ffprobe)
            .args(["-v", "error", "-select_streams", "s", "-show_entries", "packet=pts_time", "-of", "csv=p=0"])
            .arg(&cut)
            .output()
            .unwrap();
        let packets = String::from_utf8(packets.stdout).unwrap();
        let at: Vec<f64> = packets.lines().map(|l| l.trim().trim_end_matches(',').parse().unwrap()).collect();
        assert!(at[0] < 0.0, "{at:?}");
        assert!(texts[0].contains(&format!("\n00:00:{:06.3} --> ", at[at.len() - 1]).replace('.', ",")), "{texts:?} {at:?}");
        // The programme is stopped while they are read.
        {
            let src = crate::probe::probe_media(&tools, &two).unwrap();
            let _stop = crate::child::interrupt_scope(std::sync::Arc::new(|| true));
            assert!(save(&tools, &config, &src, &two, &dir.join("videos").join("stop.mp4"), "job").labels().is_empty());
        }
        // Letters that are not UTF-8: not saved, rather than with holes.
        let odd = make("odd.mkv", "-i LATIN -map 2 -c:s copy");
        assert_eq!(saved(&odd), (vec![], vec![]));
        let none = make("none.mkv", "-map_metadata -1");
        assert_eq!(saved(&none), (vec![], vec![]));
        assert_eq!(std::fs::read_dir(dir.join("sidecars")).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
