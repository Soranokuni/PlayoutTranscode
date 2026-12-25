//! Looks once a minute at what nobody reports: the room on the disk, the
//! folders, and an ingest that is not running although nobody stopped it.

use super::settings::Settings;
use super::text::Item;
use super::{now, Channel, Inner, Kind};
use crate::disk::{self, Space};
use crate::overview::{self, Asked};
use crate::service_handle::{ServiceHandle, StartBlock};
use crate::{config::AppConfig, db};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;

/// Whether a folder answers, and the room on its disk if that is known. Runs on
/// a thread that may hang.
pub type Room = fn(&Path) -> (bool, Option<Space>);

pub fn real_room(folder: &Path) -> (bool, Option<Space>) {
    (folder.is_dir(), disk::space(folder))
}

/// What was told and is not over yet, over a restart too.
const META_TOLD: &str = "notices_not_over";
const LOW_SPACE: &str = "low_space";

#[derive(Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Told {
    keys: BTreeSet<String>,
    /// Who was on then. One that is turned on later has heard of none of it.
    by: BTreeSet<String>,
}

fn who_is_on(s: &Settings) -> BTreeSet<String> {
    let log = s.event_log.then_some("event_log");
    Channel::ALL.into_iter().filter(|c| c.is_on(s)).map(Channel::as_str).chain(log).map(str::to_string).collect()
}

/// The page counts in these.
const GB: u64 = 1_000_000_000;

pub(super) async fn watch(inner: Arc<Inner>, handle: ServiceHandle, room: Room, tx: mpsc::Sender<Item>) {
    let mut told: Told = match db::meta_get(&inner.pool, META_TOLD).await {
        Ok(saved) => saved.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        Err(e) => {
            tracing::error!("Could not read which problems were told: {}", e);
            Told::default()
        }
    };
    let asked = Arc::<Asked>::default();
    let mut away = HashMap::new();
    let mut last_space: Option<Instant> = None;
    loop {
        tokio::time::sleep(inner.times.look).await;
        let config = inner.config.lock().clone();
        let before = told.clone();
        let mut news = Vec::new();
        match config.notifications.active() {
            None => told = Told::default(),
            Some(s) => {
                let on = who_is_on(s);
                if !on.is_subset(&told.by) {
                    told.keys.clear();
                    last_space = None;
                }
                told.by = on;
                let told = &mut told.keys;
                let target = config.paths.target_folder.trim();
                let (there, space) = match target {
                    "" => (true, None),
                    _ => overview::room(&asked, target, room).await,
                };
                if last_space.is_none_or(|t| t.elapsed() >= inner.times.space) {
                    last_space = Some(Instant::now());
                    news.extend(low_space(s, space, told).map(|reason| (Kind::LowSpace, LOW_SPACE.to_string(), reason)));
                }
                let bad = trouble(&config, &handle, there, told);
                away.retain(|key, _| bad.iter().any(|(k, _)| k == key));
                for (key, reason) in bad {
                    let long = !key.starts_with("folder:")
                        || away.entry(key.clone()).or_insert_with(Instant::now).elapsed() >= inner.times.away;
                    if s.events.stopped && long && told.insert(key.clone()) {
                        news.push((Kind::Stopped, key, reason.to_string()));
                    }
                }
                // Turned on again, what is wrong then is news.
                told.retain(|k| if k == LOW_SPACE { s.events.low_space } else { s.events.stopped });
            }
        }
        for (kind, key, reason) in news {
            let at = now();
            // The next time it is another one.
            let item = Item { kind, key: format!("{key}@{at}"), name: String::new(), reason, at };
            if tx.send(item).await.is_err() {
                return;
            }
        }
        if told != before {
            let saved = serde_json::to_string(&told).unwrap_or_default();
            if let Err(e) = db::meta_set(&inner.pool, META_TOLD, &saved).await {
                tracing::error!("Could not write down which problems were told: {}", e);
            }
        }
    }
}

