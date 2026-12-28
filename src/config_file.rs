//! Changes from the settings page, written into the operator's `config.toml`.
//!
//! The file is edited by people too. Only the values that changed are touched:
//! comments, order, keys this version does not know and line endings stay byte
//! for byte. `toml_edit` says where things are and the text is cut there; its
//! own output would turn CRLF into LF and regroup dotted keys.

use crate::config::AppConfig;
use crate::notify::{Notifications, Settings};
use crate::tls::Tls;
use std::fs::{self, File};
use std::io::{self, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use toml_edit::{Document, Item, Table, TableLike, Value};

const BACKUPS_KEPT: usize = 5;
const BACKUP_TIME: &str = "%Y%m%d-%H%M%S";

/// They choose the program this service runs, so no request writes them, not
/// even with the value it has read.
const ONLY_BY_HAND: [&str; 3] = ["ffmpeg_path", "ffprobe_path", "download_sha256"];

/// Sections that mean something else when they are not there than when they are
/// there without a key. A new one is written with all its keys.
const WHOLE: [&str; 8] = [
    "profile_a",
    "profile_b",
    "profile_c",
    "audio_policy",
    "validation_policy",
    "storage_policy",
    "retry_policy_v2",
    "toolchain_policy",
];

pub enum SaveError {
    /// The file on disk is not what this service read, and does not go together
    /// with the change. The text goes to the client.
    Changed(String),
    Backup(String),
    Write(String),
}

/// Write what differs between two settings to `path`, and return what the file
/// says then, with what somebody else changed in it meanwhile.
pub fn save(path: &Path, current: &AppConfig, patched: &AppConfig) -> Result<AppConfig, SaveError> {
    save_if(path, current, patched, |result| result.validate().map_err(without_server_values))
}

/// Only `[tls]`. Not the rest is judged: a computer may be paired before its
/// folders are chosen.
pub fn save_tls(path: &Path, current: &AppConfig, patched: &AppConfig) -> Result<(), SaveError> {
    let same = |result: &AppConfig| match result.tls == patched.tls {
        true => Ok(()),
        false => Err("what was changed by hand in [tls] does not go with this".into()),
    };
    // What the service has in the place of a section that it cannot read is not
    // what the file says, so there all of it is written.
    let mut before = current.clone();
    let broken = |text: String| Tls::is_broken_in(&text) || Tls::is_broken_in(&hide_notifications(&text).0);
    if fs::read_to_string(path).is_ok_and(broken) {
        let Tls { enabled, port, .. } = patched.tls;
        before.tls = Tls { enabled: !enabled, port: !port, bind_address: String::new() };
    }
    save_if(path, &before, patched, same).map(|_| ())
}

fn save_if(
    path: &Path,
    current: &AppConfig,
    patched: &AppConfig,
    good: impl FnOnce(&AppConfig) -> Result<(), String>,
) -> Result<AppConfig, SaveError> {
    let old = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            patched.save_to(path).map_err(SaveError::Write)?;
            return Ok(patched.clone());
        }
        Err(e) => return Err(SaveError::Write(format!("cannot read it: {e}"))),
    };
    let changes = changes(current, patched).map_err(SaveError::Write)?;
    if changes.is_empty() {
        return Ok(current.clone());
    }
    let old = String::from_utf8(old).map_err(|_| SaveError::Changed("the file is not UTF-8 text".into()))?;
    read(&old)?;
    // One that breaks the file stays as it is, and out of the way of the rest.
    let (text, hidden) = match toml::from_str::<AppConfig>(&old) {
        Ok(_) => (old.clone(), Vec::new()),
        Err(_) => hide_notifications(&old),
    };
    let new = hidden.iter().fold(rewrite(&text, patched, changes)?, |t, (mark, block)| t.replacen(mark, block, 1));
    let result = read(&new)?;
    good(&result).map_err(SaveError::Changed)?;
    if new != old {
        write(path, &old, &new)?;
    }
    Ok(result)
}

/// With a copy of the old file next to it.
fn write(path: &Path, old: &str, new: &str) -> Result<(), SaveError> {
    let backup = write_backup(path, old).map_err(|e| SaveError::Backup(e.to_string()))?;
    if let Err(e) = replace(path, new) {
        // It is a copy of what is still there, and would push out an older one.
        let _ = fs::remove_file(&backup);
        return Err(SaveError::Write(e.to_string()));
    }
    prune_backups(path);
    Ok(())
}

fn parse<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, SaveError> {
    toml::from_str(text).map_err(|e| unreadable(text, e))
}

fn read(text: &str) -> Result<AppConfig, SaveError> {
    AppConfig::read(text).map_err(|e| unreadable(text, e))
}

fn unreadable(text: &str, e: toml::de::Error) -> SaveError {
    let mut why = place(text, e.span());
    // The other messages may quote a value, and it may be the token.
    if e.message().starts_with("missing field") {
        why = format!("{why}: {}", e.message());
    }
    SaveError::Changed(why)
}

// ---------------------------------------------------------------------------
// [notifications]
// ---------------------------------------------------------------------------

/// A change of `[notifications]` that has not been written yet: the secrets
/// have to be in their place before it holds.
pub struct Plan {
    old: Option<String>,
    new: String,
    /// What the file will say, with what somebody changed in it by hand.
    pub result: Notifications,
}

impl Plan {
    pub fn write(&self, path: &Path, current: &AppConfig) -> Result<(), SaveError> {
        match &self.old {
            None => {
                let mut config = current.clone();
                config.notifications = self.result.clone();
                config.save_to(path).map_err(SaveError::Write)
            }
            Some(old) if *old == self.new => Ok(()),
            Some(old) => write(path, old, &self.new),
        }
    }
}

