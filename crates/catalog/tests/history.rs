//! The history of plays: each album's rise by day, added to when two profiles are kept on
//! one day, read from a day on, counted for the status, and written only when committed.

#[path = "support/dir.rs"]
mod dir;

use catalog::discogs::Reading;
use catalog::history::{Counts, History, Rise};
use dir::data_dir;

fn rise(day: i64, key: &str, plays: u64, skips: u64) -> Rise {
    Rise {
        day,
        key: key.to_string(),
        plays,
        skips,
    }
}

#[test]
fn rises_on_one_day_add_up_and_are_read_from_a_day_on() {
    let mut db = History::open(&data_dir("history", "rises")).unwrap();
    let recording = db.recording().unwrap();
    recording.add(&rise(20_000, "a1", 3, 0)).unwrap();
    recording.add(&rise(20_001, "a1", 2, 1)).unwrap();
    recording.add(&rise(20_001, "b2", 0, 4)).unwrap();
    recording.commit().unwrap();
    // A second profile the same day adds to the day's row.
    let recording = db.recording().unwrap();
    recording.add(&rise(20_001, "a1", 5, 0)).unwrap();
    recording.commit().unwrap();
    assert_eq!(
        db.since(20_001).unwrap(),
        [rise(20_001, "a1", 7, 1), rise(20_001, "b2", 0, 4)]
    );
    assert_eq!(db.since(20_000).unwrap().len(), 3);
    assert_eq!(db.counts().unwrap(), Counts { days: 2, albums: 2 });
}

#[test]
fn a_recording_not_committed_keeps_nothing() {
    let dir = data_dir("history", "uncommitted");
    let mut db = History::open(&dir).unwrap();
    let recording = db.recording().unwrap();
    recording.add(&rise(20_000, "a1", 3, 0)).unwrap();
    drop(recording);
    assert_eq!(db.since(0).unwrap(), []);
    let Reading::Open(read) = History::open_read_only(&dir).unwrap() else {
        panic!("no history");
    };
    assert_eq!(read.counts().unwrap(), Counts { days: 0, albums: 0 });
}

#[test]
fn no_file_reads_as_missing_and_creates_none() {
    let dir = data_dir("history", "missing");
    assert!(matches!(
        History::open_read_only(&dir).unwrap(),
        Reading::Missing
    ));
    assert!(!dir.join("history.sqlite").exists());
}

#[test]
fn a_count_past_what_sqlite_stores_is_refused_and_leaves_the_row() {
    let mut db = History::open(&data_dir("history", "too-large")).unwrap();
    let recording = db.recording().unwrap();
    let error = recording
        .add(&rise(20_000, "a1", u64::MAX, 0))
        .unwrap_err()
        .to_string();
    assert!(error.contains("a1"), "{error}");
    recording
        .add(&rise(20_000, "a1", i64::MAX.cast_unsigned(), 1))
        .unwrap();
    // A sum past it is refused, not turned into a float.
    assert!(recording.add(&rise(20_000, "a1", 1, 0)).is_err());
    assert!(
        recording
            .add(&rise(20_000, "a1", 0, i64::MAX.cast_unsigned()))
            .is_err()
    );
    recording.commit().unwrap();
    assert_eq!(
        db.since(0).unwrap(),
        [rise(20_000, "a1", i64::MAX.cast_unsigned(), 1)]
    );
}
