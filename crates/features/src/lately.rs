//! What was played lately (ADR 0045): the albums listened to in the last `RECENT_DAYS` days,
//! from the history of plays the profile's keeps write, each weighed by its listens in those
//! days, a newer day counting more; and the lately list, scored from them as seeds by the
//! same pass as the library's list, on the rebuild's thread, and kept in `lately.sqlite`.

use std::collections::HashMap;
use std::path::Path;

use catalog::discogs::{Catalog, Reading};
use catalog::error::DatabaseError;
use catalog::history::{History, Rise};
use catalog::score::{Inputs, digest};
use catalog::seed_list::{self, Kept};
use primitives::date::DAY;

use crate::clock::{Clock, unix_seconds};
use crate::profile::{Album, Profile};
use crate::rediscover::RECENT_DAYS;
use crate::rescore::{self, RescoreError};
use crate::seed::{self, Seeds};

/// An album of the profile played in the last `RECENT_DAYS` days.
#[derive(Debug, Clone, PartialEq)]
pub struct Played<'a> {
    /// The album.
    pub album: &'a Album,
    /// Its listens in those days, each day's weighed by [`recency`]: what its plays rose by
    /// over its track count, as the seeds' listens are (ADR 0043), or one listen on the day it
    /// was last played when the history has no rise of its plays in those days.
    pub listens: f64,
}

/// The day of `unix_seconds`, in days since 1970-01-01, UTC, as the history counts days.
#[must_use]
pub fn day(unix_seconds: i64) -> i64 {
    unix_seconds.div_euclid(DAY)
}

/// The first day of the last `RECENT_DAYS` days, `today` the last.
#[must_use]
pub fn first_day(today: i64) -> i64 {
    today - (RECENT_DAYS - 1)
}

/// What a listen on `day` counts on `today`: 1 today, a 30th less each day before, so a
/// listen on the window's first day counts a 30th and an album leaves the list gradually.
/// A day after `today`, from a clock set back, counts as today.
fn recency(day: i64, today: i64) -> f64 {
    let age = (today - day).clamp(0, RECENT_DAYS);
    #[expect(clippy::cast_precision_loss, reason = "days from 0 to RECENT_DAYS")]
    let counted = (RECENT_DAYS - age) as f64 / RECENT_DAYS as f64;
    counted
}

/// The albums of `profile` played in the last `RECENT_DAYS` days to `now`, in Unix seconds,
/// by `rises`, the history's from the window's first day on, and by each album's
/// `last_played`; the most listened first, ties in the profile's order. A rise of an album no
/// longer in the profile counts nothing.
#[must_use]
pub fn played<'a>(profile: &'a Profile, rises: &[Rise], now: i64) -> Vec<Played<'a>> {
    let today = day(now);
    let first = first_day(today);
    let by_key: HashMap<&str, &Album> = profile
        .albums
        .iter()
        .map(|album| (album.key.as_str(), album))
        .collect();
    let mut by_rises: HashMap<&str, f64> = HashMap::new();
    for rise in rises {
        let Some(album) = by_key.get(rise.key.as_str()) else {
            continue;
        };
        if rise.day < first || rise.plays == 0 {
            continue;
        }
        *by_rises.entry(album.key.as_str()).or_default() +=
            recency(rise.day, today) * seed::listens(rise.plays, 0, album.track_count);
    }
    let mut played: Vec<Played<'a>> = profile
        .albums
        .iter()
        .filter_map(|album| {
            let listens = if let Some(&listens) = by_rises.get(album.key.as_str()) {
                listens
            } else {
                let last = day(album.last_played?);
                if last < first {
                    return None;
                }
                recency(last, today)
            };
            Some(Played { album, listens })
        })
        .collect();
    played.sort_by(|a, b| b.listens.total_cmp(&a.listens));
    played
}

/// The rises in the history in `data_dir` from `first_day` on: none when there is no history
/// yet, or one of another shape, which the next keep starts again.
///
/// # Errors
///
/// When the history can't be opened or read.
pub(crate) fn rises_since(data_dir: &Path, first_day: i64) -> Result<Vec<Rise>, DatabaseError> {
    match History::open_read_only(data_dir)? {
        Reading::Open(history) => history.since(first_day),
        Reading::Missing | Reading::OtherShape => Ok(Vec::new()),
    }
}

/// The albums of `profile` played in the last `RECENT_DAYS` days to `now`, as [`played`]
/// finds them in the history in `data_dir`.
///
/// # Errors
///
/// When the history can't be opened or read.
pub fn read<'a>(
    data_dir: &Path,
    profile: &'a Profile,
    now: i64,
) -> Result<Vec<Played<'a>>, DatabaseError> {
    let rises = rises_since(data_dir, first_day(day(now)))?;
    Ok(played(profile, &rises, now))
}

