//! The backups (ADR 0039) on fixture databases in a temp data directory, written to a temp
//! folder standing in for the NAS: the set and its gzipped copies, a writer holding a
//! database open meanwhile, the databases never used, a missing folder, the leftovers of a
//! failed run, the sets kept, two backups at once, and `serve`'s thread on a made-up clock.

#[path = "support/clock.rs"]
mod clock;
#[path = "../../config/tests/support/setup.rs"]
mod support;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use catalog::community::{Community, Tier, Values};
use catalog::feedback::{Feedback, Kind, Verdict};
use clock::{FakeClock, START};
use config::Config;
use features::backup::{self, BackupError, Requests};
use features::clock::Clock;
use flate2::read::GzDecoder;
use rusqlite::{Connection, OpenFlags};

const VALUES: Values = Values {
    rating_average: 3.5,
    rating_count: 4,
    have: 10,
    want: 2,
    num_for_sale: None,
    lowest_price: None,
};

/// The set a backup at `START`, 2027-01-15 08:00 UTC, writes.
const SET_AT_START: &str = "backup-2027-01-15T080000Z";

const HOUR: i64 = 3600;

/// A test's config, its data directory and the backup folder.
struct Setup {
    config: Config,
    nas: PathBuf,
}

/// A config in a fresh directory named for the test, with a `[backup]` table of `keys` after
/// `dir`, which is a folder `nas` beside the data directory, created.
fn setup(test: &str, keys: &str) -> Setup {
    let dir = support::fresh_dir("backup", test);
    let (path, _) = support::write_config(&dir);
    let nas = dir.join("nas");
    fs::create_dir(&nas).unwrap();
    let config_text = fs::read_to_string(&path).unwrap()
        + &format!("[backup]\ndir = \"{}\"\n{keys}", nas.display());
    fs::write(&path, config_text).unwrap();
    Setup {
        config: config::load(&path).unwrap(),
        nas,
    }
}

impl Setup {
    fn data(&self) -> &Path {
        &self.config.data_dir
    }

    fn table(&self) -> config::Backup {
        config::backup(&self.config.path).unwrap().unwrap()
    }

    /// A community database with three releases queued and one fetched, and a feedback
    /// database with one mark.
    fn fixture(&self) {
        let mut db = Community::open(self.data()).unwrap();
        db.queue_releases(&[1, 2, 3], Tier::Library).unwrap();
        db.record(1, VALUES, r#"{"id": 1, "title": "One"}"#, START - 600)
            .unwrap();
        Feedback::open(self.data())
            .unwrap()
            .set(Kind::Release, 7, Verdict::NotInterested, START)
            .unwrap();
    }

    fn back_up(&self, clock: &dyn Clock) -> Result<backup::Summary, BackupError> {
        backup::run(&self.config, clock)
    }
}

/// A clock at `seconds` after the Unix epoch that moves only when slept on.
fn clock_at(seconds: i64) -> FakeClock {
    let clock = FakeClock::new();
    clock.sleep(Duration::from_secs((seconds - START).unsigned_abs()));
    clock
}

/// The names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    support::files(dir)
}

