//! The backups (ADR 0039): a gzip of each database that can't be rebuilt, written as one set
//! to the `[backup]` folder, the older sets past `keep` deleted, and `serve`'s thread that
//! backs up daily or when asked.
//!
//! A set is a folder `backup-<UTC time>` (`backup-2026-12-05T031500Z`), written as
//! `<name>.partial` and renamed when every file in it is synced. Each database is copied
//! with `VACUUM INTO` to `backup.work/` in the data directory, on local disk, then gzipped
//! from there to the set, and the copy deleted. Only folders named exactly as a set, or as a
//! set's `.partial`, are ever deleted in the backup folder, and the folder itself is never
//! created: a NAS that isn't mounted fails the backup.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use catalog::backup::DATABASES;
use catalog::community::LockError;
use catalog::error::DatabaseError;
use config::{Backup, Config, ConfigError};
use flate2::Compression;
use flate2::write::GzEncoder;
use primitives::date::Utc;

use crate::clock::{Clock, unix_seconds};
use crate::fetch::RETRY_AFTER_FAILURE;

/// The folder in the data directory the copies are written to before they are gzipped.
const WORK_DIR: &str = "backup.work";

/// The file in the data directory that holds the last failure: its time in Unix seconds on
/// the first line, its message after.
const FAILED_FILE: &str = "backup.failed";

/// The start of every set's name.
const PREFIX: &str = "backup-";

/// What a set's folder is called until every file in it is written.
const PARTIAL: &str = ".partial";

/// The copies' extension in a set.
const GZ: &str = ".gz";

/// A daily backup runs when the newest set is this old.
const DAILY: Duration = Duration::from_hours(24);

/// The longest `serve`'s thread waits before it reads the table again.
const CHECK_EVERY: Duration = Duration::from_hours(1);

/// Writes to the backup folder in pieces this large, as large writes suit SMB.
const WRITE_BUFFER: usize = 1 << 20;

/// What a backup wrote.
#[derive(Debug)]
pub struct Summary {
    /// The set's folder.
    pub set: PathBuf,
    /// The databases copied, by file name, each with its gzip's size in bytes.
    pub files: Vec<(&'static str, u64)>,
    /// How many older sets were deleted.
    pub deleted: usize,
    /// The last failure's file and why it couldn't be removed after this success: the set
    /// is complete all the same, and the status shows the old failure until a later
    /// success removes it.
    pub unremoved_failure: Option<(PathBuf, io::Error)>,
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.files.iter().map(|(name, _)| *name).collect();
        let bytes = self.files.iter().map(|(_, bytes)| bytes).sum();
        write!(
            f,
            "backup: wrote {} ({}), {}",
            self.set.display(),
            names.join(", "),
            size_words(bytes)
        )?;
        match self.deleted {
            0 => {}
            1 => write!(f, "; deleted 1 older set")?,
            n => write!(f, "; deleted {n} older sets")?,
        }
        match &self.unremoved_failure {
            None => Ok(()),
            Some((path, error)) => write!(
                f,
                "; the old failure record {} can't be removed: {error}",
                path.display()
            ),
        }
    }
}

