//! The backup's part in the data directory (ADR 0039): the databases it copies, each copied
//! with `VACUUM INTO` without changing it, and the lock that lets one backup run at a time.
//! Where the copies go and how they are kept is the features crate's.

use std::path::Path;

use crate::community::{self, LockError, SyncLock, lock_running};
use crate::error::DatabaseError;
use crate::{download, feedback, history, not_now, sqlite};

/// The lock file a backup holds, so two can't run at once in any process.
const LOCK_FILE: &str = "backup.lock";

/// The lock file a backup also holds, which [`running`] probes (ADR 0021's pattern).
const RUNNING_FILE: &str = "backup.running";

/// A database the backup copies.
#[derive(Debug)]
pub struct Database {
    /// Its name in its errors.
    name: &'static str,
    /// Its file's name in the data directory.
    file_name: &'static str,
    /// The lock file its store's `open` holds while it checks, deletes and creates the file.
    lock_file: &'static str,
}

/// The databases that can't be rebuilt, in the order a backup copies them: the community
/// replies, the downloads with their ledger, the feedback, Rediscover's not-now marks and the
/// history of plays. The catalog, the scores, the seed lists, the lately list and the kept
/// profile are rebuilt from what the service doesn't own, and aren't here.
pub const DATABASES: [Database; 5] = [
    Database {
        name: community::NAME,
        file_name: community::FILE_NAME,
        lock_file: community::OPEN_LOCK_FILE,
    },
    Database {
        name: download::NAME,
        file_name: download::FILE_NAME,
        lock_file: download::OPEN_LOCK_FILE,
    },
    Database {
        name: feedback::NAME,
        file_name: feedback::FILE_NAME,
        lock_file: feedback::OPEN_LOCK_FILE,
    },
    Database {
        name: not_now::NAME,
        file_name: not_now::FILE_NAME,
        lock_file: not_now::OPEN_LOCK_FILE,
    },
    Database {
        name: history::NAME,
        file_name: history::FILE_NAME,
        lock_file: history::OPEN_LOCK_FILE,
    },
];

impl Database {
    /// Its file's name in the data directory, `community.sqlite`.
    #[must_use]
    pub fn file_name(&self) -> &'static str {
        self.file_name
    }

    /// Copies the database in `data_dir` to `to`, which must not exist, as one consistent
    /// read while `serve` may be writing it, from a read-only connection: the file is never
    /// created, reset or changed. Returns false, copying nothing, when there is no file:
    /// the database has never been used.
    ///
    /// # Errors
    ///
    /// When `data_dir` isn't a directory, the open lock can't be taken in time, or the copy
    /// fails; `to` may then be left part written.
    pub fn copy(&self, data_dir: &Path, to: &Path) -> Result<bool, DatabaseError> {
        sqlite::vacuum_into(
            data_dir,
            self.file_name,
            self.lock_file,
            to,
            sqlite::BUSY_TIMEOUT,
        )
        .map_err(|error| {
            DatabaseError::new(self.name, &data_dir.join(self.file_name), error.boxed())
        })
    }
}

/// Takes the lock a backup holds, on `backup.lock` in `data_dir`, without waiting, and while
/// it holds that `backup.running`, which [`running`] probes.
///
/// # Errors
///
/// When another process holds it, or a lock file can't be opened or locked.
pub fn lock(data_dir: &Path) -> Result<SyncLock, LockError> {
    lock_running(data_dir.join(LOCK_FILE), data_dir.join(RUNNING_FILE))
}

/// Whether a backup is running in `data_dir`, found without waiting and without creating the
/// lock file.
///
/// # Errors
///
/// When the lock file exists but can't be opened or locked.
pub fn running(data_dir: &Path) -> Result<bool, LockError> {
    community::running(data_dir.join(RUNNING_FILE))
}
