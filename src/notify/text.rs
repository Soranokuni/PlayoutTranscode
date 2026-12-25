//! What a message says, in the words of the page (`web-ui/src/i18n`).

use super::settings::Language;
use super::Kind;
use serde::{Deserialize, Serialize};

/// More are only counted.
const NAMES: usize = 10;
const NAME_CHARS: usize = 120;
const SUBJECT_CHARS: usize = 200;

/// Something to tell. `reason` is a code; only the message has words.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub kind: Kind,
    /// Told once.
    pub key: String,
    pub name: String,
    pub reason: String,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Named {
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub kind: String,
    pub at: String,
    pub title: String,
    pub message: String,
    pub items: Vec<Named>,
    /// When it was, in words.
    when: String,
}

impl Message {
    pub fn subject(&self) -> String {
        let one = match self.items.as_slice() {
            [one] if !one.name.is_empty() => format!(": {}", one.name),
            _ => String::new(),
        };
        format!("PlayoutTranscode: {}{one}", self.title).chars().take(SUBJECT_CHARS).collect()
    }

    pub fn body(&self) -> String {
        format!("{}\r\n\r\n{}\r\n\r\n{}\r\n", self.title, self.message.replace('\n', "\r\n"), self.when)
    }

    pub fn json(&self) -> String {
        serde_json::json!({
            "kind": self.kind,
            "at": self.at,
            "title": self.title,
            "message": self.message,
            "items": self.items,
        })
        .to_string()
    }
}

/// The file name of a path, safe for a header and for a line of text.
pub fn file_name(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    // The last ones turn the direction of the text around.
    let odd = |c: char| c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let name: String = name.chars().map(|c| if odd(c) { ' ' } else { c }).collect();
    if name.chars().count() <= NAME_CHARS {
        return name;
    }
    name.chars().take(NAME_CHARS - 1).chain(['…']).collect()
}

/// At least one item, and all of `kind`.
pub fn message(kind: Kind, items: &[Item], language: Language) -> Message {
    let pick = |el: &str, en: &str| if language == Language::El { el.to_string() } else { en.to_string() };
    let n = items.len();
    let one = items.first().filter(|_| n == 1).map(|i| i.reason.as_str());
    let title = match (kind, one) {
        (Kind::JobFailed, Some(_)) => pick("Απέτυχε ένα αρχείο", "A file failed"),
        (Kind::JobFailed, None) => pick(&format!("{n} αρχεία απέτυχαν"), &format!("{n} files failed")),
        (Kind::JobDone, Some(_)) => pick("Έτοιμο ένα αρχείο", "A file is ready"),
        (Kind::JobDone, None) => pick(&format!("{n} αρχεία έτοιμα"), &format!("{n} files are ready")),
        (Kind::LowSpace, _) => pick("Λίγος ελεύθερος χώρος", "Low disk space"),
        (Kind::Stopped, Some("unclean")) => pick("Η υπηρεσία είχε κλείσει απότομα", "The service had closed unexpectedly"),
        (Kind::Stopped, Some("folder_target" | "folder_watch")) => pick("Δεν απαντά ένας φάκελος", "A folder does not answer"),
        (Kind::Stopped, Some("died")) => pick("Σταμάτησε η εισαγωγή", "The ingest stopped"),
        (Kind::Stopped, Some(_)) => pick("Δεν ξεκίνησε η εισαγωγή", "The ingest did not start"),
        (Kind::Stopped, None) => pick("Πρόβλημα με την εισαγωγή", "Trouble with the ingest"),
        (Kind::Test, _) => pick("Δοκιμή", "Test"),
    };
    let named: Vec<Named> = items
        .iter()
        .take(NAMES)
        .map(|i| Named { name: i.name.clone(), reason: reason(&i.reason, language) })
        .collect();
    let mut lines: Vec<String> = named
        .iter()
        .map(|i| match (i.name.as_str(), i.reason.as_str()) {
            ("", reason) => reason.to_string(),
            (name, "") => name.to_string(),
            (name, reason) => format!("{name}: {reason}"),
        })
        .collect();
    if n > NAMES {
        let more = n - NAMES;
        lines.push(pick(&format!("και {more} ακόμη"), &format!("and {more} more")));
    }
    let at = items.first().map(|i| i.at.clone()).unwrap_or_default();
    let when = chrono::DateTime::parse_from_rfc3339(&at)
        .map(|t| t.with_timezone(&chrono::Local).format("%d/%m/%Y %H:%M").to_string())
        .unwrap_or_default();
    Message {
        id: uuid::Uuid::new_v4().to_string(),
        kind: kind.as_str().to_string(),
        at,
        title,
        message: lines.join("\n"),
        items: named,
        when,
    }
}

