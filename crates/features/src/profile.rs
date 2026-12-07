//! The profile: the owner's library as the player describes it, in the shape
//! `docs/api.md` gives. The player sends it to `POST /v1/profile`, and `profile load` reads
//! the same JSON from a file. The last one accepted is kept in the data directory, replacing
//! the one before it whole, and its Discogs release ids are queued for the sync (ADR 0025).
//! Each keep adds what each album's plays and skips rose by since the profile before it to
//! the history of plays, the only record of when an album was played (ADR 0045).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use catalog::community::{Community, Tier};
use catalog::error::DatabaseError;
use catalog::history::{History, Recording, Rise};
use catalog::swap::{SwapError, swap_in};
use config::Config;
use primitives::date::DAY;
use serde::{Deserialize, Serialize};

use crate::clock::unix_seconds;

/// The largest profile accepted. The library's 6,541 albums come to about 2 MB, so this
/// leaves room for a library ten times the size and stops a wrong file early.
pub const MAX_BYTES: usize = 32 * 1024 * 1024;

/// The kept profile, in the data directory.
const FILE_NAME: &str = "profile.json";
/// Gives each profile being kept its own file name, so two keeps at once, in one process
/// or two, don't write the same file.
static KEEPS: AtomicU64 = AtomicU64::new(0);
/// How long a `profile.next.*.json` can sit before the keep that made it counts as dead. A
/// keep writes a file of a few megabytes and renames it at once, so a file this old was left
/// by a crash between the create and the rename.
const STALE_AFTER: Duration = Duration::from_mins(1);

/// The owner's library.
#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// Every album in the library.
    pub albums: Vec<Album>,
}

/// The longest `key`, in characters.
pub const MAX_KEY_CHARS: usize = 64;

/// One album, with the tags matching needs and the owner's listening.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Album {
    /// The player's own name for the album, unique in the profile. Only Rediscover reads it,
    /// to give it back.
    pub key: String,
    /// The album artist.
    pub artist: String,
    /// The album title.
    pub title: String,
    /// The number of tracks.
    pub track_count: u32,
    /// Each track's length in seconds, in track order.
    pub durations: Vec<u32>,
    /// Catalog numbers from the tags, possibly none.
    pub catalog_numbers: Vec<String>,
    /// Barcodes from the tags, possibly none.
    pub barcodes: Vec<String>,
    /// The Discogs release id, when the album is tagged with one.
    #[serde(default)]
    pub discogs_release_id: Option<u64>,
    /// Plays of the album's tracks, summed.
    pub plays: u64,
    /// How many of its tracks are loved.
    pub loved: u32,
    /// The owner's rating from 1 to 5, absent when unrated.
    #[serde(default)]
    pub rating: Option<u8>,
    /// When a track of it was last played in the player, in Unix seconds; `None` when none
    /// was. Required, `null` included, so a player that doesn't send it is refused rather
    /// than read as one that never played anything.
    #[serde(deserialize_with = "Option::deserialize")]
    pub last_played: Option<i64>,
    /// Skips of the album's tracks, summed.
    pub skips: u64,
}

/// Why a profile was refused. Each names the file.
#[derive(Debug)]
pub enum ProfileError {
    /// The file can't be read.
    Read(PathBuf, io::Error),
    /// The file is larger than `MAX_BYTES`.
    TooLarge(PathBuf),
    /// The file isn't JSON in the profile's shape.
    Json(PathBuf, serde_json::Error),
    /// An album has a value out of range. Holds its position in `albums`, from 0.
    Invalid(PathBuf, usize, &'static str),
    /// The community database or the history of plays failed.
    Database(DatabaseError),
    /// The profile is kept, but what its albums' plays rose by couldn't be added to the
    /// history ([`ProfileError::is_kept`]). Holds the history's error, and the keep's own
    /// when it failed too, after the rename: the sync of the directory.
    History(DatabaseError, Option<Box<ProfileError>>),
    /// The kept profile can't be written.
    Write(PathBuf, io::Error),
    /// The kept profile can't be swapped in, or it is kept but syncing its directory
    /// afterwards failed ([`ProfileError::is_kept`]).
    Swap(SwapError),
    /// The kept profile isn't a profile. Reading leaves the file; a keep replaces it. Holds
    /// why it was refused.
    Unparsed(Box<ProfileError>),
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(path, error) | Self::Write(path, error) => {
                write!(f, "{}: {error}", path.display())
            }
            Self::TooLarge(path) => write!(
                f,
                "{}: larger than the {} MB a profile may be",
                path.display(),
                MAX_BYTES / 1024 / 1024
            ),
            Self::Swap(error) => error.fmt(f),
            Self::Json(path, error) => write!(f, "{}: {error}", path.display()),
            Self::Invalid(path, index, problem) => {
                write!(f, "{}: albums[{index}]: {problem}", path.display())
            }
            Self::Database(error) => error.fmt(f),
            Self::History(error, unsynced) => {
                if let Some(unsynced) = unsynced {
                    write!(f, "{unsynced}; ")?;
                }
                write!(
                    f,
                    "the profile is kept, but what its plays rose by isn't in the history: \
                     {error}"
                )
            }
            Self::Unparsed(refused) => write!(
                f,
                "kept profile {refused}; a new `profile load` or POST /v1/profile replaces it"
            ),
        }
    }
}

