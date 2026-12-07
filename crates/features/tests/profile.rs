//! Reading profile files, keeping the last one and queueing their release ids.

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime};

use catalog::community::{Community, Request};
use catalog::discogs::Reading;
use catalog::history::{History, Rise};
use config::Config;

#[path = "../../config/tests/support/setup.rs"]
mod support;
use features::profile::{self, Album, Profile, ProfileError, Queued};

/// The size cap docs/api.md gives.
const MAX_BYTES: u64 = 32 * 1024 * 1024;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// A fresh directory named for the test, with a config whose data directory is in it.
fn setup(test: &str) -> (PathBuf, Config) {
    let dir = support::fresh_dir("profile", test);
    let (path, _) = support::write_config(&dir);
    (dir, config::load(&path).unwrap())
}

#[test]
fn queues_the_release_ids_of_a_valid_profile_in_order() {
    let (_, config) = setup("valid");
    let profile = profile::load(&fixture("profile.json")).unwrap();
    assert_eq!(profile.albums.len(), 3);
    assert_eq!(profile.albums[0].durations, [245, 750]);
    assert_eq!(profile.albums[0].rating, Some(4));
    assert_eq!(profile.albums[1].discogs_release_id, None);
    assert_eq!(
        profile::queue(&profile, &config).unwrap(),
        Queued {
            albums: 3,
            with_id: 2,
            added: 2
        }
    );
    let db = Community::open(&config.data_dir).unwrap();
    assert_eq!(db.next_due(0).unwrap(), Some(Request::release(4242)));
    // Loading it again queues nothing new.
    assert_eq!(profile::queue(&profile, &config).unwrap().added, 0);
    assert_eq!(db.progress(0).unwrap().total().queued, 2);
}

#[test]
fn a_profile_with_no_ids_queues_nothing() {
    let (_, config) = setup("no_ids");
    let profile = profile::load(&fixture("profile-no-ids.json")).unwrap();
    assert_eq!(
        profile::queue(&profile, &config).unwrap(),
        Queued {
            albums: 1,
            with_id: 0,
            added: 0
        }
    );
    let db = Community::open(&config.data_dir).unwrap();
    assert_eq!(db.next_due(0).unwrap(), None);
}

/// Loads `text` written to a file in `dir` and returns the refusal's message, checking
/// it names the file.
fn refusal(dir: &Path, text: &str) -> (ProfileError, String) {
    let path = dir.join("profile.json");
    fs::write(&path, text).unwrap();
    let error = profile::load(&path).unwrap_err();
    let message = error.to_string();
    assert!(message.contains(&path.display().to_string()), "{message}");
    (error, message)
}

#[test]
fn refuses_a_malformed_profile() {
    let (dir, _) = setup("malformed");
    let valid = fs::read_to_string(fixture("profile.json")).unwrap();

    let (error, message) = refusal(&dir, &valid[..valid.len() / 2]);
    assert!(matches!(error, ProfileError::Json(..)), "{message}");
    assert!(message.contains("line"), "{message}");

    let (error, message) = refusal(&dir, &valid.replace("\"plays\": 31,", ""));
    assert!(matches!(error, ProfileError::Json(..)), "{message}");
    assert!(message.contains("plays"), "{message}");

    let (error, message) = refusal(&dir, &valid.replace("\"loved\": 1,", "\"lovd\": 1,"));
    assert!(matches!(error, ProfileError::Json(..)), "{message}");
    assert!(message.contains("lovd"), "{message}");

    let (error, message) = refusal(&dir, &valid.replace("4243", "\"4243\""));
    assert!(matches!(error, ProfileError::Json(..)), "{message}");

    let (error, message) = refusal(&dir, &valid.replace("4243", "0"));
    assert!(matches!(error, ProfileError::Invalid(_, 2, _)), "{message}");

    let (error, message) = refusal(&dir, &valid.replace("4243", "9223372036854775808"));
    assert!(matches!(error, ProfileError::Invalid(_, 2, _)), "{message}");
    assert!(message.contains("albums[2]"), "{message}");

    let (error, message) = refusal(&dir, &valid.replace("\"rating\": 4,", "\"rating\": 6,"));
    assert!(matches!(error, ProfileError::Invalid(_, 0, _)), "{message}");
}

