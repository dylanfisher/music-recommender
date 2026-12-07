//! The history of plays (ADR 0045): each album's rise in plays and skips from one kept profile
//! to the next, by the UTC day the profile was kept, in `history.sqlite` in the data
//! directory. The profile holds only totals, and the kept one is replaced whole, so this is
//! the only record of when an album was played. It can't be rebuilt, so the backup takes it.
//! A day is counted in days since 1970-01-01, UTC.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use crate::error::DatabaseError;
use crate::sqlite::{self, Reading};

/// The database's file name inside the data directory.
pub(crate) const FILE_NAME: &str = "history.sqlite";

/// The database's name in its errors.
pub(crate) const NAME: &str = "history";

/// The lock file `open` holds while it checks, deletes and creates the database file.
pub(crate) const OPEN_LOCK_FILE: &str = "history.open.lock";

/// One row per album and day with a rise; two profiles kept on one day add to one row.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS rise (
    day INTEGER NOT NULL,
    key TEXT NOT NULL,
    plays INTEGER NOT NULL,
    skips INTEGER NOT NULL,
    PRIMARY KEY (day, key)
);
";

/// An album's rise on a day: what its plays and skips grew by, either possibly 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rise {
    /// The day, in days since 1970-01-01, UTC.
    pub day: i64,
    /// The album's `key` in the profile.
    pub key: String,
    /// What its plays grew by.
    pub plays: u64,
    /// What its skips grew by.
    pub skips: u64,
}

/// How much the history holds, for the status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    /// The days with a rise.
    pub days: u64,
    /// The albums with a rise.
    pub albums: u64,
}

/// An open history database.
pub struct History {
    path: PathBuf,
    connection: Connection,
}

impl History {
    /// Opens the history in `data_dir`, creating the file and its table if they don't exist.
    /// A file of another shape is deleted and started again, and a line says so on stderr.
    ///
    /// # Errors
    ///
    /// When `data_dir` isn't a directory, or the file can't be opened or set up.
    pub fn open(data_dir: &Path) -> Result<Self, DatabaseError> {
        let path = data_dir.join(FILE_NAME);
        let opened = sqlite::open(data_dir, &SPEC, sqlite::BUSY_TIMEOUT)
            .map_err(|error| DatabaseError::new(NAME, &path, error.boxed()))?;
        if opened.reset {
            eprintln!(
                "history database {}: its tables are from another version, so the file was \
                 deleted and started again with no plays",
                path.display()
            );
        }
        Ok(Self {
            path,
            connection: opened.connection,
        })
    }

    /// Opens the history in `data_dir` to read, and only read: it creates no file, deletes
    /// none and doesn't reset one of another shape (see `Reading`).
    ///
    /// # Errors
    ///
    /// When `data_dir` isn't a directory, the open lock can't be taken in time, or the file
    /// can't be opened.
    pub fn open_read_only(data_dir: &Path) -> Result<Reading<Self>, DatabaseError> {
        let path = data_dir.join(FILE_NAME);
        let reading = sqlite::open_read_only(data_dir, &SPEC, sqlite::BUSY_TIMEOUT)
            .map_err(|error| DatabaseError::new(NAME, &path, error.boxed()))?;
        Ok(reading.map(|connection| Self { path, connection }))
    }