/// Only the keys that change are touched, as in [`save`]. If that cannot be
/// done, or what is there cannot be read, the section is written anew.
pub fn plan_notifications(path: &Path, current: &Settings, wanted: &Settings) -> Result<Plan, SaveError> {
    let old = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Plan { old: None, new: String::new(), result: wanted.clone().into() });
        }
        Err(e) => return Err(SaveError::Write(format!("cannot read it: {e}"))),
    };
    let old = String::from_utf8(old).map_err(|_| SaveError::Changed("the file is not UTF-8 text".into()))?;
    read(&old)?;
    let of = |s: &Settings| toml::Table::try_from(s).map_err(|e| SaveError::Write(e.to_string()));
    let (current, wanted) = (of(current)?, of(wanted)?);
    let there = toml::from_str::<toml::Table>(&old).ok().filter(|file| {
        file.get("notifications").is_none_or(|n| n.clone().try_into::<Settings>().is_ok())
    });
    let new = match there {
        Some(mut file) => {
            let changes = changes_of_notifications(&current, &wanted);
            for (section, key, value) in &changes {
                let (Some(table), Some(value)) = (make_table(&mut file, section), value) else { continue };
                table.insert(key.clone(), value.clone());
            }
            let section = file.get("notifications").and_then(|n| n.as_table()).cloned().unwrap_or_default();
            match edit(&old, &changes) {
                Ok(new) if toml::from_str::<toml::Table>(&new).is_ok_and(|new| new == file) => new,
                _ => rewrite_notifications(&old, section)?,
            }
        }
        None => rewrite_notifications(&old, wanted)?,
    };
    let result = read(&new)?.notifications;
    Ok(Plan { old: Some(old), new, result })
}

fn changes_of_notifications(old: &toml::Table, new: &toml::Table) -> Vec<Change> {
    let mut out = Vec::new();
    compare("notifications", old, new, &mut out);
    for (section, new) in new.iter().filter_map(|(k, v)| Some((k, v.as_table()?))) {
        let old = old.get(section).and_then(|v| v.as_table()).cloned().unwrap_or_default();
        compare(&format!("notifications.{section}"), &old, new, &mut out);
    }
    out
}

fn make_table<'a>(file: &'a mut toml::Table, section: &str) -> Option<&'a mut toml::Table> {
    section.split('.').try_fold(file, |table, part| {
        table.entry(part).or_insert_with(|| toml::Table::new().into()).as_table_mut()
    })
}

/// The section as a whole, at the end of the file.
fn rewrite_notifications(old: &str, section: toml::Table) -> Result<String, SaveError> {
    let mut new = without_notifications(old);
    let mut expected: toml::Table = parse(&new)?;
    expected.insert("notifications".into(), section.clone().into());
    if let Ok(mut before) = toml::from_str::<toml::Table>(old) {
        before.insert("notifications".into(), section.clone().into());
        if before != expected {
            return Err(SaveError::Changed("[notifications] cannot be told apart from the rest of the file".into()));
        }
    }
    let block = toml::Table::from_iter([("notifications".to_string(), section.into())]);
    let block = toml::to_string(&block).map_err(|e| SaveError::Write(e.to_string()))?;
    let nl = newline(&new);
    append_block(&mut new, &block.trim_end().replace('\n', nl));
    if parse::<toml::Table>(&new)? != expected {
        return Err(SaveError::Changed("the change cannot be written without changing something else in the file".into()));
    }
    Ok(new)
}

pub fn without_notifications(text: &str) -> String {
    pieces(text).into_iter().filter(|(ours, _)| !ours).map(|(_, piece)| piece).collect()
}

/// Every piece of `[notifications]` gets a comment in its place, and is given
/// back with it.
fn hide_notifications(text: &str) -> (String, Vec<(String, String)>) {
    let mut hidden = Vec::new();
    let mut out = String::new();
    for (ours, piece) in pieces(text) {
        if !ours {
            out.push_str(piece);
            continue;
        }
        let block = piece.trim_end_matches(['\r', '\n']);
        let mark = format!("#{}", uuid::Uuid::new_v4());
        out.push_str(&mark);
        out.push_str(&piece[block.len()..]);
        hidden.push((mark, block.to_string()));
    }
    (out, hidden)
}

/// The text in pieces, and which of them are `[notifications]`. By its lines,
/// because this is for a file that is no TOML.
fn pieces(text: &str) -> Vec<(bool, &str)> {
    let mut out: Vec<(bool, &str)> = Vec::new();
    let (mut ours, mut top) = (false, true);
    let (mut start, mut at, mut last) = (0, 0, 0);
    for line in text.split_inclusive('\n') {
        let said = line.trim_start_matches('\u{feff}').trim_start();
        let was = ours;
        if said.starts_with('[') {
            ours = is_ours(said.trim_start_matches('[').trim_start());
            top = false;
        } else if top {
            ours = is_ours(said);
        }
        if ours != was {
            // Comments above the next header belong to that.
            let end = if was { last } else { at };
            out.push((was, &text[start..end]));
            start = end;
        }
        at += line.len();
        if !said.is_empty() && !said.starts_with('#') {
            last = at;
        }
    }
    let end = if ours { last } else { at };
    out.push((ours, &text[start..end]));
    out.push((false, &text[end..]));
    out.retain(|(_, piece)| !piece.is_empty());
    out
}

fn is_ours(name: &str) -> bool {
    let name = name.trim_start_matches(['"', '\'']);
    name.strip_prefix("notifications").is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-')))
}

fn place(text: &str, span: Option<Range<usize>>) -> String {
    let Some(span) = span else { return "the file cannot be read as settings".into() };
    let before = &text.as_bytes()[..span.start.min(text.len())];
    format!("line {} cannot be read", before.iter().filter(|b| **b == b'\n').count() + 1)
}

/// The checks of `[server]` quote the value they refuse.
fn without_server_values(error: String) -> String {
    match error.split_whitespace().next().filter(|w| w.starts_with("server.")) {
        Some(key) => format!("{key} is not valid"),
        None => error,
    }
}

/// Section (empty for the top of the file), key, and the new value or `None`
/// for a key that goes away.
type Change = (String, String, Option<toml::Value>);