impl std::error::Error for ProfileError {}

impl ProfileError {
    /// Whether the profile is in place despite this error, which `keep` returns when only
    /// the sync after its rename failed, or the history's write after it.
    #[must_use]
    pub fn is_kept(&self) -> bool {
        matches!(self, Self::Swap(error) if error.is_swapped()) || matches!(self, Self::History(..))
    }
}

/// Why a profile's JSON was refused.
#[derive(Debug)]
pub enum Refused {
    /// It isn't JSON in the profile's shape.
    Json(serde_json::Error),
    /// An album has a value out of range. Holds its position in `albums`, from 0.
    Invalid(usize, &'static str),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => error.fmt(f),
            Self::Invalid(index, problem) => write!(f, "albums[{index}]: {problem}"),
        }
    }
}

/// Reads and checks the profile at `path`.
///
/// # Errors
///
/// When the file can't be read, is over `MAX_BYTES`, isn't a profile, or has a value out
/// of range.
pub fn load(path: &Path) -> Result<Profile, ProfileError> {
    read_file(path, Some(MAX_BYTES))
}

/// Reads and checks the profile at `path`, refusing one over `cap` bytes when there is a
/// cap.
fn read_file(path: &Path, cap: Option<usize>) -> Result<Profile, ProfileError> {
    let read = |error| ProfileError::Read(path.to_path_buf(), error);
    let mut text = Vec::new();
    // Reading one byte past the cap tells a file at the cap from one over it.
    let limit = cap.map_or(u64::MAX, |cap| cap as u64 + 1);
    File::open(path)
        .map_err(read)?
        .take(limit)
        .read_to_end(&mut text)
        .map_err(read)?;
    if cap.is_some_and(|cap| text.len() > cap) {
        return Err(ProfileError::TooLarge(path.to_path_buf()));
    }
    parse(&text).map_err(|refused| match refused {
        Refused::Json(error) => ProfileError::Json(path.to_path_buf(), error),
        Refused::Invalid(index, problem) => {
            ProfileError::Invalid(path.to_path_buf(), index, problem)
        }
    })
}

/// Reads and checks a profile's JSON, as `POST /v1/profile` takes it. The caller caps its
/// size at `MAX_BYTES`.
///
/// # Errors
///
/// When it isn't a profile, or has a value out of range.
pub fn parse(json: &[u8]) -> Result<Profile, Refused> {
    let profile: Profile = serde_json::from_slice(json).map_err(Refused::Json)?;
    let mut keys = HashSet::with_capacity(profile.albums.len());
    for (index, album) in profile.albums.iter().enumerate() {
        let invalid = |problem| Err(Refused::Invalid(index, problem));
        if album.key.is_empty() || album.key.chars().count() > MAX_KEY_CHARS {
            return invalid("key must be from 1 to 64 characters");
        }
        if !keys.insert(album.key.as_str()) {
            return invalid("key is the same as an earlier album's");
        }
        // The community database stores ids as SQLite integers, which stop at i64::MAX.
        if album
            .discogs_release_id
            .is_some_and(|id| !(1..=i64::MAX.cast_unsigned()).contains(&id))
        {
            return invalid("discogs_release_id must be from 1 to 9223372036854775807");
        }
        if album
            .rating
            .is_some_and(|rating| !(1..=5).contains(&rating))
        {
            return invalid("rating must be from 1 to 5");
        }
    }
    Ok(profile)
}