/// Each table's rows in the database at `path`, sorted, as text.
fn rows(path: &Path) -> Vec<(String, Vec<String>)> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut tables = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    let tables: Vec<String> = tables
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    tables
        .into_iter()
        .map(|table| {
            let mut statement = connection
                .prepare(&format!("SELECT * FROM \"{table}\""))
                .unwrap();
            let columns = statement.column_count();
            let mut rows: Vec<String> = statement
                .query_map([], |row| {
                    Ok((0..columns)
                        .map(|i| format!("{:?}", row.get_ref(i).unwrap()))
                        .collect::<Vec<_>>()
                        .join("|"))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            rows.sort();
            (table, rows)
        })
        .collect()
}

/// The file at `gz` gunzipped to `to`.
fn gunzip(gz: &Path, to: &Path) {
    let mut bytes = Vec::new();
    GzDecoder::new(fs::File::open(gz).unwrap())
        .read_to_end(&mut bytes)
        .unwrap();
    fs::write(to, bytes).unwrap();
}

/// A complete set named `name` in `nas`, holding one small file.
fn old_set(nas: &Path, name: &str) {
    fs::create_dir(nas.join(name)).unwrap();
    fs::write(nas.join(name).join("community.sqlite.gz"), b"old").unwrap();
}

#[test]
fn a_backup_writes_a_set_whose_files_gunzip_to_the_databases_rows() {
    let setup = setup("set", "");
    setup.fixture();
    let community = rows(&setup.data().join("community.sqlite"));
    let feedback = rows(&setup.data().join("feedback.sqlite"));
    // The sync's connection and a writer in the middle of a transaction, both open in WAL.
    let _sync = Community::open(setup.data()).unwrap();
    let writer = Connection::open(setup.data().join("community.sqlite")).unwrap();
    writer
        .execute_batch("PRAGMA foreign_keys = OFF; BEGIN IMMEDIATE; DELETE FROM request;")
        .unwrap();
    let summary = setup.back_up(&FakeClock::new()).unwrap();
    writer.execute_batch("ROLLBACK").unwrap();
    assert_eq!(names(&setup.nas), [SET_AT_START]);
    let set = setup.nas.join(SET_AT_START);
    // The downloads and Rediscover have never been used here, so they are skipped.
    assert_eq!(names(&set), ["community.sqlite.gz", "feedback.sqlite.gz"]);
    let restored = support::fresh_dir("backup", "set-restored");
    for (name, expected) in [
        ("community.sqlite", &community),
        ("feedback.sqlite", &feedback),
    ] {
        gunzip(&set.join(format!("{name}.gz")), &restored.join(name));
        assert_eq!(&rows(&restored.join(name)), expected, "{name}");
    }
    assert!(!community.iter().all(|(_, rows)| rows.is_empty()));
    let line = summary.to_string();
    assert!(line.contains(SET_AT_START), "{line}");
    assert!(line.contains("community.sqlite"), "{line}");
    // The working copies are gone; the lock files stay, as every lock file does.
    let data = names(setup.data());
    assert!(
        !data.iter().any(|name| name.starts_with("backup.work")),
        "{data:?}"
    );
    assert!(!data.contains(&"backup.failed".to_string()), "{data:?}");
}

#[test]
fn no_database_at_all_is_an_error_and_leaves_no_set() {
    let setup = setup("nothing", "");
    let error = setup.back_up(&FakeClock::new()).unwrap_err();
    assert!(matches!(error, BackupError::Nothing(_)), "{error:?}");
    assert_eq!(names(&setup.nas), Vec::<String>::new());
    let data = names(setup.data());
    assert!(!data.contains(&"backup.work".to_string()), "{data:?}");
    // The failure is kept for the status, with its time.
    let (at, message) = backup::last_failure(setup.data()).unwrap().unwrap();
    assert_eq!(at, START);
    assert_eq!(message, error.to_string());
}

#[test]
fn a_missing_folder_fails_with_its_path_and_creates_nothing() {
    let setup = setup("no-folder", "");
    setup.fixture();
    fs::remove_dir(&setup.nas).unwrap();
    let message = setup.back_up(&FakeClock::new()).unwrap_err().to_string();
    assert!(
        message.contains(&setup.nas.display().to_string()),
        "{message}"
    );
    assert!(!setup.nas.exists());
    // A file where the folder should be is no better.
    fs::write(&setup.nas, b"").unwrap();
    let error = setup.back_up(&FakeClock::new()).unwrap_err();
    assert!(matches!(error, BackupError::NoFolder(..)), "{error:?}");
    assert!(setup.nas.is_file());
}

#[test]
fn a_failed_run_leaves_no_complete_set_and_the_next_cleans_up_after_it() {
    let setup = setup("failed", "");
    setup.fixture();
    // A community file that isn't a database fails its copy.
    let community = setup.data().join("community.sqlite");
    let good = fs::read(&community).unwrap();
    for suffix in ["-wal", "-shm"] {
        let _ = fs::remove_file(setup.data().join(format!("community.sqlite{suffix}")));
    }
    fs::write(
        &community,
        b"not a database, not at all, not even close to one",
    )
    .unwrap();
    let error = setup.back_up(&FakeClock::new()).unwrap_err();
    assert!(matches!(error, BackupError::Database(_)), "{error:?}");
    assert!(error.to_string().contains("community"), "{error}");
    assert_eq!(names(&setup.nas), Vec::<String>::new());
    assert!(backup::last_failure(setup.data()).unwrap().is_some());
    // A crashed run's leftovers: a partial set and a working copy.
    let partial = setup.nas.join(format!("{SET_AT_START}.partial"));
    fs::create_dir(&partial).unwrap();
    fs::write(partial.join("community.sqlite.gz"), b"half").unwrap();
    let work = setup.data().join("backup.work");
    fs::create_dir(&work).unwrap();
    fs::write(work.join("community.sqlite"), b"half").unwrap();
    fs::write(&community, good).unwrap();
    setup.back_up(&clock_at(START + HOUR)).unwrap();
    assert_eq!(names(&setup.nas), ["backup-2027-01-15T090000Z"]);
    assert!(!work.exists());
    // The success clears the failure.
    assert_eq!(backup::last_failure(setup.data()).unwrap(), None);
}

#[test]
fn a_failure_record_that_can_t_be_removed_doesn_t_fail_a_complete_backup() {
    let setup = setup("unremoved", "");
    setup.fixture();
    // A folder where the failure file is can't be removed as a file.
    let failed = setup.data().join("backup.failed");
    fs::create_dir(&failed).unwrap();
    fs::write(failed.join("x"), b"").unwrap();
    let summary = setup.back_up(&FakeClock::new()).unwrap();
    assert_eq!(names(&setup.nas), [SET_AT_START]);
    let line = summary.to_string();
    assert!(line.contains(SET_AT_START), "{line}");
    assert!(
        line.contains(&format!(
            "the old failure record {} can't be removed",
            failed.display()
        )),
        "{line}"
    );
    assert!(failed.is_dir());
}

#[test]
fn keeps_the_newest_sets_and_leaves_every_other_name_alone() {
    let setup = setup("keep", "keep = 2\n");
    setup.fixture();
    old_set(&setup.nas, "backup-2027-01-13T080000Z");
    old_set(&setup.nas, "backup-2027-01-14T080000Z");
    old_set(&setup.nas, "backup-2027-01-12T080000Z");
    // Names that aren't a set's, a file with a set's name, and the owner's own folder.
    let others = [
        "backup-notes",
        "backup-2027-13-01T000000Z",
        "backup-2027-02-30T000000Z",
        "backup-2027-01-11T08000Z",
        "Backup-2027-01-10T080000Z",
        "photos",
    ];
    for name in others {
        fs::create_dir(setup.nas.join(name)).unwrap();
    }
    fs::write(setup.nas.join("backup-2027-01-09T080000Z"), b"a file").unwrap();
    let summary = setup.back_up(&FakeClock::new()).unwrap();
    assert!(
        summary.to_string().contains("deleted 2 older sets"),
        "{summary}"
    );
    let mut expected: Vec<String> = others.iter().map(ToString::to_string).collect();
    expected.extend([
        "backup-2027-01-09T080000Z".to_string(),
        "backup-2027-01-14T080000Z".to_string(),
        SET_AT_START.to_string(),
    ]);
    expected.sort();
    assert_eq!(names(&setup.nas), expected);
    let found = backup::found(&setup.nas).unwrap();
    assert_eq!(found.count, 2);
    let newest = found.newest.unwrap();
    assert_eq!(newest.at, START);
    let size: u64 = ["community.sqlite.gz", "feedback.sqlite.gz"]
        .iter()
        .map(|name| {
            fs::metadata(setup.nas.join(SET_AT_START).join(name))
                .unwrap()
                .len()
        })
        .sum();
    assert_eq!(newest.bytes, size);
}

#[test]
fn the_set_just_written_is_kept_when_the_clock_has_stepped_back() {
    // The clock reads earlier than a set already there, so the new set's name sorts first.
    let one = setup("clock-back", "keep = 1\n");
    one.fixture();
    old_set(&one.nas, "backup-2027-01-16T080000Z");
    let summary = one.back_up(&FakeClock::new()).unwrap();
    assert_eq!(names(&one.nas), [SET_AT_START]);
    assert!(summary.to_string().contains("deleted 1 "), "{summary}");
    // With two kept, the new set and the newest of the others stay.
    let two = setup("clock-back-two", "keep = 2\n");
    two.fixture();
    old_set(&two.nas, "backup-2027-01-16T080000Z");
    old_set(&two.nas, "backup-2027-01-17T080000Z");
    two.back_up(&FakeClock::new()).unwrap();
    assert_eq!(names(&two.nas), [SET_AT_START, "backup-2027-01-17T080000Z"]);
}

#[test]
fn two_backups_at_once_exclude_each_other() {
    let setup = setup("busy", "");
    setup.fixture();
    let held = catalog::backup::lock(setup.data()).unwrap();
    let error = setup.back_up(&FakeClock::new()).unwrap_err();
    assert!(matches!(error, BackupError::Busy(_)), "{error:?}");
    assert_eq!(names(&setup.nas), Vec::<String>::new());
    // Another backup running isn't a failure of this one.
    assert_eq!(backup::last_failure(setup.data()).unwrap(), None);
    drop(held);
    setup.back_up(&FakeClock::new()).unwrap();
}

#[test]
fn run_reads_the_table_from_the_file_and_refuses_without_one() {
    let setup = setup("run", "");
    setup.fixture();
    backup::run(&setup.config, &FakeClock::new()).unwrap();
    assert_eq!(names(&setup.nas), [SET_AT_START]);
    let text = fs::read_to_string(&setup.config.path).unwrap();
    let without = &text[..text.find("[backup]").unwrap()];
    fs::write(&setup.config.path, without).unwrap();
    let error = backup::run(&setup.config, &FakeClock::new()).unwrap_err();
    assert!(matches!(error, BackupError::NoTable(_)), "{error:?}");
    assert!(error.to_string().contains("[backup]"), "{error}");
}

/// A clock whose time moves only when a test sets it, and whose sleeps each report their
/// length with a sender that lets that one go.
struct Stepped {
    now: Mutex<SystemTime>,
    sleeps: Mutex<Sender<(Duration, Sender<()>)>>,
}

impl Stepped {
    fn new() -> (Arc<Self>, Receiver<(Duration, Sender<()>)>) {
        let (sleeping, sleeps) = mpsc::channel();
        let clock = Self {
            now: Mutex::new(clock::FakeClock::new().now()),
            sleeps: Mutex::new(sleeping),
        };
        (Arc::new(clock), sleeps)
    }

    fn advance(&self, seconds: i64) {
        *self.now.lock().unwrap() += Duration::from_secs(seconds.unsigned_abs());
    }
}

impl Clock for Stepped {
    fn now(&self) -> SystemTime {
        *self.now.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) {
        let (release, released) = mpsc::channel();
        self.sleeps
            .lock()
            .unwrap()
            .send((duration, release))
            .unwrap();
        // A sender dropped lets it go as well.
        let _ = released.recv();
    }
}

/// How long a test waits for what it expects, so that a missing one fails it.
const WAIT: Duration = Duration::from_secs(10);

/// `serve`'s thread for `setup`, on `clock`; the returned receiver has its log lines.
fn serving(setup: &Setup, clock: &Arc<Stepped>, requests: &Requests) -> Receiver<String> {
    let config = config::load(&setup.config.path).unwrap();
    let clock: Arc<dyn Clock> = Arc::clone(clock) as Arc<dyn Clock>;
    let requests = requests.clone();
    let (logged, lines) = mpsc::channel();
    thread::spawn(move || {
        backup::serve(&config, &clock, &requests, &mut |line| {
            let _ = logged.send(line.to_string());
        })
    });
    lines
}

/// The next sleep the thread starts.
fn next_sleep(sleeps: &Receiver<(Duration, Sender<()>)>) -> (Duration, Sender<()>) {
    sleeps.recv_timeout(WAIT).expect("the thread sleeps")
}

#[test]
fn the_daily_thread_backs_up_when_the_newest_set_is_a_day_old_and_not_before() {
    let setup = setup("daily", "daily = true\n");
    setup.fixture();
    // 23 hours old at the clock's start.
    old_set(&setup.nas, "backup-2027-01-14T090000Z");
    let (clock, sleeps) = Stepped::new();
    let lines = serving(&setup, &clock, &Requests::default());
    let (wait, release) = next_sleep(&sleeps);
    assert_eq!(wait, Duration::from_hours(1));
    assert_eq!(names(&setup.nas).len(), 1, "no backup before the day is up");
    assert!(lines.try_recv().is_err());
    clock.advance(HOUR);
    release.send(()).unwrap();
    let line = lines.recv_timeout(WAIT).unwrap();
    assert!(line.contains("backup-2027-01-15T090000Z"), "{line}");
    // Read again within the hour, though the next set is a day away.
    let (wait, _release) = next_sleep(&sleeps);
    assert_eq!(wait, Duration::from_hours(1));
    assert_eq!(names(&setup.nas).len(), 2);
}

#[test]
fn the_daily_thread_tries_again_an_hour_after_a_failure() {
    // No database yet, so each backup fails.
    let setup = setup("daily-failed", "daily = true\n");
    let (clock, sleeps) = Stepped::new();
    let lines = serving(&setup, &clock, &Requests::default());
    let line = lines.recv_timeout(WAIT).unwrap();
    assert!(line.starts_with("error: backup: "), "{line}");
    let (wait, release) = next_sleep(&sleeps);
    assert_eq!(wait, Duration::from_hours(1));
    // Half an hour on, a wake to read the table again doesn't try again.
    clock.advance(HOUR / 2);
    release.send(()).unwrap();
    let (wait, release) = next_sleep(&sleeps);
    assert_eq!(wait, Duration::from_mins(30));
    assert!(lines.try_recv().is_err());
    setup.fixture();
    clock.advance(HOUR / 2);
    release.send(()).unwrap();
    let line = lines.recv_timeout(WAIT).unwrap();
    assert!(line.contains("backup-2027-01-15T090000Z"), "{line}");
    let (wait, _release) = next_sleep(&sleeps);
    assert_eq!(wait, Duration::from_hours(1));
}

#[test]
fn a_backup_asked_for_runs_at_once_with_daily_off() {
    let setup = setup("asked", "");
    setup.fixture();
    let (clock, sleeps) = Stepped::new();
    let requests = Requests::default();
    let lines = serving(&setup, &clock, &requests);
    // Off: it only reads the table again each hour.
    let (wait, stale) = next_sleep(&sleeps);
    assert_eq!(wait, Duration::from_hours(1));
    assert_eq!(names(&setup.nas), Vec::<String>::new());
    requests.request();
    let line = lines.recv_timeout(WAIT).unwrap();
    assert!(line.contains(SET_AT_START), "{line}");
    assert_eq!(names(&setup.nas), [SET_AT_START]);
    // The sleep the request cut short wakes in time for the next wait, so no other starts;
    // when it ends, the thread reads the table, asks for nothing and sleeps again.
    assert!(sleeps.recv_timeout(Duration::from_millis(100)).is_err());
    drop(stale);
    let (wait, _release) = next_sleep(&sleeps);
    assert_eq!(wait, Duration::from_hours(1));
    assert!(lines.try_recv().is_err());
    assert!(!requests.pending());
}

#[test]
fn many_asks_in_a_row_leave_one_sleeper() {
    // No database, so each backup asked for fails at once and logs a line.
    let setup = setup("many-asks", "");
    let (clock, sleeps) = Stepped::new();
    let requests = Requests::default();
    let lines = serving(&setup, &clock, &requests);
    let (wait, _first) = next_sleep(&sleeps);
    assert_eq!(wait, Duration::from_hours(1));
    for _ in 0..50 {
        requests.request();
        let line = lines.recv_timeout(WAIT).unwrap();
        assert!(line.starts_with("error: backup: "), "{line}");
    }
    // The first sleep still wakes the thread in time for each wait after it, so none starts.
    let mut more = Vec::new();
    while let Ok(sleep) = sleeps.recv_timeout(Duration::from_millis(100)) {
        more.push(sleep);
    }
    assert_eq!(
        more.len(),
        0,
        "{:?}",
        more.iter().map(|(d, _)| d).collect::<Vec<_>>()
    );
}

#[test]
fn a_backup_asked_for_without_the_table_is_logged() {
    let setup = setup("asked-no-table", "");
    let text = fs::read_to_string(&setup.config.path).unwrap();
    let (clock, sleeps) = Stepped::new();
    let requests = Requests::default();
    let lines = serving(&setup, &clock, &requests);
    let _first = next_sleep(&sleeps);
    fs::write(&setup.config.path, &text[..text.find("[backup]").unwrap()]).unwrap();
    requests.request();
    let line = lines.recv_timeout(WAIT).unwrap();
    assert!(line.starts_with("error: backup: "), "{line}");
    assert!(line.contains("[backup]"), "{line}");
}

#[test]
fn a_save_turning_daily_on_takes_effect_at_once() {
    let setup = setup("saved", "");
    setup.fixture();
    let (clock, sleeps) = Stepped::new();
    let requests = Requests::default();
    let lines = serving(&setup, &clock, &requests);
    let _first = next_sleep(&sleeps);
    let mut table = setup.table();
    table.daily = true;
    config::save_backup(&setup.config.path, &table).unwrap();
    requests.reread();
    let line = lines.recv_timeout(WAIT).unwrap();
    assert!(line.contains(SET_AT_START), "{line}");
}

/// `count` words picked by a generator seeded with `seed`, so titles and names vary as real
/// ones do and the JSON doesn't compress better than real replies.
fn words(seed: u64, count: usize) -> String {
    const WORDS: [&str; 32] = [
        "night", "river", "electric", "garden", "silver", "dance", "machine", "summer", "broken",
        "heart", "city", "ocean", "fire", "dream", "velvet", "echo", "shadow", "golden", "radio",
        "winter", "stone", "light", "wild", "glass", "paper", "storm", "blue", "honey", "ghost",
        "neon", "desert", "moon",
    ];
    let mut state = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    (0..count)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            WORDS[usize::try_from(state >> 59).unwrap()]
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A reply's JSON of about 11 KB, shaped as Discogs's release replies are.
fn reply(id: u64) -> String {
    let tracks: Vec<String> = (1..=24)
        .map(|n| {
            format!(
                r#"{{"position": "A{n}", "type_": "track", "title": "{}", "duration": "{}:{:02}", "extraartists": [{{"name": "{}", "anv": "", "join": "", "role": "Guitar, Backing Vocals", "tracks": "", "id": {}, "resource_url": "https://api.discogs.com/artists/{}"}}]}}"#,
                words(id * 100 + n, 4),
                3 + n % 5,
                (n * 7 + id) % 60,
                words(id * 1000 + n, 2),
                id * 31 + n,
                id * 31 + n
            )
        })
        .collect();
    format!(
        r#"{{"id": {id}, "status": "Accepted", "year": {}, "resource_url": "https://api.discogs.com/releases/{id}", "uri": "https://www.discogs.com/release/{id}-Some-Artist-Some-Title", "artists": [{{"name": "Some Artist {}", "anv": "", "join": "", "role": "", "tracks": "", "id": {}, "resource_url": "https://api.discogs.com/artists/{}"}}], "artists_sort": "Some Artist", "labels": [{{"name": "A Label", "catno": "AL-{id}", "entity_type": "1", "entity_type_name": "Label", "id": 1234, "resource_url": "https://api.discogs.com/labels/1234"}}], "community": {{"have": {}, "want": {}, "rating": {{"count": {}, "average": 4.{}}}, "submitter": {{"username": "someone", "resource_url": "https://api.discogs.com/users/someone"}}, "data_quality": "Correct", "status": "Accepted"}}, "format_quantity": 1, "date_added": "2012-03-04T05:06:07-08:00", "date_changed": "2020-09-10T11:12:13-07:00", "num_for_sale": {}, "lowest_price": 12.5, "master_id": {}, "title": "Some Title {id}", "country": "UK", "released": "1979-06-00", "notes": "{}", "genres": ["Rock", "Electronic"], "styles": ["New Wave", "Synth-pop"], "tracklist": [{}], "identifiers": [{{"type": "Barcode", "value": "5 012345 678900"}}, {{"type": "Matrix / Runout", "value": "AL-{id}-A1 PORKY"}}]}}"#,
        1970 + id % 50,
        id % 997,
        id % 997,
        id % 997,
        id % 4000,
        id % 900,
        id % 300,
        id % 10,
        id % 40,
        id / 3,
        words(id, 420),
        tracks.join(", ")
    )
}

/// The budget: a backup of 100,000 replies of about 11 KB each, timed. Run it with
/// `cargo test --release -p features --test backup -- --ignored budget --nocapture`.
#[test]
#[ignore = "a benchmark: writes and backs up 100,000 replies"]
fn budget_of_a_backup_of_100k_replies() {
    use std::time::Instant;
    const REPLIES: u64 = 100_000;
    let setup = setup("budget", "");
    let started = Instant::now();
    {
        let mut db = Community::open(setup.data()).unwrap();
        let ids: Vec<u64> = (1..=REPLIES).collect();
        db.queue_releases(&ids, Tier::Library).unwrap();
        for id in ids {
            db.record(id, VALUES, &reply(id), START).unwrap();
        }
    }
    let source = fs::metadata(setup.data().join("community.sqlite"))
        .unwrap()
        .len();
    println!(
        "wrote {REPLIES} replies of about {} bytes in {:.1?}: community.sqlite is {source} bytes",
        reply(REPLIES / 2).len(),
        started.elapsed()
    );
    let started = Instant::now();
    let summary = setup.back_up(&FakeClock::new()).unwrap();
    let took = started.elapsed();
    let gz = fs::metadata(setup.nas.join(SET_AT_START).join("community.sqlite.gz"))
        .unwrap()
        .len();
    println!("{summary}");
    #[expect(clippy::cast_precision_loss, reason = "sizes shown to a few figures")]
    let (gz_share, rate) = (
        gz as f64 * 100.0 / source as f64,
        source as f64 / 1e6 / took.as_secs_f64(),
    );
    println!(
        "backup took {took:.1?}: {source} bytes to {gz} bytes of gzip ({gz_share:.1}%), \
         {rate:.0} MB/s of source"
    );
}