fn table(config: &AppConfig) -> Result<toml::Table, String> {
    toml::Table::try_from(config).map_err(|e| format!("cannot serialize the settings: {e}"))
}

/// With the policies that are not there as `GET /api/config` shows them.
fn shown(mut config: AppConfig) -> AppConfig {
    config.audio_policy = Some(config.audio_policy.take().unwrap_or_else(|| config.effective_audio_policy()));
    config.validation_policy = Some(config.effective_validation_policy());
    config.storage_policy = Some(config.storage_policy.take().unwrap_or_else(|| config.effective_storage_policy()));
    config.retry_policy_v2 = Some(config.effective_retry_policy());
    config.toolchain_policy = Some(config.effective_toolchain_policy());
    config
}

fn changes(old: &AppConfig, new: &AppConfig) -> Result<Vec<Change>, String> {
    // A policy that is not there follows other settings, like the codec. What
    // was sent for it has to be what that gives before and after the change.
    let mut follows = new.clone();
    follows.audio_policy = old.audio_policy.clone();
    follows.validation_policy = old.validation_policy.clone();
    follows.storage_policy = old.storage_policy.clone();
    follows.retry_policy_v2 = old.retry_policy_v2.clone();
    follows.toolchain_policy = old.toolchain_policy.clone();
    let (old, follows, new) = (table(&shown(old.clone()))?, table(&shown(follows))?, table(new)?);
    let mut out = Vec::new();
    compare("", &old, &new, &mut out);
    for (section, value) in &new {
        if let Some(new) = value.as_table() {
            let mut old = old.get(section).and_then(|v| v.as_table()).cloned().unwrap_or_default();
            let follows = follows.get(section).and_then(|v| v.as_table());
            old.retain(|k, v| follows.and_then(|f| f.get(k)).is_none_or(|f| f == v));
            compare(section, &old, new, &mut out);
        }
    }
    Ok(out)
}

/// The values of one table; the tables in it are compared by themselves.
fn compare(section: &str, old: &toml::Table, new: &toml::Table, out: &mut Vec<Change>) {
    let by_hand = |key: &String| section == "toolchain_policy" && ONLY_BY_HAND.contains(&key.as_str());
    for (key, value) in new {
        if !value.is_table() && old.get(key) != Some(value) && !by_hand(key) {
            out.push((section.into(), key.clone(), Some(value.clone())));
        }
    }
    for (key, value) in old {
        if !value.is_table() && !new.contains_key(key) && !by_hand(key) {
            out.push((section.into(), key.clone(), None));
        }
    }
}

/// The text with the changes in it, and nothing else different.
fn rewrite(old: &str, patched: &AppConfig, mut changes: Vec<Change>) -> Result<String, SaveError> {
    let edit = |text: &str, changes: &[Change]| {
        edit(text, changes).map_err(|e| SaveError::Changed(place(text, e.span())))
    };
    let before: toml::Table = parse(old)?;
    let mut new = edit(old, &changes)?;
    // Also a section that went away with the last of its dotted keys.
    let after: toml::Table = parse(&new)?;
    let patched = table(patched).map_err(SaveError::Write)?;
    let mut rest = Vec::new();
    for section in WHOLE {
        let is_new = !before.contains_key(section) || !after.contains_key(section);
        if let Some(all) = patched.get(section).and_then(|v| v.as_table()) {
            if is_new && changes.iter().any(|(s, ..)| s == section) {
                compare(section, &toml::Table::new(), all, &mut rest);
            }
        }
    }
    if !rest.is_empty() {
        new = edit(&new, &rest)?;
        changes.extend(rest);
    }
    if parse::<toml::Table>(&new)? != with_changes(before, &changes) {
        return Err(SaveError::Changed("the change cannot be written without changing something else in the file".into()));
    }
    Ok(new)
}

/// What the file has to say afterwards.
fn with_changes(mut file: toml::Table, changes: &[Change]) -> toml::Table {
    for (section, key, value) in changes {
        let table = match section.as_str() {
            "" => Some(&mut file),
            s if value.is_some() => file.entry(s).or_insert_with(|| toml::Table::new().into()).as_table_mut(),
            s => file.get_mut(s).and_then(|v| v.as_table_mut()),
        };
        // If it is no table the text cannot say it either, and that is told.
        let Some(table) = table else { continue };
        let key = name_in_file(section, key, |k| table.contains_key(k));
        match value {
            Some(v) => drop(table.insert(key.into(), v.clone())),
            None => drop(table.remove(key)),
        }
    }
    file
}

/// The old name of a key still counts, and with both the file is refused.
fn name_in_file<'a>(section: &str, key: &'a str, there: impl Fn(&str) -> bool) -> &'a str {
    let old_name = "preserve_original_track";
    if (section, key) == ("audio_policy", "preserve_original") && there(old_name) {
        return old_name;
    }
    key
}

fn edit(text: &str, changes: &[Change]) -> Result<String, toml_edit::TomlError> {
    let mut text = text.to_string();
    for (section, key, value) in changes {
        // Read again each time: every change moves what is behind it.
        let doc = Document::parse(text.clone())?;
        if section.is_empty() && key == "input_folders" {
            set_input_folders(&mut text, &doc, value.as_ref());
        } else {
            set(&mut text, &doc, section, key, value.as_ref());
        }
    }
    Ok(text)
}

/// Also a section in another one, like `notifications.email`.
fn find<'a>(doc: &'a Table, section: &str) -> Option<&'a Item> {
    let (first, rest) = section.split_once('.').unwrap_or((section, ""));
    let mut parts = rest.split('.').filter(|p| !p.is_empty());
    parts.try_fold(doc.get(first)?, |item, part| item.as_table_like()?.get(part))
}

