//! Memory's day-by-day counts for the memory page, as Magpie keeps them in
//! memory-stats.json: counts only, never a memory's text, query, project or
//! session.
//!
//! What is counted, each on the local day it happens:
//!
//! - created: a memory added, by its origin (user, agent, inferred,
//!   imported). The same text saved again is an update, and so is a tidy merge.
//! - updated: a memory's text, kind, scope, why, tags or pin changed; the same
//!   text saved again; a tidy merge or a promotion to global.
//! - cleaned: a memory leaving use, by who did it: tidy, expiry, you (the
//!   memory page), agent (memory_forget).
//! - searches, found, recalled: an agent's memory_search with words, the ones
//!   that returned a memory, and the memories returned. The memory page's own
//!   search box isn't counted.
use std::{collections::BTreeMap, fs, path::Path};

use chrono::{Duration, NaiveDate};
use serde::{Deserialize, Serialize};

use super::{Result, err, read_json, write_json};

/// How many days of counts are kept.
const KEEP_DAYS: i64 = 400;

pub(crate) const BY_TIDY: &str = "tidy";
pub(crate) const BY_EXPIRY: &str = "expiry";
pub(crate) const BY_YOU: &str = "you";
pub(crate) const BY_AGENT: &str = "agent";

fn zero(value: &u64) -> bool {
    *value == 0
}

/// One day's counts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Day {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub created: BTreeMap<String, u64>,
    #[serde(skip_serializing_if = "zero")]
    pub updated: u64,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub cleaned: BTreeMap<String, u64>,
    #[serde(skip_serializing_if = "zero")]
    pub searches: u64,
    #[serde(skip_serializing_if = "zero")]
    pub found: u64,
    #[serde(skip_serializing_if = "zero")]
    pub recalled: u64,
}

impl Day {
    pub(crate) fn empty(&self) -> bool {
        self.created.is_empty() && self.updated == 0 && self.cleaned.is_empty() && self.searches == 0
    }

    pub(crate) fn created(&mut self, origin: &str) {
        *self.created.entry(origin.into()).or_default() += 1;
    }

    pub(crate) fn cleaned(&mut self, by: &str) {
        *self.cleaned.entry(by.into()).or_default() += 1;
    }

    fn add(&mut self, other: &Day) {
        for (origin, count) in &other.created {
            *self.created.entry(origin.clone()).or_default() += count;
        }
        for (by, count) in &other.cleaned {
            *self.cleaned.entry(by.clone()).or_default() += count;
        }
        self.updated += other.updated;
        self.searches += other.searches;
        self.found += other.found;
        self.recalled += other.recalled;
    }

    pub(crate) fn created_total(&self) -> u64 {
        self.created.values().sum()
    }

    pub(crate) fn cleaned_total(&self) -> u64 {
        self.cleaned.values().sum()
    }
}

#[derive(Default, Serialize, Deserialize)]
struct StatsFile {
    version: u32,
    /// The first day anything was counted: days before it take their
    /// created counts from the memory files' own dates.
    since: String,
    days: BTreeMap<String, Day>,
}

/// The counts Peregrine kept before they followed Magpie's.
#[derive(Default, Deserialize)]
#[serde(default)]
struct OldDay {
    added: u64,
    updated: u64,
    tidied: u64,
    searches: u64,
    hits: u64,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Stored {
    Current(StatsFile),
    Old(BTreeMap<String, OldDay>),
}

fn path(root: &Path) -> std::path::PathBuf {
    root.join("memory/stats.json")
}

/// The counts on disk: none when there are none yet, an error when the file
/// can't be read, so it is never written over.
fn read(root: &Path) -> Result<StatsFile> {
    let stored = read_json::<Stored>(&path(root))?;
    Ok(match stored {
        None => StatsFile { version: 2, ..Default::default() },
        Some(Stored::Current(file)) => file,
        Some(Stored::Old(days)) => StatsFile {
            version: 2,
            since: days.keys().next().cloned().unwrap_or_default(),
            days: days
                .into_iter()
                .map(|(date, old)| {
                    let mut day = Day {
                        updated: old.updated,
                        searches: old.searches,
                        found: old.hits,
                        recalled: old.hits,
                        ..Day::default()
                    };
                    if old.added > 0 {
                        day.created.insert("user".into(), old.added);
                    }
                    if old.tidied > 0 {
                        day.cleaned.insert(BY_TIDY.into(), old.tidied);
                    }
                    (date, day)
                })
                .collect(),
        },
    })
}

fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

/// Adds `day` to today's counts. A count that can't be written is let go: it
/// is never worth failing what was counted.
pub(crate) fn count(root: &Path, day: &Day) {
    if day.empty() {
        return;
    }
    if let Err(error) = add_on(root, today(), day) {
        log::debug!("memory counters were not saved: {error}");
    }
}

fn add_on(root: &Path, date: NaiveDate, day: &Day) -> Result<()> {
    let dir = root.join("memory");
    fs::create_dir_all(&dir).map_err(err)?;
    // The desktop and each headless MCP bridge are independent processes.
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("stats.lock"))
        .map_err(err)?;
    lock.lock().map_err(err)?;
    let mut file = read(root)?;
    let key = date.to_string();
    if file.since.is_empty() {
        file.since = key.clone();
    }
    file.version = 2;
    file.days.entry(key).or_default().add(day);
    let cut = (date - Duration::days(KEEP_DAYS)).to_string();
    file.days.retain(|key, _| *key >= cut);
    write_json(&path(root), &file)
}