/// Why a backup didn't run or didn't finish. No complete set is left by one, and the
/// owner's databases are never changed by one.
#[derive(Debug)]
pub enum BackupError {
    /// The config has no `[backup]` table. Holds the config file's path.
    NoTable(PathBuf),
    /// The config file no longer loads.
    Config(ConfigError),
    /// Another backup holds the lock. Holds the lock file's path.
    Busy(PathBuf),
    /// The lock file can't be opened or locked.
    Lock(PathBuf, io::Error),
    /// The backup folder is missing or isn't a folder; the error is the one reading it gave,
    /// if any.
    NoFolder(PathBuf, Option<io::Error>),
    /// The data directory has none of the databases. Holds its path.
    Nothing(PathBuf),
    /// A database couldn't be copied.
    Database(DatabaseError),
    /// A file or folder couldn't be written, renamed or deleted. Holds its path.
    File(PathBuf, io::Error),
    /// The set is complete, but an older one couldn't be deleted. Holds the old set's path.
    Prune(PathBuf, io::Error),
    /// A backup that failed with the first error, whose failure couldn't be kept for the
    /// status in the file at the path.
    Unrecorded(Box<BackupError>, PathBuf, io::Error),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoTable(config) => write!(
                f,
                "{}: no [backup] table, so there is no folder to back up to; set the folder \
                 on the status page or add the table with `dir`",
                config.display()
            ),
            Self::Config(error) => error.fmt(f),
            Self::Busy(path) => write!(
                f,
                "another backup is running (it holds {}); wait for it to end",
                path.display()
            ),
            Self::NoFolder(dir, None) => write!(
                f,
                "{}: the backup folder isn't a folder; is the NAS mounted?",
                dir.display()
            ),
            Self::NoFolder(dir, Some(error)) => write!(
                f,
                "{}: the backup folder can't be read ({error}); is the NAS mounted?",
                dir.display()
            ),
            Self::Nothing(data_dir) => write!(
                f,
                "{}: none of the databases a backup copies exists yet, so there is nothing \
                 to back up",
                data_dir.display()
            ),
            Self::Database(error) => error.fmt(f),
            Self::Lock(path, error) | Self::File(path, error) => {
                write!(f, "{}: {error}", path.display())
            }
            Self::Prune(path, error) => write!(
                f,
                "the set is written, but the older set {} can't be deleted: {error}",
                path.display()
            ),
            Self::Unrecorded(error, path, io) => write!(
                f,
                "{error}; and the failure can't be kept in {}: {io}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for BackupError {}

impl From<LockError> for BackupError {
    fn from(error: LockError) -> Self {
        match error {
            LockError::Busy(path) => Self::Busy(path),
            LockError::Io(path, error) => Self::Lock(path, error),
        }
    }
}

impl From<DatabaseError> for BackupError {
    fn from(error: DatabaseError) -> Self {
        Self::Database(error)
    }
}

/// One backup with the `[backup]` table read from the config file now: what
/// `music-recommender backup` runs.
///
/// # Errors
///
/// When the config file no longer loads or has no `[backup]` table, or as [`back_up`] fails.
pub fn run(config: &Config, clock: &dyn Clock) -> Result<Summary, BackupError> {
    let backup = config::backup(&config.path)
        .map_err(BackupError::Config)?
        .ok_or_else(|| BackupError::NoTable(config.path.clone()))?;
    back_up(&config.data_dir, &backup, clock)
}

/// Backs up the databases in `data_dir` to a new set in `backup.dir`, named for the clock's
/// time, then deletes all sets but that one and the newest `backup.keep - 1` of the others.
/// A failure is kept for the status, and a success deletes the last one kept; a backup
/// refused because another one runs isn't a failure of a backup and isn't kept.
///
/// # Errors
///
/// When the folder is missing or isn't a folder, another backup runs, none of the databases
/// exists, or a copy, a write or a delete fails. No complete set is left by a failure.
pub(crate) fn back_up(
    data_dir: &Path,
    backup: &Backup,
    clock: &dyn Clock,
) -> Result<Summary, BackupError> {
    let failed = data_dir.join(FAILED_FILE);
    match attempt(data_dir, backup, clock) {
        Ok(mut summary) => {
            match fs::remove_file(&failed) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    summary.unremoved_failure = Some((failed, error));
                }
                _ => {}
            }
            Ok(summary)
        }
        Err(error @ (BackupError::Busy(_) | BackupError::Lock(..))) => Err(error),
        Err(error) => {
            let at = unix_seconds(clock.now());
            match record_failure(&failed, at, &error.to_string()) {
                Ok(()) => Err(error),
                Err(io) => Err(BackupError::Unrecorded(Box::new(error), failed, io)),
            }
        }
    }
}