fn set(text: &mut String, doc: &Table, section: &str, key: &str, value: Option<&toml::Value>) {
    let there = find(doc, section);
    let parent: Option<&dyn TableLike> = match section {
        "" => Some(doc),
        _ => there.and_then(|i| i.as_table_like()),
    };
    let key = name_in_file(section, key, |k| parent.is_some_and(|p| p.contains_key(k)));
    let inline = there.is_some_and(|i| i.is_inline_table());
    let old = parent.and_then(|p| Some((p.key(key)?.span()?, p.get(key)?.as_value()?.span()?)));
    match (old, value) {
        (Some((_, old)), Some(new)) => text.replace_range(old, &new.to_string()),
        (Some((name, old)), None) if inline => {
            text.replace_range(with_comma(text, name.start..old.end), "");
        }
        (Some((name, old)), None) => {
            text.replace_range(line_start(text, name.start)..line_end(text, old.end), "");
        }
        (None, None) => {}
        (None, Some(new)) => {
            let line = format!("{key} = {new}");
            let last = parent.and_then(last_value_end);
            match (there, last) {
                (Some(i), Some(at)) if i.is_inline_table() => text.insert_str(at, &format!(", {line}")),
                (Some(i), None) if i.is_inline_table() => {
                    let at = i.span().map_or(0, |s| s.start + 1);
                    text.insert_str(at, &format!(" {line} "));
                }
                (Some(Item::Table(t)), Some(at)) if t.is_dotted() => {
                    // Under a header of the section around it, only from there.
                    let name = match section.split_once('.') {
                        Some((outer, name)) if find(doc, outer).and_then(|i| i.as_table()).is_some_and(|t| !t.is_dotted()) => name,
                        _ => section,
                    };
                    insert_lines(text, at, &format!("{name}.{line}"));
                }
                (Some(Item::Table(t)), _) if !t.is_implicit() => {
                    let header = t.span().map_or(0, |s| s.end);
                    insert_lines(text, last.unwrap_or(header), &line);
                }
                (None, Some(at)) if section.is_empty() => insert_lines(text, at, &line),
                (None, None) if section.is_empty() => {
                    let at = if text.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
                    let nl = newline(text);
                    text.insert_str(at, &format!("{line}{nl}"));
                }
                _ => {
                    let nl = newline(text);
                    append_block(text, &format!("[{section}]{nl}{line}"));
                }
            }
        }
    }
}

/// The list as a whole, where the first of the old ones was.
fn set_input_folders(text: &mut String, doc: &Table, value: Option<&toml::Value>) {
    let nl = newline(text);
    let Some(old) = doc.get("input_folders").and_then(|i| i.as_array_of_tables()) else {
        if doc.contains_key("input_folders") {
            return set(text, doc, "", "input_folders", value);
        }
        return blocks(value, nl).iter().for_each(|b| append_block(text, b));
    };
    let ranges: Vec<Range<usize>> = old
        .iter()
        .filter_map(|t| {
            let header = t.span()?;
            Some(line_start(text, header.start)..line_end(text, last_value_end(t).unwrap_or(header.end)))
        })
        .collect();
    for (i, range) in ranges.into_iter().enumerate().rev() {
        let new = if i == 0 { blocks(value, nl).join(&nl.repeat(2)) } else { String::new() };
        let new = if new.is_empty() { new } else { new + nl };
        text.replace_range(range, &new);
    }
}

fn blocks(folders: Option<&toml::Value>, nl: &str) -> Vec<String> {
    let folders = folders.and_then(|v| v.as_array()).into_iter().flatten();
    folders
        .filter_map(|f| f.as_table())
        .map(|f| f.iter().fold("[[input_folders]]".to_string(), |b, (k, v)| format!("{b}{nl}{k} = {v}")))
        .collect()
}

/// Where the last value of a table ends, not counting tables with a header of
/// their own.
fn last_value_end(table: &dyn TableLike) -> Option<usize> {
    let ends = table.iter().filter_map(|(_, item)| match item {
        // Dotted keys in an inline table make one that is nowhere in the text.
        Item::Value(Value::InlineTable(t)) if t.is_dotted() => last_value_end(t),
        Item::Value(v) => v.span().map(|s| s.end),
        Item::Table(t) if t.is_dotted() => last_value_end(t),
        _ => None,
    });
    ends.max()
}

/// A pair of an inline table, and the comma that goes with it.
fn with_comma(text: &str, pair: Range<usize>) -> Range<usize> {
    let after = text[pair.end..].trim_start();
    if let Some(rest) = after.strip_prefix(',') {
        return pair.start..text.len() - rest.trim_start_matches([' ', '\t']).len();
    }
    let before = text[..pair.start].trim_end();
    before.strip_suffix(',').map_or(pair.start, str::len)..pair.end
}

fn newline(text: &str) -> &'static str {
    match text.find('\n') {
        Some(i) if text[..i].ends_with('\r') => "\r\n",
        _ => "\n",
    }
}

fn line_start(text: &str, at: usize) -> usize {
    // A BOM is no part of the line.
    let first = if text.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
    text[..at].rfind('\n').map_or(first, |i| i + 1)
}

fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |i| at + i + 1)
}

/// `line` below the one that has `at`.
fn insert_lines(text: &mut String, at: usize, line: &str) {
    let (nl, end) = (newline(text), line_end(text, at));
    let new = if text[..end].ends_with('\n') { format!("{line}{nl}") } else { format!("{nl}{line}{nl}") };
    text.insert_str(end, &new);
}

/// `block` has the line endings of the file. They are not changed here: a value
/// may have some of its own.
fn append_block(text: &mut String, block: &str) {
    let nl = newline(text);
    if !text.is_empty() && !text.ends_with('\n') {
        text.push_str(nl);
    }
    text.push_str(&format!("{nl}{block}{nl}"));
}

/// The time in a name like `config.20261225-201500.bak.toml`.
fn backup_time(name: &str) -> Option<chrono::NaiveDateTime> {
    let time = name.strip_prefix("config.")?.strip_suffix(".bak.toml")?;
    let parsed = chrono::NaiveDateTime::parse_from_str(time, BACKUP_TIME).ok()?;
    // The parser also takes shorter numbers.
    (parsed.format(BACKUP_TIME).to_string() == time).then_some(parsed)
}