/// One day of a report.
pub(crate) struct StatDay {
    pub date: NaiveDate,
    pub day: Day,
}

/// The last `n` days' counts, oldest first and today last. Days before
/// counting started take their created counts from when each memory was made.
pub(crate) fn report(root: &Path, n: usize, made: &[(u64, &str)]) -> Result<Vec<StatDay>> {
    let file = read(root)?;
    let end = today();
    let mut backfilled = BTreeMap::<String, Day>::new();
    for (created, origin) in made {
        let Some(at) = chrono::DateTime::from_timestamp_millis(*created as i64) else {
            continue;
        };
        let date = at.with_timezone(&chrono::Local).date_naive().to_string();
        if file.since.is_empty() || date < file.since {
            backfilled.entry(date).or_default().created(origin);
        }
    }
    Ok((0..n)
        .rev()
        .map(|back| {
            let date = end - Duration::days(back as i64);
            let key = date.to_string();
            let day = if !file.since.is_empty() && key >= file.since {
                file.days.get(&key).cloned().unwrap_or_default()
            } else {
                backfilled.remove(&key).unwrap_or_default()
            };
            StatDay { date, day }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_concurrent_writes_and_does_not_reset_corrupt_stats() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let old = today() - Duration::days(KEEP_DAYS + 5);
        add_on(root, old, &Day { updated: 1, ..Day::default() }).unwrap();
        let search = Day { searches: 1, found: 1, recalled: 2, ..Day::default() };
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..15 {
                        add_on(root, today(), &search).unwrap();
                    }
                });
            }
        });
        add_on(root, today(), &Day { searches: 1, ..Day::default() }).unwrap();
        assert!(!read(root).unwrap().days.contains_key(&old.to_string()));
        let day = report(root, 1, &[]).unwrap().remove(0).day;
        assert_eq!((day.searches, day.found, day.recalled), (61, 60, 120));
        fs::write(path(root), "invalid stats").unwrap();
        assert!(add_on(root, today(), &Day { updated: 1, ..Day::default() }).is_err());
        assert_eq!(fs::read_to_string(path(root)).unwrap(), "invalid stats");
    }

    #[test]
    fn earlier_counts_and_memory_dates_fill_the_days_before_counting_began() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let yesterday = today() - Duration::days(1);
        let older = today() - Duration::days(3);
        fs::create_dir_all(root.join("memory")).unwrap();
        fs::write(
            path(root),
            format!(r#"{{"{yesterday}":{{"added":2,"hits":1,"searches":3,"tidied":1}}}}"#),
        )
        .unwrap();
        let made_at = older
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_local_timezone(chrono::Local)
            .unwrap()
            .timestamp_millis() as u64;
        let days = report(root, 7, &[(made_at, "agent")]).unwrap();
        assert_eq!(days.len(), 7);
        assert_eq!(days[6].date, today());
        assert_eq!(days[5].day.created_total(), 2);
        assert_eq!((days[5].day.searches, days[5].day.found), (3, 1));
        assert_eq!(days[5].day.cleaned_total(), 1);
        assert_eq!(days[3].day.created.get("agent"), Some(&1));
    }
}