/// The backup itself, without keeping its failure.
fn attempt(data_dir: &Path, backup: &Backup, clock: &dyn Clock) -> Result<Summary, BackupError> {
    let dir = &backup.dir;
    match fs::metadata(dir) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(BackupError::NoFolder(dir.clone(), None)),
        Err(error) => return Err(BackupError::NoFolder(dir.clone(), Some(error))),
    }
    let _lock = catalog::backup::lock(data_dir)?;
    let work = data_dir.join(WORK_DIR);
    remove_dir(&work)?;
    let partials = names_in(dir, |name| partial_at(name).is_some())
        .map_err(|error| BackupError::File(dir.clone(), error))?;
    for partial in partials {
        remove_dir(&dir.join(partial))?;
    }
    let name = set_name(unix_seconds(clock.now()));
    let set = dir.join(&name);
    if set
        .try_exists()
        .map_err(|error| BackupError::File(set.clone(), error))?
    {
        return Err(BackupError::File(
            set,
            io::Error::new(io::ErrorKind::AlreadyExists, "a set of this time exists"),
        ));
    }
    let partial = dir.join(format!("{name}{PARTIAL}"));
    create_dir(&partial)?;
    let written = create_dir(&work).and_then(|()| write_set(data_dir, &work, &partial));
    // The copies are as large as the databases; they go whatever happened.
    let cleaned = remove_dir(&work);
    let files = match (written, cleaned) {
        (Ok(files), Ok(())) if !files.is_empty() => files,
        (written, cleaned) => {
            let _ = remove_dir(&partial);
            written?;
            cleaned?;
            return Err(BackupError::Nothing(data_dir.to_path_buf()));
        }
    };
    if let Err(error) = fs::rename(&partial, &set) {
        let _ = remove_dir(&partial);
        return Err(BackupError::File(partial, error));
    }
    let deleted = prune(dir, &name, backup.keep)?;
    Ok(Summary {
        set,
        files,
        deleted,
        unremoved_failure: None,
    })
}

/// Copies each database in `data_dir` that exists into `work` and gzips it into `set`,
/// deleting the copy; returns the files written, empty when none exists.
fn write_set(
    data_dir: &Path,
    work: &Path,
    set: &Path,
) -> Result<Vec<(&'static str, u64)>, BackupError> {
    let mut files = Vec::new();
    for database in &DATABASES {
        let name = database.file_name();
        let copy = work.join(name);
        if !database.copy(data_dir, &copy)? {
            continue;
        }
        let gz = set.join(format!("{name}{GZ}"));
        let bytes = gzip(&copy, &gz).map_err(|error| BackupError::File(gz, error))?;
        fs::remove_file(&copy).map_err(|error| BackupError::File(copy, error))?;
        files.push((name, bytes));
    }
    Ok(files)
}

/// Gzips the file at `from` to a new file at `to` in a stream, synced, and returns its size.
fn gzip(from: &Path, to: &Path) -> io::Result<u64> {
    let mut source = BufReader::new(File::open(from)?);
    let out = BufWriter::with_capacity(WRITE_BUFFER, File::create_new(to)?);
    let mut encoder = GzEncoder::new(out, Compression::default());
    io::copy(&mut source, &mut encoder)?;
    let file = encoder
        .finish()?
        .into_inner()
        .map_err(io::IntoInnerError::into_error)?;
    file.sync_all()?;
    Ok(file.metadata()?.len())
}

/// Deletes all complete sets in `dir` but `written`, the set this run wrote, and the newest
/// `keep - 1` of the others, and returns how many it deleted. `written` is kept whatever its
/// name says: after the clock steps back it sorts older than a set already there.
fn prune(dir: &Path, written: &str, keep: u32) -> Result<usize, BackupError> {
    let mut sets = sets(dir).map_err(|error| BackupError::File(dir.to_path_buf(), error))?;
    sets.retain(|set| set.name != written);
    let others = usize::try_from(keep)
        .unwrap_or(usize::MAX)
        .saturating_sub(1);
    let old = sets.len().saturating_sub(others);
    for set in &sets[..old] {
        let path = dir.join(&set.name);
        fs::remove_dir_all(&path).map_err(|error| BackupError::Prune(path, error))?;
    }
    Ok(old)
}

/// A complete set in the backup folder.
#[derive(Debug, PartialEq, Eq)]
struct Set {
    /// Its folder's name.
    name: String,
    /// The time it is named for, in Unix seconds.
    at: i64,
}

/// The complete sets in `dir`, oldest first: the folders whose names are exactly a set's.
fn sets(dir: &Path) -> io::Result<Vec<Set>> {
    let mut sets: Vec<Set> = names_in(dir, |name| set_at(name).is_some())?
        .into_iter()
        .filter_map(|name| set_at(&name).map(|at| Set { name, at }))
        .collect();
    sets.sort_by_key(|set| set.at);
    Ok(sets)
}