#[test]
fn each_refusal_of_the_key_last_played_and_skips_names_the_field() {
    let (dir, _) = setup("new-fields");
    let valid = fs::read_to_string(fixture("profile.json")).unwrap();
    let refused = |text: String, field: &str| {
        let (error, message) = refusal(&dir, &text);
        assert!(message.contains(field), "{message}");
        (error, message)
    };

    let missing = [
        ("key", valid.replace("\"key\": \"a812\",", "")),
        (
            "last_played",
            valid.replace("\"last_played\": 1793000000,", ""),
        ),
        ("skips", valid.replace(",\n      \"skips\": 2", "")),
        // `null` is a value; an absent `last_played` is not.
        ("last_played", valid.replace("\"last_played\": null,", "")),
    ];
    for (field, text) in missing {
        let (error, _) = refused(text, &format!("missing field `{field}`"));
        assert!(matches!(error, ProfileError::Json(..)), "{field}");
    }
    let (error, _) = refused(
        valid.replace(
            "\"last_played\": 1793000000",
            "\"last_played\": \"yesterday\"",
        ),
        "",
    );
    assert!(matches!(error, ProfileError::Json(..)));
    let (error, _) = refused(valid.replace("\"skips\": 2", "\"skips\": -1"), "");
    assert!(matches!(error, ProfileError::Json(..)));

    let (error, _) = refused(valid.replace("\"a813\"", "\"\""), "albums[1]: key");
    assert!(matches!(error, ProfileError::Invalid(_, 1, _)));
    let long = "k".repeat(65);
    let (error, _) = refused(valid.replace("a813", &long), "albums[1]: key");
    assert!(matches!(error, ProfileError::Invalid(_, 1, _)));
    let (error, message) = refused(valid.replace("a814", "a812"), "albums[2]: key");
    assert!(matches!(error, ProfileError::Invalid(_, 2, _)));
    assert!(message.contains("earlier"), "{message}");

    // 64 characters, of more than one byte each, are a key.
    let path = dir.join("profile.json");
    fs::write(&path, valid.replace("a813", &"é".repeat(64))).unwrap();
    let loaded = profile::load(&path).unwrap();
    assert_eq!(loaded.albums[1].last_played, None);
    assert_eq!(loaded.albums[0].last_played, Some(1_793_000_000));
    assert_eq!(loaded.albums[0].skips, 2);
}

#[test]
fn refuses_a_profile_over_the_size_cap() {
    let (dir, _) = setup("oversized");
    let path = dir.join("profile.json");
    let valid = fs::read(fixture("profile.json")).unwrap();
    fs::write(&path, &valid).unwrap();
    // Padding past the cap; a sparse file, so nothing large is written.
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(MAX_BYTES + 1)
        .unwrap();
    let error = profile::load(&path).unwrap_err();
    assert!(matches!(error, ProfileError::TooLarge(_)), "{error}");
    assert!(error.to_string().contains("32 MB"), "{error}");
}

#[test]
fn keeps_a_profile_and_reads_it_back() {
    let (_, config) = setup("kept");
    assert!(profile::kept(&config.data_dir).unwrap().is_none());
    let loaded = profile::load(&fixture("profile.json")).unwrap();
    profile::keep(&loaded, &config.data_dir, SystemTime::UNIX_EPOCH).unwrap();
    assert_eq!(profile::kept(&config.data_dir).unwrap(), Some(loaded));
}

#[test]
fn a_second_profile_replaces_the_first_whole() {
    let (_, config) = setup("replaced");
    profile::keep(
        &profile::load(&fixture("profile.json")).unwrap(),
        &config.data_dir,
        SystemTime::UNIX_EPOCH,
    )
    .unwrap();
    let second = profile::load(&fixture("profile-no-ids.json")).unwrap();
    profile::keep(&second, &config.data_dir, SystemTime::UNIX_EPOCH).unwrap();
    assert_eq!(profile::kept(&config.data_dir).unwrap(), Some(second));
    // Only the kept file is left: no partly written one beside it.
    assert_eq!(profile_files(&config.data_dir), ["profile.json"]);
}

/// The names of the profile's files in `data_dir`, leaving out the history's.
fn profile_files(data_dir: &Path) -> Vec<String> {
    support::files(data_dir)
        .into_iter()
        .filter(|name| name.starts_with("profile"))
        .collect()
}

/// A profile of `albums` albums by `artist`, large enough that two writes overlap.
fn big(artist: &str, albums: u32) -> Profile {
    Profile {
        albums: (0..albums)
            .map(|index| Album {
                artist: artist.to_string(),
                title: format!("Album {index}"),
                track_count: 1,
                durations: vec![60],
                catalog_numbers: Vec::new(),
                barcodes: Vec::new(),
                discogs_release_id: Some(u64::from(index) + 1),
                plays: 1,
                loved: 0,
                rating: None,
                key: format!("{artist} {index}"),
                last_played: None,
                skips: 0,
            })
            .collect(),
    }
}