    /// Begins a write that holds the database's write lock until it is committed or dropped,
    /// so a caller that reads what the rises are measured from inside it takes turns with
    /// every other writer, in this process or another.
    ///
    /// # Errors
    ///
    /// When the lock can't be taken within the busy timeout.
    pub fn recording(&mut self) -> Result<Recording<'_>, DatabaseError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| failure(&self.path, error))?;
        Ok(Recording {
            path: &self.path,
            transaction,
        })
    }

    /// The rises on `first_day` and after, by day and then key.
    ///
    /// # Errors
    ///
    /// When the read fails.
    pub fn since(&self, first_day: i64) -> Result<Vec<Rise>, DatabaseError> {
        let fail = |error| failure(&self.path, error);
        self.connection
            .prepare_cached(
                "SELECT day, key, plays, skips FROM rise WHERE day >= ?1 ORDER BY day, key",
            )
            .map_err(fail)?
            .query_map(params![first_day], |row| {
                Ok(Rise {
                    day: row.get(0)?,
                    key: row.get(1)?,
                    plays: row.get::<_, i64>(2)?.cast_unsigned(),
                    skips: row.get::<_, i64>(3)?.cast_unsigned(),
                })
            })
            .map_err(fail)?
            .collect::<rusqlite::Result<_>>()
            .map_err(fail)
    }

    /// The days and the albums with a rise.
    ///
    /// # Errors
    ///
    /// When the read fails.
    pub fn counts(&self) -> Result<Counts, DatabaseError> {
        self.connection
            .query_row(
                "SELECT COUNT(DISTINCT day), COUNT(DISTINCT key) FROM rise",
                [],
                |row| {
                    Ok(Counts {
                        days: row.get::<_, i64>(0)?.cast_unsigned(),
                        albums: row.get::<_, i64>(1)?.cast_unsigned(),
                    })
                },
            )
            .map_err(|error| failure(&self.path, error))
    }
}

/// A write to the history, begun by [`History::recording`]: nothing is kept until
/// [`Recording::commit`].
pub struct Recording<'a> {
    path: &'a Path,
    transaction: Transaction<'a>,
}

impl Recording<'_> {
    /// Adds `rise` to its album's row for its day, starting the row if there is none.
    ///
    /// # Errors
    ///
    /// When the write fails, or a count, or the day's sum with it, would pass
    /// 9,223,372,036,854,775,807, the most SQLite stores as an integer: the row is left as it
    /// was. The profile accepts any `u64` count, so this is where one too large is refused.
    pub fn add(&self, rise: &Rise) -> Result<(), DatabaseError> {
        let too_large = || {
            DatabaseError::new(
                NAME,
                self.path,
                format!(
                    "album {:?} on day {}: its plays or skips would pass {}, the most the \
                     history stores",
                    rise.key,
                    rise.day,
                    i64::MAX
                ),
            )
        };
        let (Ok(plays), Ok(skips)) = (i64::try_from(rise.plays), i64::try_from(rise.skips)) else {
            return Err(too_large());
        };
        // The update's condition keeps a sum within i64, which SQLite would otherwise turn
        // into a float.
        let changed = self
            .transaction
            .prepare_cached(
                "INSERT INTO rise (day, key, plays, skips) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (day, key) DO UPDATE SET
                 plays = plays + excluded.plays, skips = skips + excluded.skips
                 WHERE plays <= 9223372036854775807 - excluded.plays
                 AND skips <= 9223372036854775807 - excluded.skips",
            )
            .and_then(|mut statement| statement.execute(params![rise.day, rise.key, plays, skips]))
            .map_err(|error| failure(self.path, error))?;
        if changed == 0 {
            return Err(too_large());
        }
        Ok(())
    }

    /// Keeps what was added and lets go of the write lock.
    ///
    /// # Errors
    ///
    /// When the commit fails: nothing added is kept.
    pub fn commit(self) -> Result<(), DatabaseError> {
        self.transaction
            .commit()
            .map_err(|error| failure(self.path, error))
    }
}

/// The objects `SCHEMA` creates, read the first time they are needed.
static EXPECTED: sqlite::Expected = sqlite::Expected::new();

/// Where the history is and what it holds.
static SPEC: sqlite::Spec<'static> = sqlite::Spec {
    file_name: FILE_NAME,
    lock_file: OPEN_LOCK_FILE,
    schema: SCHEMA,
    later: "",
    expected: &EXPECTED,
};

fn failure(path: &Path, error: rusqlite::Error) -> DatabaseError {
    DatabaseError::new(NAME, path, error)
}