/// The names of the folders in `dir` that `wanted` takes; a file is never one.
fn names_in(dir: &Path, wanted: impl Fn(&str) -> bool) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if wanted(&name) && entry.file_type()?.is_dir() {
            names.push(name);
        }
    }
    Ok(names)
}

/// The set's name for a backup at `at`, Unix seconds: `backup-2026-12-05T031500Z`. It sorts
/// by time and has no colon, which SMB refuses.
fn set_name(at: i64) -> String {
    let utc = Utc::from_unix(at);
    format!(
        "{PREFIX}{:04}-{:02}-{:02}T{:02}{:02}{:02}Z",
        utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second
    )
}

/// The time a set named `name` is of, `None` unless `name` is exactly a set's name: the time
/// read from it must give the same name back.
fn set_at(name: &str) -> Option<i64> {
    let time = name.strip_prefix(PREFIX)?;
    // Digits only: `parse` would also take a sign.
    let digits = |range: std::ops::Range<usize>| -> Option<u32> {
        let part = time.get(range)?;
        if part.bytes().all(|b| b.is_ascii_digit()) {
            part.parse().ok()
        } else {
            None
        }
    };
    let utc = Utc {
        year: i64::from(digits(0..4)?),
        month: digits(5..7)?,
        day: digits(8..10)?,
        hour: digits(11..13)?,
        minute: digits(13..15)?,
        second: digits(15..17)?,
    };
    let at = utc.unix();
    (set_name(at) == name).then_some(at)
}

/// The time of the set `name` is the `.partial` of, `None` unless it is exactly one.
fn partial_at(name: &str) -> Option<i64> {
    set_at(name.strip_suffix(PARTIAL)?)
}

/// Creates the folder at `path`, which must not exist.
fn create_dir(path: &Path) -> Result<(), BackupError> {
    fs::create_dir(path).map_err(|error| BackupError::File(path.to_path_buf(), error))
}

/// Deletes the folder at `path` and what it holds, if it exists.
fn remove_dir(path: &Path) -> Result<(), BackupError> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(BackupError::File(path.to_path_buf(), error))
        }
        _ => Ok(()),
    }
}

/// Writes the last failure to `path`, through a file beside it renamed over it, so a reader
/// never sees half of one.
fn record_failure(path: &Path, at: i64, message: &str) -> io::Result<()> {
    let mut next = path.as_os_str().to_owned();
    next.push(".next");
    let next = PathBuf::from(next);
    fs::write(&next, format!("{at}\n{message}"))?;
    fs::rename(&next, path)
}

/// The last failure kept in `data_dir`, as its time in Unix seconds and its message; `None`
/// when the last backup worked or none has failed.
///
/// # Errors
///
/// When the file exists but can't be read or isn't one this module wrote.
pub fn last_failure(data_dir: &Path) -> io::Result<Option<(i64, String)>> {
    let path = data_dir.join(FAILED_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let (at, message) = text.split_once('\n').unwrap_or((&text, ""));
    let at = at.parse().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: its first line isn't a time", path.display()),
        )
    })?;
    Ok(Some((at, message.to_string())))
}

/// The complete sets in a backup folder, for the status.
#[derive(Debug, PartialEq, Eq)]
pub struct Sets {
    /// How many there are.
    pub count: usize,
    /// The newest, `None` when there is none.
    pub newest: Option<Newest>,
}

/// The newest complete set, the last backup that worked.
#[derive(Debug, PartialEq, Eq)]
pub struct Newest {
    /// The time it is named for, in Unix seconds.
    pub at: i64,
    /// The total size of its files, in bytes.
    pub bytes: u64,
}

/// The complete sets in `dir`.
///
/// # Errors
///
/// When `dir` or the newest set's folder can't be read: a NAS that isn't mounted.
pub fn found(dir: &Path) -> io::Result<Sets> {
    let sets = sets(dir)?;
    let newest = match sets.last() {
        None => None,
        Some(set) => {
            let mut bytes = 0;
            for entry in fs::read_dir(dir.join(&set.name))? {
                bytes += entry?.metadata()?.len();
            }
            Some(Newest { at: set.at, bytes })
        }
    };
    Ok(Sets {
        count: sets.len(),
        newest,
    })
}

