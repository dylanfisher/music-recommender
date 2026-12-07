//! The backup's part in the data directory: each database it copies, the copy taken while a
//! writer holds the file open in WAL, a database never used, and the lock two backups share.

#[path = "support/dir.rs"]
mod dir;

use std::path::Path;

use catalog::backup::{self, DATABASES};
use catalog::community::{Community, LockError, Tier, Values};
use catalog::feedback::{Feedback, Kind, Verdict};
use dir::data_dir;
use rusqlite::{Connection, OpenFlags};

const VALUES: Values = Values {
    rating_average: 3.5,
    rating_count: 4,
    have: 10,
    want: 2,
    num_for_sale: None,
    lowest_price: None,
};

/// Each table's rows in the database at `path`, in rowid order, as text.
fn rows(path: &Path) -> Vec<(String, Vec<String>)> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut tables = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    let names: Vec<String> = tables
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    names
        .into_iter()
        .map(|name| {
            let mut statement = connection
                .prepare(&format!("SELECT * FROM \"{name}\""))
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
            (name, rows)
        })
        .collect()
}

#[test]
fn copies_the_five_databases_that_cant_be_rebuilt_by_their_own_names() {
    let names: Vec<&str> = DATABASES.iter().map(backup::Database::file_name).collect();
    assert_eq!(
        names,
        [
            "community.sqlite",
            "downloads.sqlite",
            "feedback.sqlite",
            "rediscover.sqlite",
            "history.sqlite"
        ]
    );
}

#[test]
fn a_copy_holds_what_was_committed_while_a_writer_holds_the_file_in_wal() {
    let data = data_dir("backup", "wal");
    let out = data.join("out");
    std::fs::create_dir(&out).unwrap();
    let mut db = Community::open(&data).unwrap();
    db.queue_releases(&[1, 2, 3], Tier::Library).unwrap();
    db.record(1, VALUES, r#"{"id": 1}"#, 100).unwrap();
    let committed = rows(&data.join("community.sqlite"));
    // A second writer in the middle of a transaction it hasn't committed.
    let writer = Connection::open(data.join("community.sqlite")).unwrap();
    let mode: String = writer
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    writer
        .execute_batch("PRAGMA foreign_keys = OFF; BEGIN IMMEDIATE; DELETE FROM request;")
        .unwrap();
    let community = &DATABASES[0];
    let copy = out.join(community.file_name());
    assert!(community.copy(&data, &copy).unwrap());
    assert_eq!(rows(&copy), committed);
    assert!(!committed.iter().all(|(_, rows)| rows.is_empty()));
    writer.execute_batch("ROLLBACK").unwrap();
    // The source is as it was, and still a database its store opens.
    drop(db);
    assert_eq!(rows(&data.join("community.sqlite")), committed);
    Community::open(&data).unwrap();
}

#[test]
fn copies_a_database_of_any_shape_and_changes_nothing() {
    let data = data_dir("backup", "feedback");
    let mut db = Feedback::open(&data).unwrap();
    db.set(Kind::Release, 7, Verdict::NotInterested, 100)
        .unwrap();
    drop(db);
    let before = dir_files(&data);
    let source = std::fs::read(data.join("feedback.sqlite")).unwrap();
    let copy = data_dir("backup", "feedback-out").join("feedback.sqlite");
    assert!(DATABASES[2].copy(&data, &copy).unwrap());
    assert_eq!(rows(&copy), rows(&data.join("feedback.sqlite")));
    assert_eq!(std::fs::read(data.join("feedback.sqlite")).unwrap(), source);
    // A read-only reader of a WAL file leaves SQLite's `-shm` and `-wal`, as the status's
    // reads do; nothing else is new.
    let mut after = dir_files(&data);
    after.retain(|name| !name.ends_with("-shm") && !name.ends_with("-wal"));
    assert_eq!(after, before);
}

#[test]
fn a_database_never_used_is_not_copied_and_nothing_is_created() {
    let data = data_dir("backup", "missing");
    let copy = data.join("copy.sqlite");
    for database in &DATABASES {
        assert!(
            !database.copy(&data, &copy).unwrap(),
            "{}",
            database.file_name()
        );
    }
    assert_eq!(dir_files(&data), Vec::<String>::new());
}

#[test]
fn a_copy_names_the_database_when_it_fails() {
    let data = data_dir("backup", "fails");
    Feedback::open(&data).unwrap();
    // The folder for the copy doesn't exist.
    let error = DATABASES[2]
        .copy(&data, &data.join("nowhere/feedback.sqlite"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("feedback database"), "{error}");
    assert!(error.contains("feedback.sqlite"), "{error}");
}

#[test]
fn two_backups_exclude_each_other_and_the_probe_sees_one() {
    let data = data_dir("backup", "lock");
    assert!(!backup::running(&data).unwrap());
    // The probe creates nothing.
    assert_eq!(dir_files(&data), Vec::<String>::new());
    let held = backup::lock(&data).unwrap();
    assert!(backup::running(&data).unwrap());
    assert!(matches!(backup::lock(&data), Err(LockError::Busy(_))));
    drop(held);
    assert!(!backup::running(&data).unwrap());
    backup::lock(&data).unwrap();
}

/// The names in `dir`, sorted.
fn dir_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}