#[test]
fn two_keeps_at_once_leave_one_of_them_whole() {
    let (_, config) = setup("concurrent");
    let (first, second) = (big("First", 3000), big("Second", 3000));
    thread::scope(|scope| {
        for profile in [&first, &second] {
            let data_dir = &config.data_dir;
            scope.spawn(move || {
                for _ in 0..40 {
                    profile::keep(profile, data_dir, SystemTime::UNIX_EPOCH).unwrap();
                }
            });
        }
    });
    let kept = profile::kept(&config.data_dir).unwrap().unwrap();
    assert!(kept == first || kept == second);
    assert_eq!(profile_files(&config.data_dir), ["profile.json"]);
}

#[test]
fn a_profile_at_the_cap_is_kept_and_read_back() {
    let (_, config) = setup("at-the-cap");
    // An album without an id or a rating, which `keep` writes with both as `null`, so
    // what is kept is longer than what was accepted.
    let album = |title: &str| {
        format!(
            r#"{{"albums":[{{"key":"a","artist":"A","title":"{title}","track_count":1,"durations":[60],"catalog_numbers":[],"barcodes":[],"plays":1,"loved":0,"last_played":null,"skips":0}}]}}"#
        )
    };
    let padding = usize::try_from(MAX_BYTES).unwrap() - album("").len();
    let json = album(&"x".repeat(padding));
    assert_eq!(json.len() as u64, MAX_BYTES);
    let accepted = profile::parse(json.as_bytes()).unwrap();
    profile::keep(&accepted, &config.data_dir, SystemTime::UNIX_EPOCH).unwrap();
    assert!(
        config
            .data_dir
            .join("profile.json")
            .metadata()
            .unwrap()
            .len()
            > MAX_BYTES
    );
    assert_eq!(profile::kept(&config.data_dir).unwrap(), Some(accepted));
}

#[test]
fn a_kept_profile_that_doesnt_parse_is_an_error_and_stays_until_replaced() {
    let (_, config) = setup("unparsed");
    let path = config.data_dir.join("profile.json");
    let valid = fs::read_to_string(fixture("profile.json")).unwrap();
    let broken = valid.replace("\"plays\": 31,", "");
    fs::write(&path, &broken).unwrap();
    let error = profile::kept(&config.data_dir).unwrap_err();
    assert!(matches!(error, ProfileError::Unparsed(..)), "{error}");
    let message = error.to_string();
    assert!(message.contains(&path.display().to_string()), "{message}");
    assert!(message.contains("plays"), "{message}");
    assert!(message.contains("profile load"), "{message}");
    // A read doesn't delete it, and fails the same way again.
    assert_eq!(fs::read_to_string(&path).unwrap(), broken);
    assert!(profile::kept(&config.data_dir).is_err());
    // Keeping a profile replaces it.
    let accepted = profile::parse(valid.as_bytes()).unwrap();
    profile::keep(&accepted, &config.data_dir, SystemTime::UNIX_EPOCH).unwrap();
    assert_eq!(profile::kept(&config.data_dir).unwrap(), Some(accepted));
}

#[test]
fn a_keep_removes_the_files_of_keeps_that_died_and_not_ones_under_way() {
    let (_, config) = setup("stale-next");
    let data_dir = &config.data_dir;
    let aged = |name: &str, age: Duration| {
        let path = data_dir.join(name);
        fs::write(&path, "{").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
        path
    };
    // A crash between the create and the rename leaves a file like this one.
    let stale = aged("profile.next.4242.0.json", Duration::from_hours(1));
    // A keep in another process may be writing this one now.
    let under_way = aged("profile.next.4243.0.json", Duration::ZERO);
    // Not a keep's file, however old.
    let other = aged("profile.next.notes.txt", Duration::from_hours(1));
    profile::keep(
        &Profile { albums: Vec::new() },
        data_dir,
        SystemTime::UNIX_EPOCH,
    )
    .unwrap();
    assert!(!stale.exists());
    assert!(under_way.exists());
    assert!(other.exists());
    assert!(data_dir.join("profile.json").exists());
}

/// An album `key` with `plays` and `skips`.
fn counted(key: &str, plays: u64, skips: u64) -> Album {
    Album {
        key: key.to_string(),
        plays,
        skips,
        ..big("Counted", 1).albums.remove(0)
    }
}

/// Noon UTC on day `day` since 1970-01-01.
fn noon(day: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(day * 86_400 + 43_200)
}

/// Every rise in the history in `data_dir`.
fn history(data_dir: &Path) -> Vec<Rise> {
    let Reading::Open(history) = History::open_read_only(data_dir).unwrap() else {
        panic!("no history");
    };
    history.since(i64::MIN).unwrap()
}