/// A size in bytes in words, to three figures: `512 bytes`, `1.21 MB`, `10.9 GB`.
#[must_use]
pub(crate) fn size_words(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    #[expect(clippy::cast_precision_loss, reason = "a size shown to three figures")]
    let mut size = bytes as f64 / 1000.0;
    let mut unit = 0;
    while size >= 999.5 && unit + 1 < UNITS.len() {
        size /= 1000.0;
        unit += 1;
    }
    let decimals = if size < 9.995 {
        2
    } else {
        usize::from(size < 99.95)
    };
    format!("{size:.decimals$} {}", UNITS[unit])
}

/// The asks for a backup that `serve`'s backup thread waits on: the status page's "Back up
/// now" makes one, and a save of the settings wakes it to read them. Clones share them.
#[derive(Clone, Default)]
pub struct Requests(Arc<Shared>);

/// What clones of `Requests` share.
#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

/// The asks and the thread's wait, under one lock.
#[derive(Default)]
struct State {
    /// A backup is asked for and hasn't started.
    asked: bool,
    /// The thread is to read the table again: a save, or its wait is over.
    woken: bool,
    /// The thread is in `wait`, so a sleeper that ends now wakes it.
    waiting: bool,
    /// When each sleeper thread outstanding wakes, by the clock.
    sleepers: Vec<SystemTime>,
}

impl Requests {
    /// Asks for a backup now, whatever the table's `daily`. Asked again before it starts,
    /// it is still one.
    pub fn request(&self) {
        lock(&self.0.state).asked = true;
        self.0.wake.notify_one();
    }

    /// Wakes the thread to read the table again, after a save.
    pub fn reread(&self) {
        lock(&self.0.state).woken = true;
        self.0.wake.notify_one();
    }

    /// Whether a backup is asked for and hasn't started.
    #[must_use]
    pub fn pending(&self) -> bool {
        lock(&self.0.state).asked
    }

    /// Takes the ask, if any, and the wake with it.
    fn take(&self) -> bool {
        let mut state = lock(&self.0.state);
        state.woken = false;
        std::mem::take(&mut state.asked)
    }

    /// Waits until a backup is asked for, the thread is woken, or `clock` has waited
    /// `duration`, perhaps less. The clock waits on a sleeper thread of its own, since a
    /// clock's wait can't be cut short, and one is started only when no sleeper outstanding
    /// wakes by the time this wait needs: a wait cut short leaves its sleeper running, and a
    /// client posting the forms in a loop would otherwise start one per post. A sleeper that
    /// ends while the thread waits wakes it, even before the time needed, and the thread
    /// reads the table and waits again.
    fn wait(&self, clock: &Arc<dyn Clock>, duration: Duration) {
        let wakes = clock.now() + duration;
        let mut state = lock(&self.0.state);
        if !state.sleepers.iter().any(|sleeper| *sleeper <= wakes) {
            state.sleepers.push(wakes);
            let requests = self.clone();
            let clock = Arc::clone(clock);
            thread::spawn(move || {
                clock.sleep(duration);
                let mut state = lock(&requests.0.state);
                if let Some(at) = state.sleepers.iter().position(|sleeper| *sleeper == wakes) {
                    state.sleepers.swap_remove(at);
                }
                if state.waiting {
                    state.woken = true;
                    drop(state);
                    requests.0.wake.notify_one();
                }
            });
        }
        state.waiting = true;
        let mut state = self
            .0
            .wake
            .wait_while(state, |state| !state.asked && !state.woken)
            .unwrap_or_else(PoisonError::into_inner);
        state.waiting = false;
    }
}

// A panic while holding the lock leaves whole fields, so the poison carries nothing.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `serve`'s backup thread. Each time round it reads the `[backup]` table from the config
/// file: with `daily = true` it backs up when the newest complete set is a day old or there
/// is none, and an hour after a failure; with the table absent or `daily = false`, only
/// when `requests` asks, which it does at once in any case. It reads the table again at
/// least hourly and when a save wakes it. Each outcome is logged.
pub fn serve(
    config: &Config,
    clock: &Arc<dyn Clock>,
    requests: &Requests,
    log: &mut dyn FnMut(&str),
) -> ! {
    let mut last = Last::default();
    loop {
        let asked = requests.take();
        let wait = round(config, clock.as_ref(), asked, &mut last, log);
        requests.wait(clock, wait);
    }
}