/// A code nobody has words for is said as it is.
fn reason(code: &str, language: Language) -> String {
    if let Some((free, limit)) = code.strip_prefix("low_space:").and_then(|c| c.split_once(':')) {
        return match language {
            Language::El => format!("Μένουν {free} GB στον δίσκο του φακέλου προγράμματος. Το όριο είναι {limit} GB."),
            Language::En => format!("{free} GB are left on the disk of the media folder. The limit is {limit} GB."),
        };
    }
    let known = REASONS.iter().find(|(c, ..)| *c == code);
    known.map_or(code, |(_, el, en)| if language == Language::El { el } else { en }).to_string()
}

#[rustfmt::skip]
const REASONS: &[(&str, &str, &str)] = &[
    // Ours.
    ("unclean", "Ξεκίνησε πάλι. Μπορεί να κόπηκε το ρεύμα ή να έπεσε η ίδια η υπηρεσία.", "It is running again. The power may have failed, or the service itself."),
    ("died", "Σταμάτησε μόνη της. Κάνε επανεκκίνηση της υπηρεσίας.", "It stopped by itself. Restart the service."),
    ("start_settings", "Κάτι στις ρυθμίσεις δεν είναι σωστό. Η σελίδα λέει τι.", "Something in the settings is wrong. The page says what."),
    ("start_toolchain", "Λείπει το ffmpeg. Κατέβασέ το από τις ρυθμίσεις.", "ffmpeg is missing. Download it in the settings."),
    ("start_other", "Η σελίδα λέει γιατί.", "The page says why."),
    ("folder_target", "Ο φάκελος προγράμματος δεν απαντά εδώ και λίγα λεπτά.", "The media folder has not answered for some minutes."),
    ("folder_watch", "Ένας φάκελος εισόδου δεν απαντά εδώ και λίγα λεπτά.", "A watch folder has not answered for some minutes."),
    ("test", "Αν το διαβάζεις, οι ειδοποιήσεις φτάνουν.", "If you can read this, the notifications arrive."),
    // `error.<code>`
    ("source_missing_on_recovery", "Το αρχείο δεν υπάρχει πια", "The file is gone"),
    ("fingerprint_failure", "Το αρχείο δεν διαβάζεται", "The file cannot be read"),
    ("path_outside_watch_folder", "Δεν είναι στον φάκελο εισόδου", "Not in the watch folder"),
    ("db_insert_failed", "Δεν γράφτηκε στη βάση", "Not written to the database"),
    ("db_mark_ready_failed", "Μετατράπηκε, αλλά δεν γράφτηκε στη βάση", "Converted, but not written to the database"),
    ("sidecar_write_failed", "Μετατράπηκε, αλλά δεν γράφτηκε το αρχείο στοιχείων", "Converted, but its details file was not written"),
    ("io_disk_full", "Γέμισε ο δίσκος", "The disk is full"),
    ("probe_failure", "Το αρχείο δεν ανοίγει", "The file does not open"),
    ("audio_measurement_failure", "Δεν μετρήθηκε ο ήχος", "The sound was not measured"),
    ("profile_disabled", "Αυτό το είδος είναι κλειστό", "This kind is turned off"),
    ("validation_failure", "Δεν πέρασε τον έλεγχο ποιότητας", "Failed the quality check"),
    ("transcode_failure", "Απέτυχε η μετατροπή", "The conversion failed"),
    ("publish_failure", "Δεν μπήκε στον φάκελο προγράμματος", "Did not reach the media folder"),
    ("lease_expired", "Διακόπηκε στη μέση", "Interrupted halfway"),
    // `qc.<code>`
    ("zero_duration", "Βγήκε άδειο αρχείο", "The result is empty"),
    ("fps_mismatch", "Δεν βγήκε στα 25 καρέ", "The result is not at 25 frames"),
    ("audio_sample_rate_not_48k", "Ο ήχος δεν είναι στα 48 kHz", "The sound is not at 48 kHz"),
    ("closed_gop_violation", "Δεν κόβεται με ακρίβεια καρέ", "It cannot be cut on the exact frame"),
    ("keyframe_scan_failed", "Δεν ελέγχθηκαν τα σημεία κοπής", "The cut points were not checked"),
    ("missing_faststart", "Το έτοιμο αρχείο αργεί να ανοίξει", "The finished file is slow to open"),
    ("silent_audio_loudness_skipped", "Δεν ακούγεται τίποτα", "Nothing can be heard"),
    ("duration_delta_exceeded", "Βγήκε με άλλη διάρκεια από την πηγή", "The result is not as long as the source"),
    ("output_duration_mismatch", "Βγήκε με άλλη διάρκεια από την πηγή", "The result is not as long as the source"),
    ("output_geometry_mismatch", "Δεν βγήκε σε 1920×1080", "The result is not 1920×1080"),
    ("output_pix_fmt_mismatch", "Βγήκε σε άλλη μορφή εικόνας", "The result has another picture format"),
    ("output_color_tags_mismatch", "Τα χρώματα δεν είναι δηλωμένα σωστά", "The colours are not declared correctly"),
    ("output_field_order_mismatch", "Τα πεδία της εικόνας είναι ανάποδα", "The fields of the picture are the wrong way round"),
    ("output_audio_channels_mismatch", "Βγήκε με άλλα κανάλια ήχου", "The result has other audio channels"),
    ("hdr_not_tonemapped", "Ήταν HDR και τα χρώματα δεν μετατράπηκαν", "It was HDR and the colours were not converted"),
    ("output_loudness_off_target", "Η ένταση δεν είναι στον στόχο", "The loudness is not on target"),
    ("output_true_peak_exceeded", "Ο ήχος έχει πολύ δυνατές κορυφές", "The sound has very loud peaks"),
    ("output_loudness_unverified", "Δεν μετρήθηκε η ένταση στο έτοιμο αρχείο", "The loudness of the finished file was not measured"),
    ("output_missing_video", "Το έτοιμο αρχείο δεν έχει εικόνα", "The finished file has no picture"),
    ("no_video_stream", "Το αρχείο δεν έχει εικόνα", "The file has no picture"),
    ("no_audio_stream", "Το αρχείο δεν έχει ήχο", "The file has no audio"),
    ("unsupported_audio_channel_layout", "Τα κανάλια ήχου δεν υποστηρίζονται", "These audio channels are not supported"),
    ("audio_measurement_failed", "Δεν μετρήθηκε ο ήχος", "The sound was not measured"),
    ("unsupported_codec", "Αυτή η μορφή δεν υποστηρίζεται", "This format is not supported"),
    ("source_unreadable", "Το αρχείο δεν ανοίγει", "The file does not open"),
    ("source_probe_failed", "Το αρχείο δεν διαβάζεται", "The file cannot be read"),
    ("output_validation_failed", "Δεν πέρασε τον έλεγχο ποιότητας", "It did not pass the quality check"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, reason: &str) -> Item {
        let at = "2026-12-25T08:00:00Z".to_string();
        Item { kind: Kind::JobFailed, key: name.into(), name: file_name(name), reason: reason.into(), at }
    }

    #[test]
    fn one_file_is_named_and_many_are_counted() {
        let one = message(Kind::JobFailed, &[item("D:\\in\\a.mov", "source_unreadable")], Language::El);
        assert_eq!((one.title.as_str(), one.message.as_str()), ("Απέτυχε ένα αρχείο", "a.mov: Το αρχείο δεν ανοίγει"));
        assert_eq!(one.subject(), "PlayoutTranscode: Απέτυχε ένα αρχείο: a.mov");
        let many: Vec<_> = (0..13).map(|i| item(&format!("{i}.mov"), "odd_code")).collect();
        let many = message(Kind::JobFailed, &many, Language::En);
        assert_eq!((many.title.as_str(), many.items.len()), ("13 files failed", 10));
        assert!(many.message.starts_with("0.mov: odd_code\n1.mov") && many.message.ends_with("\nand 3 more"));
    }

    #[test]
    fn a_name_cannot_break_out_of_its_line() {
        assert_eq!(file_name("/in/a\r\nBcc: x@example.test\0.mov"), "a  Bcc: x@example.test .mov");
        assert_eq!(file_name("a\u{202e}vom.exe"), "a vom.exe");
        assert_eq!(file_name(&"é".repeat(400)).chars().count(), NAME_CHARS);
        let long = message(Kind::JobFailed, &[item(&"x".repeat(400), "")], Language::El);
        assert!(long.subject().chars().count() <= SUBJECT_CHARS);
    }
}