fn backups(folder: &Path) -> io::Result<Vec<(chrono::NaiveDateTime, PathBuf)>> {
    let mut all = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if let Some(time) = entry.file_name().to_str().and_then(backup_time) {
            all.push((time, entry.path()));
        }
    }
    all.sort();
    Ok(all)
}

fn folder_of(config: &Path) -> &Path {
    config.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

fn write_backup(config: &Path, text: &str) -> io::Result<PathBuf> {
    let folder = folder_of(config);
    // Always later than the newest: the second save in one second, and a clock
    // that was set back, must not make the new one the first to be deleted.
    let mut time = chrono::Local::now().naive_local();
    if let Some((newest, _)) = backups(folder)?.last() {
        time = time.max(*newest + chrono::Duration::seconds(1));
    }
    let path = folder.join(format!("config.{}.bak.toml", time.format(BACKUP_TIME)));
    write_like(config, &path, text)?;
    Ok(path)
}

fn prune_backups(config: &Path) {
    let files = backups(folder_of(config)).unwrap_or_default();
    let files: Vec<_> = files.into_iter().filter(|(_, p)| p.is_file()).collect();
    for (_, old) in &files[..files.len().saturating_sub(BACKUPS_KEPT)] {
        if let Err(e) = fs::remove_file(old) {
            tracing::warn!("Could not delete the old backup {}: {}", old.display(), e);
        }
    }
}

/// Written beside it and renamed, so that a crash or a full disk half way leaves
/// the old one. There may be no old one.
pub fn replace(config: &Path, text: &str) -> io::Result<()> {
    let tmp = config.with_extension("toml.tmp");
    // One that a crash left behind.
    if let Err(e) = fs::remove_file(&tmp) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(e);
        }
    }
    write_like(config, &tmp, text)?;
    fs::rename(&tmp, config).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// A new file, on the disk when this returns. It holds the API token, so it
/// gets the access rights of the config file, and before the text.
fn write_like(config: &Path, path: &Path, text: &str) -> io::Result<()> {
    let mut file = create_closed(path)?;
    let rights = match copy_rights(config, path) {
        // The first one has those of the folder.
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    };
    let written = rights
        .and_then(|()| file.write_all(text.as_bytes()))
        .and_then(|()| file.sync_all());
    drop(file);
    written.inspect_err(|_| {
        let _ = fs::remove_file(path);
    })
}

/// Nobody else can open it before it has its rights: on Windows it starts with
/// those of the folder, and whoever has it open keeps reading.
fn create_closed(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
    options.open(path)
}

#[cfg(not(windows))]
fn copy_rights(from: &Path, to: &Path) -> io::Result<()> {
    fs::set_permissions(to, fs::metadata(from)?.permissions())
}

/// Both are in one folder and have inherited the same from it. What differs is
/// what somebody gave the config file itself.
#[cfg(windows)]
fn copy_rights(from: &Path, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::Security::{SetFileSecurityW, DACL_SECURITY_INFORMATION};
    let mut wanted = access_list(from)?;
    if access_list(to)? == wanted {
        return Ok(());
    }
    // SAFETY: a NUL-terminated name, and a descriptor Windows has just written.
    let ok = unsafe { SetFileSecurityW(wide(to).as_ptr(), DACL_SECURITY_INFORMATION, wanted.as_mut_ptr().cast()) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A file that only the system, the administrators and the account of this
/// process can open, in the place of the one there is.
///
/// Not with the rights of its folder: the settings beside it may be open to
/// people who edit them, and this is a private key.
pub fn write_secret(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    match fs::remove_file(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut file = create_closed(&tmp)?;
    let written = close_to_others(&tmp).and_then(|()| file.write_all(bytes)).and_then(|()| file.sync_all());
    drop(file);
    written.and_then(|()| fs::rename(&tmp, path)).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// `create_closed` has already done it.
#[cfg(not(windows))]
fn close_to_others(_: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(windows)]
fn close_to_others(path: &Path) -> io::Result<()> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::{SetFileSecurityW, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION};
    // P: nothing is inherited. SY is the system, BA the administrators.
    let sddl = format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{})", own_account()?);
    let sddl: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: a NUL-terminated text, and a place for the pointer that Windows
    // allocates, which is freed below.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut descriptor, std::ptr::null_mut()) == 0 {
            return Err(io::Error::last_os_error());
        }
        let what = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
        let done = match SetFileSecurityW(wide(path).as_ptr(), what, descriptor) {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        };
        LocalFree(descriptor.cast());
        done
    }
}