/// Keeps `profile` in `data_dir`, replacing the one kept before it whole. It is written to
/// a file of its own beside the kept file and swapped in over it ([`swap_in`]), so a crash
/// leaves one or the other, and keeps at once leave the last one renamed. A file that an
/// earlier keep left by a crash, one over `STALE_AFTER` old, is removed first.
///
/// What each album's plays and skips rose by since the profile kept before, told apart by
/// its `key`, is added to the history for the UTC day of `now`. A fall, an album new to the
/// profile and the first profile kept add nothing. The history's write lock is held from
/// before the kept profile is read until the rises are written, so two keeps at once, in one
/// process or two, each measure from the other's profile and count no play twice. A history
/// that can't be opened or locked doesn't stop the keep: the profile is kept, its rises are
/// lost, and the error says so.
///
/// # Errors
///
/// When the kept profile can't be read (one that isn't a profile counts as none), or the
/// directory can't be listed or a file can't be written or renamed: nothing is kept then.
/// When only the sync of the directory after the rename fails, or the history can't be
/// opened, locked or written, the profile is kept and the error says so
/// ([`ProfileError::is_kept`]).
pub fn keep(profile: &Profile, data_dir: &Path, now: SystemTime) -> Result<(), ProfileError> {
    remove_stale(data_dir)?;
    let mut history = None;
    let recording = begin(&mut history, data_dir);
    // Without the history there is nothing to measure for.
    let previous = if recording.is_ok() {
        match kept(data_dir) {
            Ok(previous) => previous,
            // A kept file that doesn't parse holds no counts to measure from; this keep
            // replaces it.
            Err(ProfileError::Unparsed(_)) => None,
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let next = data_dir.join(format!(
        "profile.next.{}.{}.json",
        std::process::id(),
        KEEPS.fetch_add(1, Ordering::Relaxed)
    ));
    let json =
        serde_json::to_vec(profile).map_err(|error| ProfileError::Json(next.clone(), error))?;
    let kept = File::create(&next)
        .and_then(|mut file| file.write_all(&json))
        .map_err(|error| ProfileError::Write(next.clone(), error))
        .and_then(|()| swap_in(&next, &data_dir.join(FILE_NAME)).map_err(ProfileError::Swap));
    if kept.as_ref().is_err_and(|error| !error.is_kept()) {
        // A partly written file would stay for good under its own name. Removing it can
        // fail too, and the write's error is the one to report.
        let _ = fs::remove_file(&next);
        return kept;
    }
    let day = unix_seconds(now).div_euclid(DAY);
    let recorded =
        recording.and_then(|recording| record(recording, previous.as_ref(), profile, day));
    with_history(kept, recorded)
}

/// Opens the history in `data_dir` into `slot` and begins a write on it, which holds its
/// write lock.
fn begin<'a>(
    slot: &'a mut Option<History>,
    data_dir: &Path,
) -> Result<Recording<'a>, DatabaseError> {
    slot.insert(History::open(data_dir)?).recording()
}

/// What a keep returns when the profile is in place, `kept` being `Ok` or
/// [`ProfileError::is_kept`]: both its own error and the history's when both failed, as
/// `profile load` reports a failed sync with a failed rebuild.
fn with_history(
    kept: Result<(), ProfileError>,
    recorded: Result<(), DatabaseError>,
) -> Result<(), ProfileError> {
    match (kept, recorded) {
        (kept, Ok(())) => kept,
        (Ok(()), Err(error)) => Err(ProfileError::History(error, None)),
        (Err(unsynced), Err(error)) => Err(ProfileError::History(error, Some(Box::new(unsynced)))),
    }
}

/// Adds what each album of `next` rose by since `previous` to the history on `day`, and
/// commits it.
fn record(
    recording: Recording<'_>,
    previous: Option<&Profile>,
    next: &Profile,
    day: i64,
) -> Result<(), DatabaseError> {
    if let Some(previous) = previous {
        for rise in rises(previous, next, day) {
            recording.add(&rise)?;
        }
    }
    recording.commit()
}

/// What the plays and skips of each album of `next` rose by since `previous`, on `day`; the
/// albums in both by `key` whose plays or skips rose. A count that fell, as after a reset
/// in the player, rose by nothing.
fn rises(previous: &Profile, next: &Profile, day: i64) -> Vec<Rise> {
    let before: HashMap<&str, &Album> = previous
        .albums
        .iter()
        .map(|album| (album.key.as_str(), album))
        .collect();
    next.albums
        .iter()
        .filter_map(|album| {
            let old = before.get(album.key.as_str())?;
            let plays = album.plays.saturating_sub(old.plays);
            let skips = album.skips.saturating_sub(old.skips);
            (plays > 0 || skips > 0).then(|| Rise {
                day,
                key: album.key.clone(),
                plays,
                skips,
            })
        })
        .collect()
}