/// Said once, and again only after there was clearly more room.
fn low_space(s: &Settings, space: Option<Space>, told: &mut BTreeSet<String>) -> Option<String> {
    let (free, limit) = (space?.free_bytes, s.low_space_gb * GB);
    if free > limit + limit / 10 || limit == 0 {
        told.remove(LOW_SPACE);
    }
    if !s.events.low_space || free >= limit || !told.insert(LOW_SPACE.into()) {
        return None;
    }
    Some(format!("low_space:{}:{}", free / GB, s.low_space_gb))
}

/// What is wrong now, by key and reason. What works again leaves `told`.
fn trouble(config: &AppConfig, handle: &ServiceHandle, target_there: bool, told: &mut BTreeSet<String>) -> Vec<(String, &'static str)> {
    // Before the setup nothing is missing.
    if !config.initialized {
        return Vec::new();
    }
    let mut bad = Vec::new();
    let target = format!("folder:target:{}", config.paths.target_folder.trim());
    if target_there {
        told.remove(&target);
    } else {
        bad.push((target, "folder_target"));
    }
    let watch = |folder: &str| format!("folder:watch:{folder}");
    if handle.died() {
        bad.push(("died".into(), "died"));
    } else if handle.is_running() {
        let missing = handle.missing_folders.lock().clone();
        let still: BTreeSet<_> = missing.iter().map(|f| watch(f)).collect();
        told.retain(|k| k != "died" && k != "start" && (!k.starts_with("folder:watch:") || still.contains(k)));
        bad.extend(still.into_iter().map(|k| (k, "folder_watch")));
    } else {
        match handle.start_block() {
            None => {}
            Some(StartBlock::Folder) if target_there => {
                bad.push((watch(&config.paths.watch_folder), "folder_watch"));
            }
            // Told as the folder that it is.
            Some(StartBlock::Folder) => {}
            Some(StartBlock::Settings) => bad.push(("start".into(), "start_settings")),
            Some(StartBlock::Toolchain) => bad.push(("start".into(), "start_toolchain")),
            Some(StartBlock::Other) => bad.push(("start".into(), "start_other")),
        }
    }
    bad
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_space_is_said_again_only_after_it_was_clearly_over() {
        let s = Settings { low_space_gb: 100, ..Settings::default() };
        let mut told = BTreeSet::new();
        let mut look = |gb: u64| low_space(&s, Some(Space { free_bytes: gb * GB, total_bytes: 1000 * GB }), &mut told).is_some();
        let said: Vec<_> = [150, 99, 98, 105, 99, 110, 90, 111, 100, 99].into_iter().map(&mut look).collect();
        assert_eq!(said, [false, true, false, false, false, false, false, false, false, true]);
        assert_eq!(low_space(&s, None, &mut told), None, "nobody knows");
    }

    #[test]
    fn a_stop_by_a_person_is_no_trouble_and_a_dead_loop_is_one() {
        let mut config = AppConfig::default();
        config.initialized = true;
        let handle = ServiceHandle::new();
        let mut told = BTreeSet::new();
        let of = |handle: &ServiceHandle, told: &mut BTreeSet<String>| -> Vec<&str> {
            trouble(&config, handle, true, told).into_iter().map(|(_, reason)| reason).collect()
        };
        assert!(of(&handle, &mut told).is_empty(), "never started");
        handle.run_a_dead_loop();
        assert_eq!(of(&handle, &mut told), ["died"]);
        crate::service_handle::stop_processing(&handle);
        assert!(crate::service_handle::wait_until_stopped(&handle, std::time::Duration::from_secs(5)));
        assert!(of(&handle, &mut told).is_empty(), "stopped");
        handle.record_start_failure(StartBlock::Toolchain, "no ffmpeg");
        assert_eq!(of(&handle, &mut told), ["start_toolchain"]);
        told.insert("start".into());
        handle.run_nothing();
        handle.missing_folders.lock().insert("D:/in".into());
        assert_eq!(of(&handle, &mut told), ["folder_watch"]);
        assert!(told.is_empty(), "it works again");
    }
}
