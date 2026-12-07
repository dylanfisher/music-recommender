//! The lately list on the catalog imported from the sources crate's fixture set: scored on
//! the rebuild from the albums the history says were played lately, as a seed list of those
//! albums would be, kept in `lately.sqlite`, and scored again only when its seeds' weights
//! change, as they do from one day to the next.

#[path = "support/catalog.rs"]
mod catalog_support;
#[path = "support/clock.rs"]
mod clock;
#[path = "support/generated.rs"]
mod generated;
#[path = "../../config/tests/support/setup.rs"]
mod support;

use std::time::Duration;

use catalog::score::{Computed, Row, Scores};
use catalog::seed_list::{self, Kept, Seed};
use catalog_support::tagged;
use clock::FakeClock;
use config::Config;
use features::clock::Clock;
use features::list::{List, Of};
use features::profile::{self, Album, Profile};
use features::rescore::{self, RescoreError, Summary};

/// The fixture catalog in a fresh data directory named for the test.
fn config(test: &str) -> Config {
    catalog_support::imported_config("lately", test, catalog_support::fixture_set)
}

/// Keeps a profile of `albums` at `clock`'s time, as `POST /v1/profile` does.
fn keep(config: &Config, clock: &FakeClock, albums: &[Album]) {
    profile::keep(
        &Profile {
            albums: albums.to_vec(),
        },
        &config.data_dir,
        clock.now(),
    )
    .unwrap();
}

/// Runs the rebuild and gives the lines it logged about the lately list.
fn run(config: &Config, clock: &FakeClock) -> Vec<String> {
    let mut lines = Vec::new();
    rescore::run(config, clock, &mut |line| lines.push(line.to_string())).unwrap();
    lines.retain(|line| line.starts_with("lately:"));
    lines
}

/// Every row of `scores`, best first.
fn rows(scores: &Scores, computed: &Computed) -> Vec<Row> {
    let ranks: Vec<u64> = (1..=computed.candidates).collect();
    scores.rows(&ranks).unwrap()
}

/// The lately list kept in `config`'s data directory.
fn lately(config: &Config) -> (Scores, Computed) {
    let Kept::Usable(scores, computed) = seed_list::open_lately(&config.data_dir) else {
        panic!("no lately list");
    };
    (scores, computed)
}

#[test]
fn the_lately_list_is_the_seed_list_of_the_albums_played_lately() {
    let config = config("seeds");
    let clock = FakeClock::new();
    let played = tagged(2001, 3);
    let other = tagged(1003, 7);
    keep(&config, &clock, &[played.clone(), other.clone()]);
    clock.sleep(Duration::from_hours(2));
    keep(
        &config,
        &clock,
        &[
            Album {
                plays: 5,
                ..played.clone()
            },
            other,
        ],
    );
    let lines = run(&config, &clock);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("computed from the 1 albums"), "{lines:?}");
    let (scores, computed) = lately(&config);
    assert_eq!(computed.seeds, 1);
    assert!(computed.candidates > 0);
    // One seed is scaled as a seed list's is, so the rows are that list's.
    List::open(&config, &clock, &Of::Album(2001), &mut |_| {}).unwrap();
    let Kept::Usable(seed_scores, seed_computed) =
        seed_list::open(&config.data_dir, &Seed::Album(2001))
    else {
        panic!("no seed list");
    };
    assert_eq!(computed.candidates, seed_computed.candidates);
    assert_eq!(rows(&scores, &computed), rows(&seed_scores, &seed_computed));
}

#[test]
fn the_same_day_scores_nothing_again_and_the_next_day_scores_again() {
    let config = config("days");
    let clock = FakeClock::new();
    let played = tagged(2001, 3);
    keep(&config, &clock, std::slice::from_ref(&played));
    keep(
        &config,
        &clock,
        &[Album {
            plays: 5,
            ..played.clone()
        }],
    );
    run(&config, &clock);
    let (_, first) = lately(&config);
    clock.sleep(Duration::from_mins(5));
    let lines = run(&config, &clock);
    assert!(lines[0].starts_with("lately: already"), "{lines:?}");
    assert_eq!(lately(&config).1, first);
    // A day on, the day's listens count less, so the weights and the inputs change.
    clock.sleep(Duration::from_hours(24));
    let lines = run(&config, &clock);
    assert!(lines[0].starts_with("lately: computed"), "{lines:?}");
    let (_, next) = lately(&config);
    assert_ne!(next.inputs, first.inputs);
    assert_eq!(next.finished_at, clock.seconds());
}

