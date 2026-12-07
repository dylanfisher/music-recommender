//! The recommendations page's albums of the day (ADR 0044): a few albums drawn from the top
//! of the library's list, the same all day and others the next, so the page changes each
//! day without the owner choosing anything. The draw is seeded by the UTC date and favors
//! the higher places, with at most one album an artist and two a label.

use std::collections::{HashMap, HashSet};
use std::time::SystemTime;

use primitives::date::Utc;

use crate::clock::unix_seconds;
use crate::rediscover::unit;
use crate::rescore::Listed;
use crate::sort;

/// How many albums a day.
pub const DRAWN: usize = 12;

/// How many of the list's first albums, as it is shown, the day's are drawn from: the pool
/// a sort by a community value reorders, which the score keeps close to the library
/// (ADR 0033).
pub const POOL: usize = sort::POOL;

/// The most albums of one label a day. An artist has one at most.
const LABEL_CAP: usize = 2;

/// The UTC date of `time`, `YYYY-MM-DD`: the day a draw is for.
#[must_use]
pub fn date(time: SystemTime) -> String {
    let utc = Utc::from_unix(unix_seconds(time));
    format!("{:04}-{:02}-{:02}", utc.year, utc.month, utc.day)
}

/// The day's albums of `pool`, the list's first albums as it shows them, best first, drawn
/// for `date`: in an order weighted by place and set by a hash of the date and each album,
/// the first `DRAWN` that keep one album an artist and `LABEL_CAP` a label, in the pool's
/// order. The album at place `p`, from 1, weighs `1 / √p`, so the first is about 17 times
/// as likely to be drawn first as the 300th. Fewer than `DRAWN` when the caps leave fewer.
#[must_use]
pub fn draw<'a>(pool: &'a [Listed], date: &str) -> Vec<&'a Listed> {
    // Weighted sampling without replacement (Efraimidis and Spirakis), as Rediscover draws:
    // each album's key is `u^(1 / weight)` for its own `u` from 0 to 1, compared by its log,
    // `ln u × √p`, which doesn't underflow.
    let mut keyed: Vec<(f64, usize)> = pool
        .iter()
        .enumerate()
        .map(|(place, album)| {
            let (kind, id) = album.scored.candidate.kind_id();
            let u = unit(&format!("{date}\n{} {id}", kind.name()));
            #[expect(clippy::cast_precision_loss, reason = "a place in a pool of hundreds")]
            let weight = ((place + 1) as f64).sqrt().recip();
            (u.ln() / weight, place)
        })
        .collect();
    keyed.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut artists: HashSet<u64> = HashSet::new();
    let mut labels: HashMap<u64, usize> = HashMap::new();
    let mut drawn: Vec<usize> = Vec::with_capacity(DRAWN);
    for (_, place) in keyed {
        if drawn.len() == DRAWN {
            break;
        }
        let album = &pool[place];
        let label = album.label.as_ref().map(|label| label.id);
        if album
            .artists
            .iter()
            .any(|artist| artists.contains(&artist.id))
            || label.is_some_and(|label| labels.get(&label).is_some_and(|&n| n >= LABEL_CAP))
        {
            continue;
        }
        artists.extend(album.artists.iter().map(|artist| artist.id));
        if let Some(label) = label {
            *labels.entry(label).or_default() += 1;
        }
        drawn.push(place);
    }
    drawn.sort_unstable();
    drawn.into_iter().map(|place| &pool[place]).collect()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::{DRAWN, LABEL_CAP, date, draw};
    use crate::candidate::Candidate;
    use crate::rescore::Listed;
    use crate::score::{Named, Scored};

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

    #[test]
    fn the_date_is_utc() {
        let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        assert_eq!(date(at(1_800_000_000)), "2027-01-15");
        // 23:59:59 and the next second.
        assert_eq!(date(at(1_798_761_599)), "2026-12-31");
        assert_eq!(date(at(1_798_761_600)), "2027-01-01");
    }

    #[test]
    fn one_date_gives_one_draw_and_the_next_another() {
        let pool = distinct(300);
        let today = ranks(&draw(&pool, "2026-12-06"));
        assert_eq!(today.len(), DRAWN);
        assert_eq!(ranks(&draw(&pool, "2026-12-06")), today);
        let tomorrow = ranks(&draw(&pool, "2026-12-07"));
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
        for day in 1..=28 {
            let drawn = draw(&pool, &format!("2026-02-{day:02}"));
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
        let drawn = ranks(&draw(&pool, "2026-12-06"));
        assert!(drawn == [1, 4] || drawn == [2, 3, 4], "{drawn:?}");
    }

    #[test]
    fn fewer_albums_than_a_day_s_are_all_drawn() {
        let pool = distinct(5);
        assert_eq!(ranks(&draw(&pool, "2026-12-06")), [1, 2, 3, 4, 5]);
        assert_eq!(draw(&[], "2026-12-06").len(), 0);
    }

    #[test]
    fn the_higher_places_are_drawn_more_often() {
        let pool = distinct(300);
        let (mut top, mut bottom) = (0, 0);
        for day in 0..365 {
            let date = date(SystemTime::UNIX_EPOCH + Duration::from_secs(day * 86_400));
            for rank in ranks(&draw(&pool, &date)) {
                if rank <= 50 {
                    top += 1;
                } else if rank > 250 {
                    bottom += 1;
                }
            }
        }
        // 1/√p over the first and last 50 of 300: about 3.4 times as many.
        assert!(top > 2 * bottom, "top {top}, bottom {bottom}");
        assert!(bottom > 0, "the bottom is never drawn");
    }
}
