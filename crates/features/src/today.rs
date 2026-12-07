//! The recommendations page's albums of the day (ADR 0044): a few albums drawn from the top
//! of the library's list, the same all day and others the next, so the page changes each
//! day without the owner choosing anything. The draw is seeded by the UTC day and favors
//! the higher places, with at most one album an artist and two a label.

use std::collections::{HashMap, HashSet};
use std::time::SystemTime;

use primitives::date::Utc;
use primitives::hash::{fraction, mix};

use crate::clock::unix_seconds;
use crate::rescore::Listed;
use crate::score::{self, VARIOUS};
use crate::sort;

/// How many albums a day.
pub const DRAWN: usize = 12;

/// How many of the list's first albums, as it is shown, the day's are drawn from: the pool
/// a sort by a community value reorders, which the score keeps close to the library
/// (ADR 0033).
pub const POOL: usize = sort::POOL;

/// The most albums of one label a day. An artist has one at most; Various Artists counts as no artist.
const LABEL_CAP: usize = 2;

/// Seconds in a day.
const DAY: i64 = 86_400;

/// The UTC date of `time`, `YYYY-MM-DD`: the day [`draw`] draws for.
#[must_use]
pub fn date(time: SystemTime) -> String {
    let utc = Utc::from_unix(unix_seconds(time));
    format!("{:04}-{:02}-{:02}", utc.year, utc.month, utc.day)
}