fn rise(day: i64, key: &str, plays: u64, skips: u64) -> Rise {
    Rise {
        day,
        key: key.to_string(),
        plays,
        skips,
    }
}

#[test]
fn a_keep_adds_each_album_s_rise_since_the_profile_before_to_the_history() {
    let (_, config) = setup("history");
    let data_dir = &config.data_dir;
    let keep = |albums: Vec<Album>, day| profile::keep(&Profile { albums }, data_dir, noon(day));
    keep(
        vec![
            counted("same", 5, 1),
            counted("played", 5, 1),
            counted("reset", 9, 3),
            counted("skipped", 2, 0),
        ],
        20_000,
    )
    .unwrap();
    // The first profile has nothing to measure from.
    assert_eq!(history(data_dir), []);
    keep(
        vec![
            counted("same", 5, 1),
            counted("played", 8, 2),
            // The player was reset: a fall records nothing.
            counted("reset", 1, 0),
            counted("skipped", 2, 4),
            // New to the profile: nothing to measure from either.
            counted("new", 7, 0),
        ],
        20_001,
    )
    .unwrap();
    assert_eq!(
        history(data_dir),
        [rise(20_001, "played", 3, 1), rise(20_001, "skipped", 0, 4)]
    );
    // A third profile the same day adds to the day's rows; one the next day starts its own.
    keep(
        vec![counted("played", 10, 2), counted("reset", 2, 0)],
        20_001,
    )
    .unwrap();
    keep(vec![counted("played", 11, 2)], 20_002).unwrap();
    assert_eq!(
        history(data_dir),
        [
            rise(20_001, "played", 5, 1),
            rise(20_001, "reset", 1, 0),
            rise(20_001, "skipped", 0, 4),
            rise(20_002, "played", 1, 0),
        ]
    );
}

#[test]
fn a_kept_profile_that_doesnt_parse_is_measured_from_as_none() {
    let (_, config) = setup("history-unparsed");
    let data_dir = &config.data_dir;
    fs::write(data_dir.join("profile.json"), "{").unwrap();
    let profile = Profile {
        albums: vec![counted("a", 4, 0)],
    };
    profile::keep(&profile, data_dir, noon(20_000)).unwrap();
    assert_eq!(history(data_dir), []);
    assert_eq!(profile::kept(data_dir).unwrap(), Some(profile));
}

#[test]
fn a_history_that_can_t_be_opened_doesn_t_stop_the_keep() {
    let (_, config) = setup("history-damaged");
    let data_dir = &config.data_dir;
    profile::keep(
        &Profile {
            albums: vec![counted("a", 1, 0)],
        },
        data_dir,
        noon(20_000),
    )
    .unwrap();
    // A file that is no database fails at once, where a lock held by another keep fails
    // after SQLite's busy timeout; both are the history failing to open or lock.
    fs::write(data_dir.join("history.sqlite"), "not a database").unwrap();
    let second = Profile {
        albums: vec![counted("a", 2, 0)],
    };
    let error = profile::keep(&second, data_dir, noon(20_000)).unwrap_err();
    assert!(matches!(error, ProfileError::History(..)), "{error}");
    assert!(error.is_kept());
    assert!(error.to_string().contains("the profile is kept"), "{error}");
    assert_eq!(profile::kept(data_dir).unwrap(), Some(second));
    assert_eq!(
        fs::read_to_string(data_dir.join("history.sqlite")).unwrap(),
        "not a database"
    );
}

/// What keeping a profile costs (ADR 0045's budget: no more than 50 ms over the keep before
/// the history): a 6,541-album library, the owner's size, kept 20 times, each with 200 of its
/// albums played once more than the time before. Run with
/// `cargo test --release -p features --test profile -- --ignored budget --nocapture`.
#[test]
#[ignore = "a benchmark"]
fn budget_of_a_keep() {
    use std::time::Instant;
    let (_, config) = setup("budget");
    let mut library = big("Budget", 6541);
    let mut times = Vec::new();
    for round in 0..21 {
        for album in library.albums.iter_mut().step_by(32) {
            album.plays += 1;
        }
        let started = Instant::now();
        profile::keep(&library, &config.data_dir, noon(20_000)).unwrap();
        // The first keep has no profile before it to read.
        if round > 0 {
            times.push(started.elapsed());
        }
    }
    times.sort_unstable();
    println!(
        "a keep, 20 times: median {:?}, slowest {:?}",
        times[times.len() / 2],
        times[times.len() - 1]
    );
}