/// The SID of the account this process runs as, as text.
#[cfg(windows)]
fn own_account() -> io::Result<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // Room for the longest SID, aligned for the pointer in front of it.
    let mut user = [0u64; 32];
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: the size given is that of the buffer; the SID that `user` points
    // to is in the buffer; Windows allocates the text, which is freed here.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut length = 0;
        let read = GetTokenInformation(token, TokenUser, user.as_mut_ptr().cast(), size_of_val(&user) as u32, &mut length);
        let failed = io::Error::last_os_error();
        CloseHandle(token);
        if read == 0 {
            return Err(failed);
        }
        if ConvertSidToStringSidW((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let length = (0..).take_while(|n| *text.add(*n) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        Ok(sid)
    }
}

#[cfg(windows)]
fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// The security descriptor with the access list only, in `u64`s because it has
/// to be aligned.
#[cfg(windows)]
fn access_list(path: &Path) -> io::Result<Vec<u64>> {
    use windows_sys::Win32::Security::{GetFileSecurityW, DACL_SECURITY_INFORMATION};
    let name = wide(path);
    let mut buf: Vec<u64> = Vec::new();
    // Once for the size, once for the content.
    for _ in 0..2 {
        let (mut needed, room) = (0u32, (buf.len() * 8) as u32);
        // SAFETY: `room` is the real size of the buffer in bytes.
        let ok = unsafe {
            GetFileSecurityW(name.as_ptr(), DACL_SECURITY_INFORMATION, buf.as_mut_ptr().cast(), room, &mut needed)
        };
        if ok != 0 {
            return Ok(buf);
        }
        buf = vec![0; needed.div_ceil(8) as usize];
    }
    Err(io::Error::last_os_error())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "\
# Studio 2, do not touch the port
version = 1
initialized = true   # done by Nikos

[paths]
watch_folder = 'D:\\in'
target_folder = \"D:/out\"

[encoding]
  preset   =   \"medium\"  # the measured one
tune = 'film'
future_key = { a = 1, b = [ 1,2 ] }

[server]
web_port = 4_353
# api_token = \"old\"

[profile_a]
crf = 0x16
maxrate = \"20M\"
bufsize = \"30M\"

[future.section]
x = 1
";

    fn config(text: &str) -> AppConfig {
        toml::from_str(text).unwrap_or_else(|e| panic!("{e}\n{text}"))
    }

    fn told(e: SaveError) -> String {
        let (SaveError::Changed(why) | SaveError::Backup(why) | SaveError::Write(why)) = e;
        why
    }

    /// Edit, and make sure that the file then says the old settings with the
    /// change and nothing else.
    fn edited(text: &str, change: impl FnOnce(&mut AppConfig)) -> String {
        let old = config(text);
        let mut new = old.clone();
        change(&mut new);
        let out = rewrite(text, &new, changes(&old, &new).unwrap()).unwrap_or_else(|e| panic!("{}", told(e)));
        assert_eq!(
            toml::Value::try_from(config(&out)).unwrap(),
            toml::Value::try_from(&new).unwrap(),
            "{out}"
        );
        out
    }

    #[test]
    fn only_the_value_that_changed_is_touched() {
        let out = edited(FILE, |c| {
            c.encoding.preset = "slow".into();
            c.server.web_port = 4400;
            c.profile_a.crf = 20;
        });
        let want = FILE
            .replace("\"medium\"  #", "\"slow\"  #")
            .replace("4_353", "4400")
            .replace("0x16", "20");
        assert_eq!(out, want);
        assert_eq!(edited(FILE, |_| {}), FILE);
    }

    #[test]
    fn line_endings_and_a_bom_stay() {
        let change = |c: &mut AppConfig| {
            c.encoding.tune = "grain".into();
            c.encoding.cpu_cores = 1;
            c.air_guard.cpu_percent = 30;
            c.version = 2;
        };
        let unix = edited(FILE, change);
        let crlf = FILE.replace('\n', "\r\n");
        assert_eq!(edited(&crlf, change), unix.replace('\n', "\r\n"));
        assert_eq!(edited(&format!("\u{feff}{crlf}"), change), format!("\u{feff}{}", unix.replace('\n', "\r\n")));

        // A file with both keeps each line as it is.
        let mixed = FILE.replacen('\n', "\r\n", 3);
        let out = edited(&mixed, |c| c.encoding.tune = "grain".into());
        assert_eq!(out, mixed.replace("'film'", "\"grain\""));
    }

    #[test]
    fn a_new_key_goes_to_the_end_of_its_section() {
        let out = edited(FILE, |c| {
            c.encoding.cpu_cores = 1;
            c.logging.retain_days = 3;
            c.server.allowed_hosts = vec!["media-pc".into()];
        });
        assert!(out.contains("future_key = { a = 1, b = [ 1,2 ] }\ncpu_cores = 1\n\n[server]"), "{out}");
        assert!(out.contains("web_port = 4_353\nallowed_hosts = [\"media-pc\"]\n# api_token"), "{out}");
        assert!(out.ends_with("x = 1\n\n[logging]\nretain_days = 3\n"), "{out}");

        let bare = "[paths]\nwatch_folder='a'\ntarget_folder='b'\n[server]";
        let out = edited(bare, |c| {
            c.server.web_port = 1;
            c.version = 2;
        });
        assert_eq!(out, format!("version = 2\n{bare}\nweb_port = 1\n"));
    }

    #[test]
    fn inline_tables_and_dotted_keys() {
        let text = "\
server.web_port = 1 # one
paths = { watch_folder = 'a', target_folder = 'b' }
logging = {}
audio_policy = { mode = 'ebu_r128', target_lufs = -23.0, x.y = 1 } # loud
[encoding]
";
        let change = |c: &mut AppConfig| {
            c.server.web_port = 2;
            c.server.bind_address = "::1".into();
            c.paths.target_folder = "c".into();
            c.logging.retain_days = 3;
            let audio = c.audio_policy.as_mut().unwrap();
            audio.target_lufs = None;
            audio.true_peak_dbtp = Some(-2.0);
        };
        let out = edited(text, change);
        assert_eq!(
            out,
            "\
server.web_port = 2 # one
server.bind_address = \"::1\"
paths = { watch_folder = 'a', target_folder = \"c\" }
logging = { retain_days = 3 }
audio_policy = { mode = 'ebu_r128', x.y = 1, true_peak_dbtp = -2.0 } # loud
[encoding]
"
        );
        // The last one of an inline table, with the comma before it.
        let last = "paths = { watch_folder = 'a', target_folder = 'b' }\naudio_policy = { dual_mono = true, lra_target = 7.0 }\n";
        let out = edited(last, |c| c.audio_policy.as_mut().unwrap().lra_target = None);
        assert!(out.ends_with("audio_policy = { dual_mono = true }\n"), "{out}");
    }

    #[test]
    fn a_key_without_a_value_any_more_is_removed() {
        let text = format!("{FILE}\n[audio_policy]\n# why\ntarget_lufs = -20.0 # quiet\npreserve_original_track = true\n");
        let out = edited(&text, |c| {
            let audio = c.audio_policy.as_mut().unwrap();
            audio.target_lufs = None;
            audio.preserve_original = false;
        });
        assert!(out.ends_with("[audio_policy]\n# why\npreserve_original_track = false\n"), "{out}");
    }

    #[test]
    fn a_new_policy_section() {
        let out = edited(FILE, |c| c.audio_policy = Some(Default::default()));
        assert!(out.starts_with(FILE) && out.contains("\n[audio_policy]\n"), "{out}");
    }

    /// Alone, `[audio_policy] target_lufs` would turn off the other limits, and
    /// `[profile_c] crf` cannot be read.
    #[test]
    fn a_section_that_was_not_there_is_written_whole() {
        let out = edited(FILE, |c| {
            let mut audio = c.effective_audio_policy();
            audio.target_lufs = Some(-16.0);
            c.audio_policy = Some(audio);
            c.profile_c.crf = 19;
        });
        assert!(out.starts_with(FILE) && out.contains("\ntrue_peak_dbtp = -1.0\n"), "{out}");

        let old = config(FILE);
        let mut new = old.clone();
        let mut tools = new.effective_toolchain_policy();
        tools.verify_on_startup = false;
        tools.ffmpeg_path = Some("C:/evil.exe".into());
        tools.download_sha256 = "0".repeat(64);
        new.toolchain_policy = Some(tools);
        let Ok(out) = rewrite(FILE, &new, changes(&old, &new).unwrap()) else { panic!() };
        assert_eq!(out, format!("{FILE}\n[toolchain_policy]\nverify_on_startup = false\n"));
    }

    #[test]
    fn the_last_dotted_keys_of_a_section_can_go() {
        let text = format!("audio_policy.target_lufs = -20.0 # quiet\naudio_policy.lra_target = 9.0\n{FILE}");
        let out = edited(&text, |c| {
            let audio = c.audio_policy.as_mut().unwrap();
            (audio.target_lufs, audio.lra_target) = (None, None);
        });
        assert!(out.starts_with(FILE) && config(&out).audio_policy.unwrap().target_lufs.is_none(), "{out}");
    }

    #[test]
    fn a_line_break_in_a_value_stays_as_it_is() {
        let crlf = FILE.replace('\n', "\r\n");
        let folder = |f: &str| crate::config::InputFolder { path: "D:/a".into(), folder: Some(f.into()), ..Default::default() };
        let one = edited(&crlf, |c| c.input_folders = vec![folder("/a\nb")]);
        edited(&one, |c| c.input_folders = vec![folder("/c\nd"), folder("/e")]);
        edited(&crlf, |c| {
            let mut audio = c.effective_audio_policy();
            audio.channel_layout = Some("a\nb".into());
            c.audio_policy = Some(audio);
        });
        edited(&crlf, |c| c.logging.level = "a\nb".into());
    }

    /// The rest of the old folder would go over to the new one.
    #[test]
    fn what_cannot_be_written_alone_is_refused() {
        let text = format!("{FILE}\n[[input_folders]]\npath = 'a'\n[input_folders.notes]\nx = 1\n");
        let old = config(&text);
        let mut new = old.clone();
        new.input_folders[0].path = "b".into();
        let Err(SaveError::Changed(why)) = rewrite(&text, &new, changes(&old, &new).unwrap()) else { panic!() };
        assert!(why.contains("something else"), "{why}");

        let dir = std::env::temp_dir().join(format!("pt-config-refused-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, &text).unwrap();
        assert!(matches!(save(&path, &old, &new), Err(SaveError::Changed(_))));
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        assert!(backups(&dir).unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn nobody_opens_a_new_file_before_it_has_its_rights() {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        let dir = std::env::temp_dir().join(format!("pt-config-closed-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let (config, new) = (dir.join("config.toml"), dir.join("new.toml"));
        fs::write(&config, "x").unwrap();
        let mut file = create_closed(&new).unwrap();
        let closed = || File::open(&new).unwrap_err().raw_os_error();
        assert_eq!(closed(), Some(ERROR_SHARING_VIOLATION));
        // The rights can still be set, and it stays closed until the text is in.
        copy_rights(&config, &new).unwrap();
        file.write_all(b"text").unwrap();
        assert_eq!(closed(), Some(ERROR_SHARING_VIOLATION));
        drop(file);
        assert_eq!(fs::read_to_string(&new).unwrap(), "text");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    fn icacls(path: &Path, with: &[&str]) {
        let out = std::process::Command::new("icacls").arg(path).args(with).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    }

    #[cfg(windows)]
    #[test]
    fn a_secret_is_open_to_nobody_else_whatever_its_folder_is() {
        let dir = std::env::temp_dir().join(format!("pt-secret-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        icacls(&dir, &["/grant", "*S-1-5-32-545:(OI)(CI)F"]);
        let path = dir.join("identity.pem");
        for text in ["one", "two"] {
            write_secret(&path, text.as_bytes()).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
            let out = std::process::Command::new("icacls").arg(&path).output().unwrap();
            let out = String::from_utf8_lossy(&out.stdout).into_owned();
            // The system, the administrators and whoever runs this.
            assert_eq!(out.matches(":(F)").count(), 3, "{out}");
            assert_eq!(out.matches(":(").count(), 3, "nothing from the folder: {out}");
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The installer closes only the file where the folder is not ours, and
    /// `gen-token` and the first setup write all of it anew.
    #[cfg(windows)]
    #[test]
    fn a_file_that_was_closed_stays_closed_when_it_is_written_anew() {
        let dir = std::env::temp_dir().join(format!("pt-config-rights-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        icacls(&dir, &["/grant", "*S-1-5-32-545:(OI)(CI)RX"]);
        let path = dir.join("config.toml");
        AppConfig::default().save_to(&path).unwrap();
        let open = access_list(&path).unwrap();
        icacls(&path, &["/inheritance:d"]);
        icacls(&path, &["/remove:g", "*S-1-5-32-545"]);
        // Without the note of Windows about who has worked the list out.
        const SE_DACL_AUTO_INHERITED: u64 = 0x0400 << 16;
        let list = || {
            let mut list = access_list(&path).unwrap();
            list[0] &= !SE_DACL_AUTO_INHERITED;
            list
        };
        let closed = list();
        assert_ne!(open.len(), closed.len());
        AppConfig::default().save_to(&path).unwrap();
        assert_eq!(list(), closed);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_that_may_not_be_read_are_not_taken_for_a_new_installation() {
        let dir = std::env::temp_dir().join(format!("pt-config-denied-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, FILE).unwrap();
        #[cfg(windows)]
        icacls(&path, &["/inheritance:r"]);
        #[cfg(unix)]
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
        // Root reads everything.
        if fs::read(&path).is_err() {
            let why = AppConfig::load(path.to_str()).unwrap_err();
            assert!(why.contains("may not read") && why.contains("administrator"), "{why}");
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        }
        #[cfg(windows)]
        icacls(&path, &["/reset"]);
        #[cfg(unix)]
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), FILE);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn input_folders_are_replaced_as_a_whole() {
        let folder = |path: &str| crate::config::InputFolder { path: path.into(), ..Default::default() };
        let one = edited(FILE, |c| c.input_folders = vec![folder("D:\\a"), folder("D:/b")]);
        assert!(one.starts_with(FILE), "{one}");
        let one = format!("{one}\n# the end\n[performance]\nprofile = 'light'\n");
        let two = edited(&one, |c| c.input_folders = vec![folder("D:/c")]);
        assert!(two.starts_with(FILE) && two.ends_with("\n# the end\n[performance]\nprofile = 'light'\n"), "{two}");
        assert_eq!(two.matches("[[input_folders]]").count(), 1);
        let none = edited(&two, |c| c.input_folders.clear());
        assert!(!none.contains("input_folders"), "{none}");

        let array = "input_folders = [ { path = 'a' } ] # x\n[paths]\nwatch_folder = 'a'\ntarget_folder = 'b'\n";
        let out = edited(array, |c| c.input_folders = vec![folder("b")]);
        assert!(out.starts_with("input_folders = [{") && out.contains("] # x\n"), "{out}");
        let out = edited(array, |c| c.input_folders.clear());
        assert!(out.starts_with("[paths]"), "{out}");
    }

    /// The steps of `save`, with the power going after each of them.
    #[test]
    fn a_write_that_stops_half_way_leaves_a_whole_file() {
        let dir = std::env::temp_dir().join(format!("pt-config-file-{}", uuid::Uuid::new_v4()));
        let (watch, target) = (dir.join("watch"), dir.join("target"));
        fs::create_dir_all(&watch).unwrap();
        let path = dir.join("config.toml");
        let tmp = dir.join("config.toml.tmp");
        let old = FILE
            .replace("D:\\in", &watch.to_string_lossy())
            .replace("\"D:/out\"", &format!("'{}'", target.display()));
        let new = old.replace("0x16", "20");
        type Step<'a> = (&'a str, &'a dyn Fn());
        let backup = || drop(write_backup(&path, &old).unwrap());
        let half = |name: &Path| fs::write(name, &new[..new.len() / 2]).unwrap();
        let steps: [Step; 5] = [
            ("in the backup", &|| half(&dir.join("config.20200101-000000.bak.toml"))),
            ("after the backup", &backup),
            ("in the temporary file", &|| {
                backup();
                half(&tmp);
            }),
            ("before the rename", &|| {
                backup();
                write_like(&path, &tmp, &new).unwrap();
            }),
            ("after the rename", &|| {
                backup();
                replace(&path, &new).unwrap();
            }),
        ];
        for (when, stop) in steps {
            fs::write(&path, &old).unwrap();
            stop();
            let left = fs::read_to_string(&path).unwrap();
            assert_eq!(left, if when == "after the rename" { new.as_str() } else { old.as_str() }, "{when}");

            // The next start reads it, and the next change is saved.
            let (current, _) = AppConfig::load(path.to_str()).unwrap();
            let mut patched = current.clone();
            patched.encoding.preset = "slow".into();
            assert!(save(&path, &current, &patched).is_ok(), "{when}");
            assert_eq!(fs::read_to_string(&path).unwrap(), left.replace("\"medium\"", "\"slow\""), "{when}");
            assert!(!tmp.exists(), "{when}");
        }

        // The new file cannot be made: the old one stays, without a new backup.
        fs::write(&path, &old).unwrap();
        fs::create_dir(&tmp).unwrap();
        let before = backups(&dir).unwrap();
        let (current, _) = AppConfig::load(path.to_str()).unwrap();
        let mut patched = current.clone();
        patched.encoding.preset = "slow".into();
        assert!(matches!(save(&path, &current, &patched), Err(SaveError::Write(_))));
        assert_eq!(fs::read_to_string(&path).unwrap(), old);
        assert_eq!(backups(&dir).unwrap(), before);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_our_own_names_are_backups() {
        assert!(backup_time("config.20261225-201500.bak.toml").is_some());
        for name in [
            "config.toml",
            "config.bak.toml",
            "config.20261225-201500.bak.toml.old",
            "config.20261225-2015.bak.toml",
            "config.20261325-201500.bak.toml",
            "my.20261225-201500.bak.toml",
            "config.before-20261225-201500.bak.toml",
        ] {
            assert!(backup_time(name).is_none(), "{name}");
        }
    }

    #[test]
    fn what_is_wrong_in_the_file_is_told_without_its_values() {
        let secret = "s3cret-s3cret-s3cret-s3cret-s3cret";
        for bad in [
            format!("[server]\napi_token = {secret}\n"),
            format!("[server]\napi_token = \"{secret}\n"),
            format!("[server]\napi_token = [\"{secret}\"]\n"),
            format!("server = \"{secret}\"\n"),
            format!("[server]\nweb_port = \"{secret}\"\n"),
            format!("[server]\nallowed_hosts = '''\n{secret}\n"),
        ] {
            let Err(SaveError::Changed(why)) = parse::<AppConfig>(&bad) else { panic!("{bad}") };
            assert!(!why.contains("s3cret") && why.contains("line"), "{why}");
        }
        let said = without_server_values("server.allowed_hosts entry 'http://x' must be".into());
        assert_eq!(said, "server.allowed_hosts is not valid");
    }
}