/// The day's albums of `pool`, the list's first albums as it shows them, best first, drawn
/// for the UTC day of `time`: in an order weighted by place and set by a hash of the day
/// and each album, the first `DRAWN` that keep one album an artist and `LABEL_CAP` a label,
/// in the pool's order. The album of rank `r` in the stored list weighs `1 / √r`, so the
/// first is about 17 times as likely to be drawn first as the 300th. The rank, not the place
/// in the pool, so an album hidden above another (a mark) doesn't change the other's chance.
/// Fewer than `DRAWN` when the caps leave fewer.
#[must_use]
pub fn draw(pool: &[Listed], time: SystemTime) -> Vec<&Listed> {
    let day = unix_seconds(time).div_euclid(DAY).cast_unsigned();
    // Weighted sampling without replacement (Efraimidis and Spirakis), as Rediscover draws:
    // each album's key is `u^(1 / weight)` for its own `u` from 0 to 1, compared by its log,
    // `ln u × √r`, which doesn't underflow.
    let mut keyed: Vec<(f64, usize)> = pool
        .iter()
        .enumerate()
        .map(|(at, album)| {
            let (kind, id) = score::order(album.scored.candidate);
            let u = fraction(mix(mix(day) ^ mix(id.wrapping_mul(2) | u64::from(kind))));
            #[expect(clippy::cast_precision_loss, reason = "a rank in a list of millions")]
            let weight = (album.rank as f64).sqrt().recip();
            (u.ln() / weight, at)
        })
        .collect();
    keyed.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut artists: HashSet<u64> = HashSet::new();
    let mut labels: HashMap<u64, usize> = HashMap::new();
    let mut drawn: Vec<usize> = Vec::with_capacity(DRAWN);
    for (_, at) in keyed {
        if drawn.len() == DRAWN {
            break;
        }
        let album = &pool[at];
        let label = album.label.as_ref().map(|label| label.id);
        // Various Artists is no artist: an album of it with another stays in the list.
        let album_artists = album
            .artists
            .iter()
            .map(|artist| artist.id)
            .filter(|&id| id != VARIOUS);
        if album_artists.clone().any(|id| artists.contains(&id))
            || label.is_some_and(|label| labels.get(&label).is_some_and(|&n| n >= LABEL_CAP))
        {
            continue;
        }
        artists.extend(album_artists);
        if let Some(label) = label {
            *labels.entry(label).or_default() += 1;
        }
        drawn.push(at);
    }
    drawn.sort_unstable();
    drawn.into_iter().map(|at| &pool[at]).collect()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::{DRAWN, LABEL_CAP, date, draw};
    use crate::candidate::Candidate;
    use crate::rescore::Listed;
    use crate::score::{Named, Scored, VARIOUS};

    /// The album at `rank`, release `rank`, by `artist` on `label`.
    fn album(rank: u64, artist: u64, label: Option<u64>) -> Listed {
        Listed {
            rank,
            scored: Scored {
                candidate: Candidate::Release(rank),
                score: 1.0,
                reasons: Vec::new(),
            },
            representative: Some(rank),
            title: format!("Album {rank}"),
            year: None,
            artists: vec![Named::new(artist, None)],
            label: label.map(|label| Named::new(label, None)),
            styles: Vec::new(),
        }
    }

    /// `n` albums, each by an artist and on a label of its own.
    fn distinct(n: u64) -> Vec<Listed> {
        (1..=n).map(|rank| album(rank, rank, Some(rank))).collect()
    }

    fn ranks(drawn: &[&Listed]) -> Vec<u64> {
        drawn.iter().map(|album| album.rank).collect()
    }

    /// `seconds` after the Unix epoch.
    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    /// 2026-12-06 at midnight UTC.
    const DECEMBER_6: u64 = 1_796_515_200;
    const DAY: u64 = 86_400;

    #[test]
    fn the_date_is_utc() {
        assert_eq!(date(at(1_800_000_000)), "2027-01-15");
        // 23:59:59 and the next second.
        assert_eq!(date(at(1_798_761_599)), "2026-12-31");
        assert_eq!(date(at(1_798_761_600)), "2027-01-01");
    }

    #[test]
    fn one_date_gives_one_draw_and_the_next_another() {
        let pool = distinct(300);
        assert_eq!(date(at(DECEMBER_6)), "2026-12-06");
        let today = ranks(&draw(&pool, at(DECEMBER_6)));
        assert_eq!(today.len(), DRAWN);
        // From midnight to the last second of the day.
        assert_eq!(ranks(&draw(&pool, at(DECEMBER_6 + DAY - 1))), today);
        let tomorrow = ranks(&draw(&pool, at(DECEMBER_6 + DAY)));
        assert_eq!(tomorrow.len(), DRAWN);
        assert_ne!(tomorrow, today);
        // In the pool's order.
        assert!(today.is_sorted(), "{today:?}");
    }

    #[test]
    fn one_album_an_artist_and_two_a_label() {
        // 300 albums by 20 artists on 5 labels: the label cap leaves 10.
        let pool: Vec<Listed> = (1..=300)
            .map(|rank| album(rank, rank % 20, Some(rank % 5)))
            .collect();
        for day in 0..28 {
            let drawn = draw(&pool, at(DECEMBER_6 + day * DAY));
            assert_eq!(drawn.len(), 5 * LABEL_CAP);
            let mut artists: Vec<u64> = drawn.iter().map(|album| album.artists[0].id).collect();
            artists.sort_unstable();
            artists.dedup();
            assert_eq!(artists.len(), drawn.len(), "{day}");
            for label in 0..5 {
                let on = drawn
                    .iter()
                    .filter(|album| album.label.as_ref().unwrap().id == label)
                    .count();
                assert!(on <= LABEL_CAP, "{day}: label {label} has {on}");
            }
        }
        // An album with two artists keeps both out after it, and one without a label counts
        // for none.
        let mut duo = album(1, 1, None);
        duo.artists.push(Named::new(2, None));
        let pool = vec![duo, album(2, 1, None), album(3, 2, None), album(4, 3, None)];
        let drawn = ranks(&draw(&pool, at(DECEMBER_6)));
        assert!(drawn == [1, 4] || drawn == [2, 3, 4], "{drawn:?}");
    }

    #[test]
    fn hiding_an_album_above_leaves_the_rest_of_the_day_s_draw() {
        let pool = distinct(300);
        for day in 0..28 {
            let time = at(DECEMBER_6 + day * DAY);
            let drawn = ranks(&draw(&pool, time));
            // A mark in the player takes an album the day didn't draw out of the pool.
            let hidden = (1..=300).find(|rank| !drawn.contains(rank)).unwrap();
            let rest: Vec<Listed> = pool
                .iter()
                .filter(|album| album.rank != hidden)
                .cloned()
                .collect();
            assert_eq!(
                ranks(&draw(&rest, time)),
                drawn,
                "day {day}, {hidden} hidden"
            );
        }
    }

    #[test]
    fn various_artists_counts_for_no_artist() {
        // Albums of Various Artists with another artist stay in the list (only those of
        // Various alone are left out), and each other artist keeps one a day.
        let pool: Vec<Listed> = (1..=5)
            .map(|rank| {
                let mut album = album(rank, VARIOUS, None);
                album.artists.push(Named::new(100 + rank, None));
                album
            })
            .collect();
        assert_eq!(ranks(&draw(&pool, at(DECEMBER_6))), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn fewer_albums_than_a_day_s_are_all_drawn() {
        let pool = distinct(5);
        assert_eq!(ranks(&draw(&pool, at(DECEMBER_6))), [1, 2, 3, 4, 5]);
        assert_eq!(draw(&[], at(DECEMBER_6)).len(), 0);
    }

    #[test]
    fn the_higher_places_are_drawn_more_often() {
        let pool = distinct(300);
        let (mut top, mut bottom) = (0, 0);
        for day in 0..365 {
            for rank in ranks(&draw(&pool, at(DECEMBER_6 + day * DAY))) {
                if rank <= 50 {
                    top += 1;
                } else if rank > 250 {
                    bottom += 1;
                }
            }
        }
        // 1/√p over the first and last 50 of 300, 12 a day: about 4 times as many from the
        // top, and a few hundred from the bottom.
        assert!(top > 3 * bottom, "top {top}, bottom {bottom}");
        assert!(bottom > 200, "top {top}, bottom {bottom}");
    }
}