#[test]
fn an_untagged_album_played_the_same_day_scores_the_list_again_for_its_artist() {
    let config = config("scope");
    let clock = FakeClock::new();
    let played = tagged(2001, 3);
    let untagged = catalog_support::album("Untagged Artist", "Untagged Album", None, 4);
    keep(&config, &clock, &[played.clone(), untagged.clone()]);
    let more = Album {
        plays: 5,
        ..played.clone()
    };
    keep(&config, &clock, &[more.clone(), untagged.clone()]);
    run(&config, &clock);
    let (_, first) = lately(&config);
    // Only its last play changes, which the library's list doesn't read: the seeds are the
    // same, but the missing albums' artists aren't.
    let heard = Album {
        last_played: Some(clock.seconds() - 60),
        ..untagged
    };
    keep(&config, &clock, &[more, heard]);
    let lines = run(&config, &clock);
    assert!(lines[0].starts_with("lately: computed"), "{lines:?}");
    let (_, computed) = lately(&config);
    assert_ne!(computed.inputs, first.inputs);
    // The count of albums played, kept with the list, has the untagged album, which is no
    // seed.
    assert_eq!((computed.played, computed.seeds), (Some(2), 1));
}

#[test]
fn an_album_last_played_lately_is_a_seed_before_the_history_has_a_rise() {
    let config = config("last-played");
    let clock = FakeClock::new();
    let played = Album {
        last_played: Some(clock.seconds() - 3 * 86_400),
        ..tagged(2001, 3)
    };
    let long_ago = Album {
        last_played: Some(clock.seconds() - 40 * 86_400),
        ..tagged(1003, 3)
    };
    keep(&config, &clock, &[played, long_ago]);
    run(&config, &clock);
    assert_eq!(lately(&config).1.seeds, 1);
}

#[test]
fn nothing_played_lately_keeps_an_empty_list() {
    let config = config("nothing");
    let clock = FakeClock::new();
    keep(&config, &clock, &[tagged(2001, 3), tagged(1003, 0)]);
    let lines = run(&config, &clock);
    assert!(lines[0].contains("from the 0 albums"), "{lines:?}");
    let (_, computed) = lately(&config);
    assert_eq!(
        (computed.played, computed.seeds, computed.candidates),
        (Some(0), 0, 0)
    );
}

#[test]
fn a_lately_list_that_fails_leaves_the_library_s_list_built_and_said() {
    let config = config("fails");
    let clock = FakeClock::new();
    keep(&config, &clock, &[tagged(2001, 3), tagged(1003, 0)]);
    // A folder where the lately list's file is written.
    std::fs::create_dir(config.data_dir.join("lately.next.sqlite")).unwrap();
    let error = rescore::run(&config, &clock, &mut |_| {}).unwrap_err();
    assert!(error.is_built(), "{error}");
    let RescoreError::Lately { summary, .. } = &error else {
        panic!("{error:?}");
    };
    assert!(matches!(**summary, Summary::Built(_)), "{summary}");
    assert!(
        error.to_string().starts_with("the lately list failed: "),
        "{error}"
    );
    assert!(catalog_support::stored(&config.data_dir, 1).is_some());
}

/// The lately list's budget (ADR 0045): under 30 s on 1M generated releases with 200 albums
/// played, in a library of 4,000 tagged albums as the list's budget has it. Timed on a day
/// after the library's list was built, when the lately list alone is scored. Run with
/// `cargo test --release -p features --test lately -- --ignored budget --nocapture`.
#[test]
#[ignore = "a benchmark: generates and imports 1M releases"]
fn budget_of_the_lately_list_on_1m_generated_releases() {
    use std::time::Instant;
    const RELEASES: u64 = 1_000_000;
    const SEEDS: u64 = 4000;
    const PLAYED: usize = 200;
    let config = catalog_support::imported_config("lately", "budget", |dumps| {
        generated::write_set(dumps, RELEASES);
    });
    // The generator's release `id` is by artist `id % (RELEASES / 2) + 1`, as in `score.rs`.
    let albums: Vec<Album> = (0..SEEDS)
        .map(|n| {
            let id = n * (RELEASES / SEEDS) + 1;
            Album {
                artist: format!("Artist {}", id % (RELEASES / 2) + 1),
                title: format!("Generated Release Number {id}"),
                ..tagged(id, n % 7 * 20)
            }
        })
        .collect();
    let clock = FakeClock::new();
    keep(&config, &clock, &albums);
    // Every 20th album played a few times more, a day later.
    clock.sleep(Duration::from_hours(24));
    let played: Vec<Album> = albums
        .iter()
        .enumerate()
        .map(|(at, album)| Album {
            plays: album.plays + if at % 20 == 0 { 3 } else { 0 },
            ..album.clone()
        })
        .collect();
    keep(&config, &clock, &played);
    run(&config, &clock);
    clock.sleep(Duration::from_hours(24));
    let started = Instant::now();
    let lines = run(&config, &clock);
    println!("the lately list in {:?}: {lines:?}", started.elapsed());
    assert_eq!(lately(&config).1.seeds, PLAYED as u64);
}