/// Removes the `profile.next.*.json` files in `data_dir` that are over `STALE_AFTER` old.
/// Younger ones may be another keep's, writing now, so they stay; there is no way to ask
/// whether another process is alive without a new dependency. A file that another keep
/// removed first is gone all the same.
fn remove_stale(data_dir: &Path) -> Result<(), ProfileError> {
    let write = |error| ProfileError::Write(data_dir.to_path_buf(), error);
    for entry in fs::read_dir(data_dir).map_err(write)? {
        let entry = entry.map_err(write)?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let is_next = name.starts_with("profile.next.")
            && Path::new(name)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
        if !is_next {
            continue;
        }
        let age = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .map(|modified| {
                SystemTime::now()
                    .duration_since(modified)
                    .unwrap_or_default()
            });
        match age {
            Ok(age) if age > STALE_AFTER => match fs::remove_file(entry.path()) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(ProfileError::Write(entry.path(), error));
                }
                _ => {}
            },
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(ProfileError::Write(entry.path(), error)),
        }
    }
    Ok(())
}

/// Where the kept profile is in `data_dir`, for a reader that watches its modification time.
pub(crate) fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE_NAME)
}

/// The profile kept in `data_dir`, or `None` when none has been kept.
///
/// # Errors
///
/// When the file can't be read, or isn't a profile: the file stays, since several read-only
/// paths call this, and the error says that a new `profile load` or POST replaces it. The
/// request cap doesn't apply: `keep` writes the absent id and rating as `null`, so what it
/// wrote can be longer than the request it came from.
pub fn kept(data_dir: &Path) -> Result<Option<Profile>, ProfileError> {
    let path = path(data_dir);
    match read_file(&path, None) {
        Ok(profile) => Ok(Some(profile)),
        Err(ProfileError::Read(_, error)) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(refused @ (ProfileError::Json(..) | ProfileError::Invalid(..))) => {
            Err(ProfileError::Unparsed(Box::new(refused)))
        }
        Err(error) => Err(error),
    }
}

/// What queueing a profile did.
#[derive(Debug, PartialEq, Eq)]
pub struct Queued {
    /// Albums in the profile.
    pub albums: usize,
    /// Albums with a Discogs release id.
    pub with_id: usize,
    /// Release ids that weren't queued before.
    pub added: u64,
}

impl fmt::Display for Queued {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} albums, {} with a Discogs release id; queued {} new",
            self.albums, self.with_id, self.added
        )
    }
}

/// Queues the profile's release ids for the sync, as the library's, in profile order.
///
/// # Errors
///
/// When the community database fails.
pub fn queue(profile: &Profile, config: &Config) -> Result<Queued, ProfileError> {
    let ids: Vec<u64> = profile
        .albums
        .iter()
        .filter_map(|album| album.discogs_release_id)
        .collect();
    let added = Community::open(&config.data_dir)
        .and_then(|mut db| db.queue_releases(&ids, Tier::Library))
        .map_err(ProfileError::Database)?;
    Ok(Queued {
        albums: profile.albums.len(),
        with_id: ids.len(),
        added,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use catalog::history::History;
    use catalog::swap::SwapError;

    use super::{ProfileError, with_history};

    #[test]
    fn a_failed_sync_and_a_failed_history_are_both_reported() {
        let unsynced = || {
            Err(ProfileError::Swap(SwapError::Unsynced(
                "profile.json".into(),
                std::io::Error::other("disk gone"),
            )))
        };
        // A history that can't be opened, for its error: no such directory.
        let failed = || History::open(Path::new("/no/such/data/dir")).map(|_| ());
        let error = with_history(unsynced(), failed()).unwrap_err();
        assert!(error.is_kept());
        let message = error.to_string();
        assert!(message.contains("disk gone"), "{message}");
        assert!(message.contains("isn't in the history"), "{message}");
        let error = with_history(Ok(()), failed()).unwrap_err();
        assert!(matches!(error, ProfileError::History(_, None)), "{error}");
        assert!(matches!(
            with_history(unsynced(), Ok(())),
            Err(ProfileError::Swap(_))
        ));
    }
}