/// Scores the lately list from `profile`'s albums played lately and keeps it, unless the one
/// kept was scored from the same: `inputs` are the library list's, and the lately list's
/// add the seeds' weights, which change with the day, and the played albums' artists and
/// releases, which its missing albums' scope is read from. With no album played that is a seed,
/// the list kept is empty. Called on the rebuild's thread, under the scores' lock; says what
/// it did on `log`.
///
/// # Errors
///
/// When the history, the catalog, the community database or the list's file fails.
pub(crate) fn rescore(
    catalog: &Catalog,
    profile: &Profile,
    inputs: &Inputs,
    clock: &dyn Clock,
    data_dir: &Path,
    log: &mut dyn FnMut(&str),
) -> Result<(), RescoreError> {
    let now = unix_seconds(clock.now());
    let played = read(data_dir, profile, now)?;
    let weighed: Vec<(u64, f64)> = played
        .iter()
        .filter_map(|played| {
            let weight = seed::weighed(played.listens, played.album.rating);
            played.album.discogs_release_id.map(|id| (id, weight))
        })
        .collect();
    // The seeds and their weights, and what the missing albums' scope reads of every album
    // played, untagged ones included, as the library's list takes its scope from every
    // library album.
    let mut lines: Vec<String> = weighed
        .iter()
        .map(|(id, weight)| format!("seed {id} {weight:?}"))
        .chain(played.iter().map(|played| {
            let album = played.album;
            format!("scope {:?} {:?}", album.artist, album.discogs_release_id)
        }))
        .collect();
    lines.sort_unstable();
    lines.dedup();
    let inputs = Inputs {
        profile_digest: digest(&format!("{}\n{}", inputs.profile_digest, lines.join("\n"))),
        ..inputs.clone()
    };
    match seed_list::open_lately(data_dir) {
        Kept::Usable(_, computed) if computed.inputs == inputs => {
            log(&format!(
                "lately: already from the {} albums played in the last {RECENT_DAYS} days",
                played.len()
            ));
            return Ok(());
        }
        Kept::Usable(..) | Kept::Unusable(_) => {}
        // Nothing says the file is bad; writing over it would be a guess.
        Kept::Failed(error) => return Err(error.into()),
    }
    let seeds = Seeds::read_weighed(weighed, catalog)?;
    let played_count = played.len() as u64;
    let computed = if seeds.seeds.is_empty() {
        seed_list::lately_writer(data_dir)?
            .with_played(played_count)
            .finish(&inputs, 0, now)?
    } else {
        // The missing albums are other albums of the played albums' artists.
        let albums: Vec<&Album> = played.iter().map(|played| played.album).collect();
        rescore::compute(
            catalog,
            profile,
            seeds,
            Some(&albums),
            &inputs,
            clock,
            data_dir,
            || Ok(seed_list::lately_writer(data_dir)?.with_played(played_count)),
        )?
    };
    log(&format!(
        "lately: computed from the {} albums played in the last {RECENT_DAYS} days: {} \
         candidates from {} seeds",
        played.len(),
        computed.candidates,
        computed.seeds
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use catalog::history::Rise;

    use super::{RECENT_DAYS, played, recency};
    use crate::profile::{Album, Profile};
    use primitives::date::DAY;

    /// Day 20,000 at noon, in Unix seconds.
    const NOW: i64 = 20_000 * DAY + DAY / 2;

    fn album(key: &str, track_count: u32, last_played: Option<i64>) -> Album {
        Album {
            key: key.to_string(),
            artist: "Made-Up Artist".to_string(),
            title: key.to_string(),
            track_count,
            durations: Vec::new(),
            catalog_numbers: Vec::new(),
            barcodes: Vec::new(),
            discogs_release_id: None,
            plays: 0,
            loved: 0,
            rating: None,
            last_played,
            skips: 0,
        }
    }

    fn rise(day: i64, key: &str, plays: u64) -> Rise {
        Rise {
            day,
            key: key.to_string(),
            plays,
            skips: 0,
        }
    }

    /// Each played album's key and listens.
    fn listens(profile: &Profile, rises: &[Rise]) -> Vec<(String, f64)> {
        played(profile, rises, NOW)
            .into_iter()
            .map(|played| (played.album.key.clone(), played.listens))
            .collect()
    }

    #[test]
    fn a_newer_day_counts_more_down_to_a_30th_on_the_first() {
        assert!((recency(20_000, 20_000) - 1.0).abs() < 1e-12);
        assert!((recency(19_990, 20_000) - 2.0 / 3.0).abs() < 1e-12);
        assert!((recency(20_000 - (RECENT_DAYS - 1), 20_000) - 1.0 / 30.0).abs() < 1e-12);
        // A day after today, from a clock set back, counts as today.
        assert!((recency(20_003, 20_000) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn an_album_s_listens_are_its_rises_over_its_tracks_by_their_days() {
        let profile = Profile {
            albums: vec![album("ten", 10, None), album("two", 2, None)],
        };
        let rises = [
            // 20 plays of 10 tracks today and 30 ten days ago: 2 + 3 × 2/3.
            rise(20_000, "ten", 20),
            rise(19_990, "ten", 30),
            // 2 plays of 2 tracks today: 1.
            rise(20_000, "two", 2),
            // Before the window: nothing.
            rise(20_000 - RECENT_DAYS, "two", 100),
            // An album no longer in the profile: nothing.
            rise(20_000, "gone", 100),
        ];
        let found = listens(&profile, &rises);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].0, "ten");
        assert!((found[0].1 - 4.0).abs() < 1e-12, "{found:?}");
        assert_eq!(found[1].0, "two");
        assert!((found[1].1 - 1.0).abs() < 1e-12, "{found:?}");
    }

    #[test]
    fn an_album_last_played_lately_with_no_rise_counts_one_listen_on_that_day() {
        let profile = Profile {
            albums: vec![
                album("today", 10, Some(NOW - 60)),
                album("ten-days", 10, Some(NOW - 10 * DAY)),
                album("long-ago", 10, Some(NOW - RECENT_DAYS * DAY)),
                album("never", 10, None),
                // Only its skips rose, which is no listen: its last play counts.
                album("skipped", 10, Some(NOW - 60)),
            ],
        };
        let skipped = Rise {
            skips: 3,
            ..rise(20_000, "skipped", 0)
        };
        let found = listens(&profile, &[skipped]);
        let keys: Vec<&str> = found.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(keys, ["today", "skipped", "ten-days"]);
        assert!((found[0].1 - 1.0).abs() < 1e-12);
        assert!((found[2].1 - 2.0 / 3.0).abs() < 1e-12);
    }
}