/// What `serve` remembers between rounds.
#[derive(Default)]
struct Last {
    /// When the next scheduled try may run after a failure, in Unix seconds.
    retry_at: Option<i64>,
    /// When the last backup that worked ran, for a folder that can't be read right after.
    success: Option<i64>,
}

/// One round of `serve`: the backups that are due or asked for, and then how long to wait.
fn round(
    config: &Config,
    clock: &dyn Clock,
    mut asked: bool,
    last: &mut Last,
    log: &mut dyn FnMut(&str),
) -> Duration {
    loop {
        let backup = match config::backup(&config.path) {
            Ok(Some(backup)) => backup,
            Ok(None) => {
                if asked {
                    let error = BackupError::NoTable(config.path.clone());
                    log(&format!("error: backup: {error}"));
                }
                return CHECK_EVERY;
            }
            Err(error) => {
                log(&format!("error: backup: {error}"));
                return CHECK_EVERY;
            }
        };
        let now = unix_seconds(clock.now());
        let next = backup.daily.then(|| next_daily(&backup.dir, last));
        if !asked && next.is_none_or(|next| next > now) {
            let seconds = next.map_or(u64::MAX, |next| next.abs_diff(now));
            return Duration::from_secs(seconds).min(CHECK_EVERY);
        }
        match back_up(&config.data_dir, &backup, clock) {
            Ok(summary) => {
                log(&summary.to_string());
                last.retry_at = None;
                last.success = Some(unix_seconds(clock.now()));
            }
            Err(error) => {
                log(&format!("error: backup: {error}"));
                let wait = i64::try_from(RETRY_AFTER_FAILURE.as_secs()).unwrap_or(i64::MAX);
                last.retry_at = Some(unix_seconds(clock.now()).saturating_add(wait));
            }
        }
        asked = false;
    }
}

/// When the next daily backup is due, in Unix seconds: a day after the newest complete set,
/// now when there is none, and not before the retry after a failure. A folder that can't be
/// read is due now, so the backup fails and says why, unless a backup worked within the day.
fn next_daily(dir: &Path, last: &Last) -> i64 {
    let day = i64::try_from(DAILY.as_secs()).unwrap_or(i64::MAX);
    let newest = match sets(dir) {
        Ok(sets) => sets.last().map(|set| set.at),
        Err(_) => last.success,
    };
    let due = newest.map_or(i64::MIN, |at| at.saturating_add(day));
    due.max(last.retry_at.unwrap_or(i64::MIN))
}

#[cfg(test)]
mod tests {
    use super::{partial_at, set_at, set_name, size_words};

    #[test]
    fn a_set_s_name_is_its_utc_time_and_reads_back() {
        // 2027-01-15 08:00:00 UTC.
        assert_eq!(set_name(1_800_000_000), "backup-2027-01-15T080000Z");
        assert_eq!(set_at("backup-2027-01-15T080000Z"), Some(1_800_000_000));
        assert_eq!(
            partial_at("backup-2027-01-15T080000Z.partial"),
            Some(1_800_000_000)
        );
        for name in [
            "backup-2027-01-15T080000",
            "backup-2027-01-15T080000Z.partial",
            "backup-2027-01-15T08:00:00Z",
            "backup-2027-02-29T000000Z",
            "backup-2027-01-15T240000Z",
            "backup-+027-01-15T080000Z",
            "backup-2027-01-15T080000Zx",
            "Backup-2027-01-15T080000Z",
            "backup-",
        ] {
            assert_eq!(set_at(name), None, "{name}");
        }
        assert_eq!(partial_at("backup-2027-01-15T080000Z"), None);
    }

    #[test]
    fn sizes_in_words() {
        assert_eq!(size_words(512), "512 bytes");
        assert_eq!(size_words(1_210_000), "1.21 MB");
        assert_eq!(size_words(10_900_000_000), "10.9 GB");
        assert_eq!(size_words(999_999), "1.00 MB");
        assert_eq!(size_words(123_456_789), "123 MB");
    }
}
