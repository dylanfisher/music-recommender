//! Reads the service's configuration, the one place that does, and fails on a missing key.
//!
//! The file is `~/Library/Application Support/music-recommender/config.toml`, owner-only
//! (mode 0600), with these keys:
//!
//! | Key | Required | What it is |
//! |---|---|---|
//! | `discogs_token` | yes | The owner's Discogs personal access token. |
//! | `player_token` | yes | The token the player sends to the service's API. |
//! | `api_port` | no | The TCP port the API listens on, on every interface; 7878 when absent, and any free port when 0, which `serve` prints. |
//! | `data_dir` | yes | An absolute path to an existing directory: the community database, the catalog and their lock files live there. |
//! | `community_weight` | no | How much the community's ratings, owners and wants move the catalog score, a number from 0 to 10; 1 when absent, and 0 for the catalog score alone (ADR 0032). |
//! | `[slskd]` `url` | with `[staging]` | slskd's base URL, `http://` or `https://`. |
//! | `[slskd]` `api_key` | with `[staging]` | A `readwrite` slskd API key. |
//! | `[slskd]` `downloads_dir` | with `[staging]` | An absolute path: the folder slskd writes finished downloads to. |
//! | `[slskd]` `stall_minutes` | no | How long a download may gain no bytes before its peer is dropped; 30 when absent. |
//! | `[slskd]` `search_again_minutes` | no | The wait before each search a dropped peer starts, one per search; `[30, 60, 120, 240]` when absent. Its length is how many such searches a job gets before it gives up. |
//! | `[slskd]` `searches_per_hour` | no | The most searches the service starts in an hour, across all jobs; 30 when absent. |
//! | `[staging]` `dir` | with `[slskd]` | An absolute path: the staging root on the NAS. |
//! | `[dumps]` `dir` | with `[dumps]` | An absolute path: the NAS folder that holds the Discogs dumps, read in place. |
//! | `[dumps]` `monthly` | no | Whether `serve` fetches and imports each month's dumps; off when absent. |
//! | `[backup]` `dir` | with `[backup]` | An absolute path: the folder the backups' sets are written to, as this Mac mounts it. |
//! | `[backup]` `daily` | no | Whether `serve` backs up when the newest set is a day old; off when absent. |
//! | `[backup]` `keep` | no | How many complete sets are kept, a whole number from 1; 2 when absent. |
//!
//! `[slskd]` and `[staging]` turn on the Soulseek downloads (docs/downloads.md, ADR 0007) and
//! come together or not at all. `[dumps]` turns on the dumps commands (ADR 0022), and
//! `[backup]` the backups (ADR 0039). Any other key is refused, so a misspelled key fails
//! instead of being ignored.
//!
//! [`save_backup`] writes the `[backup]` table back, the one change this crate makes to the
//! file, and [`backup`] reads it again, so `serve` sees a save without a restart.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// The keys this file accepts.
const DISCOGS_TOKEN: &str = "discogs_token";
const PLAYER_TOKEN: &str = "player_token";
const API_PORT: &str = "api_port";
const DATA_DIR: &str = "data_dir";
const COMMUNITY_WEIGHT: &str = "community_weight";

/// The API's port when the file doesn't set `api_port` (ADR 0008).
const DEFAULT_API_PORT: u16 = 7878;

/// The community values' weight in the score when the file doesn't set it (ADR 0032), and the
/// most it may be: at 10 a star above the mean multiplies a score by about 150 already.
const DEFAULT_COMMUNITY_WEIGHT: f64 = 1.0;
const MAX_COMMUNITY_WEIGHT: f64 = 10.0;
const SLSKD: &str = "slskd";
const SLSKD_URL: &str = "slskd.url";
const SLSKD_API_KEY: &str = "slskd.api_key";
const SLSKD_DOWNLOADS_DIR: &str = "slskd.downloads_dir";
const SLSKD_STALL_MINUTES: &str = "slskd.stall_minutes";
const SLSKD_SEARCH_AGAIN_MINUTES: &str = "slskd.search_again_minutes";
const SLSKD_SEARCHES_PER_HOUR: &str = "slskd.searches_per_hour";
const STAGING: &str = "staging";
const STAGING_DIR: &str = "staging.dir";
const DUMPS: &str = "dumps";
const DUMPS_DIR: &str = "dumps.dir";
const DUMPS_MONTHLY: &str = "dumps.monthly";
const BACKUP: &str = "backup";
const BACKUP_DIR: &str = "backup.dir";
const BACKUP_DAILY: &str = "backup.daily";
const BACKUP_KEEP: &str = "backup.keep";

/// How many complete backup sets are kept when the file doesn't set `[backup] keep` (ADR
/// 0039): the newest and the one before it, so a backup of a database just emptied or
/// damaged doesn't replace the only good copy.
pub const DEFAULT_BACKUP_KEEP: u32 = 2;

/// The downloads' pacing when the file doesn't set it (docs/downloads.md, Downloading).
const DEFAULT_STALL_MINUTES: u32 = 30;
const DEFAULT_SEARCH_AGAIN_MINUTES: [u32; 4] = [30, 60, 120, 240];
const DEFAULT_SEARCHES_PER_HOUR: u32 = 30;

/// Permission bits for group and others. Any of them set refuses the file: it holds a
/// token, and a file others can write could have its token or data directory swapped.
const GROUP_OR_OTHER: u32 = 0o077;

/// The service's configuration, read from one file.
#[derive(Debug)]
pub struct Config {
    /// The file this was read from, for error messages that tell the owner where to look.
    pub path: PathBuf,
    /// `discogs_token`.
    pub discogs_token: Secret,
    /// `player_token`: the bearer token every API request must carry.
    pub player_token: Secret,
    /// `api_port`: the port the API listens on.
    pub api_port: u16,
    /// `data_dir`: where the community database and the sync's lock file live.
    pub data_dir: PathBuf,
    /// `community_weight`: how much the community values move the catalog score, from 0,
    /// which leaves it alone, to 10.
    pub community_weight: f64,
    /// The `[slskd]` and `[staging]` tables, or `None` when the downloads are off.
    pub downloads: Option<Downloads>,
    /// The `[dumps]` table, or `None` when the dumps commands are off.
    pub dumps: Option<Dumps>,
    /// The `[backup]` table, or `None` when the backups are off. This is the table as it
    /// was when the file was read; `serve` reads it again with [`backup`] each time it uses
    /// it.
    pub backup: Option<Backup>,
}

/// The backups' settings, from the `[backup]` table (ADR 0039).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backup {
    /// `backup.dir`: the folder each set is written to, as this Mac mounts it. It must be
    /// absolute; whether it exists is checked when a backup runs, since the NAS may mount
    /// after the service starts.
    pub dir: PathBuf,
    /// `backup.daily`: whether `serve` backs up when the newest set is a day old.
    pub daily: bool,
    /// `backup.keep`: how many complete sets are kept, from 1.
    pub keep: u32,
}

/// The Discogs dumps' settings, from the `[dumps]` table.
#[derive(Debug)]
pub struct Dumps {
    /// `dumps.dir`: the NAS folder with the dump files, as this Mac mounts it. It must be
    /// absolute; whether it exists is checked when it is read, since the NAS may mount after
    /// the service starts.
    pub dir: PathBuf,
    /// `dumps.monthly`: whether `serve` fetches and imports each new month's set.
    pub monthly: bool,
}

/// The Soulseek downloads' settings, from the `[slskd]` and `[staging]` tables.
#[derive(Debug)]
pub struct Downloads {
    /// `slskd.url`: slskd's base URL.
    pub slskd_url: String,
    /// `slskd.api_key`, sent as `X-API-Key`.
    pub slskd_api_key: Secret,
    /// `slskd.downloads_dir`: where slskd writes finished downloads on this Mac.
    pub slskd_downloads_dir: PathBuf,
    /// `staging.dir`: the staging root on the NAS, as this Mac mounts it.
    pub staging_dir: PathBuf,
    /// `slskd.stall_minutes`: how long a download may gain no bytes before its peer is
    /// dropped.
    pub stall_after: Duration,
    /// `slskd.search_again_minutes`: the wait before each search a dropped peer starts, in
    /// order; its length is how many a job gets.
    pub search_again_after: Vec<Duration>,
    /// `slskd.searches_per_hour`: the most searches started in an hour, across all jobs.
    pub searches_per_hour: u32,
}

/// A token or key from the file. `Debug` prints `***` and there is no `Display`, so a
/// secret can't end up in a log line or an error message by accident; `secret` is the one
/// way to read it, for the header it goes in.
pub struct Secret(String);

impl Secret {
    /// The secret itself.
    #[must_use]
    pub fn secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// Why the configuration couldn't be read. Each names the file, and the key where one is
/// at fault. None of them carries a value from the file, so none can carry the token.
#[derive(Debug)]
#[expect(missing_docs, reason = "the fields are named for what they hold")]
pub enum ConfigError {
    /// `HOME` isn't set, so there is no default path.
    NoHome,
    /// The file can't be read: missing, or not ours to read.
    Read { path: PathBuf, error: io::Error },
    /// Group or others have a permission bit on the file.
    Permissions { path: PathBuf, mode: u32 },
    /// The file isn't TOML.
    Syntax {
        path: PathBuf,
        line: usize,
        message: String,
    },
    /// A key this crate doesn't know, often a misspelling.
    UnknownKey { path: PathBuf, key: String },
    /// A required key is absent.
    MissingKey { path: PathBuf, key: &'static str },
    /// A key's value isn't a string.
    NotAString { path: PathBuf, key: &'static str },
    /// A key that names a table, such as `slskd`, holds something else.
    NotATable { path: PathBuf, key: &'static str },
    /// One of the downloads' two tables is there without the other.
    HalfConfigured {
        path: PathBuf,
        present: &'static str,
        missing: &'static str,
    },
    /// `api_port` isn't a whole number from 0 to 65535.
    NotAPort { path: PathBuf, key: &'static str },
    /// A count or a number of minutes that isn't a whole number from 1.
    NotACount { path: PathBuf, key: &'static str },
    /// A weight that isn't a number from 0 to the most it may be.
    NotAWeight { path: PathBuf, key: &'static str },
    /// A switch that isn't `true` or `false`.
    NotABool { path: PathBuf, key: &'static str },
    /// A key that takes a list of minutes holds something else.
    NotAList { path: PathBuf, key: &'static str },
    /// A URL that doesn't start with `http://` or `https://`.
    NotAUrl { path: PathBuf, key: &'static str },
    /// A key's value is the empty string.
    Empty { path: PathBuf, key: &'static str },
    /// A path is relative, which would depend on where the service started.
    NotAbsolute { path: PathBuf, key: &'static str },
    /// `backup` is in a form `save_backup` can't rewrite without guessing: dotted keys, an
    /// inline table, a sub-table, or a header spelled another way.
    NotEditable { path: PathBuf },
    /// The new file couldn't be written or put in place. Holds the path that failed.
    Write { path: PathBuf, error: io::Error },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHome => write!(f, "HOME is not set, so the config file can't be found"),
            Self::Read { path, error } => write!(f, "{}: {error}", path.display()),
            Self::Permissions { path, mode } => write!(
                f,
                "{}: mode is {mode:04o}, but it holds a token and must be readable and \
                 writable by its owner only (chmod 600)",
                path.display()
            ),
            Self::Syntax {
                path,
                line,
                message,
            } => write!(f, "{}:{line}: not valid TOML: {message}", path.display()),
            Self::UnknownKey { path, key } => write!(f, "{}: unknown key `{key}`", path.display()),
            Self::MissingKey { path, key } => {
                write!(f, "{}: missing key `{key}`", path.display())
            }
            Self::NotAString { path, key } => {
                write!(f, "{}: `{key}` must be a string", path.display())
            }
            Self::NotATable { path, key } => {
                write!(f, "{}: `{key}` must be a table, `[{key}]`", path.display())
            }
            Self::HalfConfigured {
                path,
                present,
                missing,
            } => write!(
                f,
                "{}: `[{present}]` is set but `[{missing}]` is missing; the downloads need \
                 both, or neither to stay off",
                path.display()
            ),
            Self::NotAPort { path, key } => write!(
                f,
                "{}: `{key}` must be a whole number from 0 to 65535",
                path.display()
            ),
            Self::NotACount { path, key } => write!(
                f,
                "{}: `{key}` must be a whole number from 1",
                path.display()
            ),
            Self::NotAWeight { path, key } => write!(
                f,
                "{}: `{key}` must be a number from 0 to {MAX_COMMUNITY_WEIGHT}",
                path.display()
            ),
            Self::NotABool { path, key } => {
                write!(f, "{}: `{key}` must be true or false", path.display())
            }
            Self::NotAList { path, key } => write!(
                f,
                "{}: `{key}` must be a list of whole numbers from 1, as [30, 60]",
                path.display()
            ),
            Self::NotAUrl { path, key } => write!(
                f,
                "{}: `{key}` must start with http:// or https://",
                path.display()
            ),
            Self::Empty { path, key } => write!(f, "{}: `{key}` is empty", path.display()),
            Self::NotAbsolute { path, key } => {
                write!(f, "{}: `{key}` must be an absolute path", path.display())
            }
            Self::NotEditable { path } => write!(
                f,
                "{}: `backup` isn't written in a form the service can change without \
                 guessing; write it by hand as a [backup] table: a `[backup]` header line \
                 and its keys under it",
                path.display()
            ),
            Self::Write { path, error } => {
                write!(f, "{}: can't be written: {error}", path.display())
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// `~/Library/Application Support/music-recommender/config.toml`.
///
/// # Errors
///
/// When `HOME` isn't set.
pub fn default_path() -> Result<PathBuf, ConfigError> {
    let home = std::env::var_os("HOME").ok_or(ConfigError::NoHome)?;
    Ok(PathBuf::from(home).join("Library/Application Support/music-recommender/config.toml"))
}

/// Reads and checks the config file at `path`.
///
/// # Errors
///
/// When the file can't be read, is readable or writable by group or others, isn't TOML,
/// has a key it doesn't know, lacks a required key, or has a value of the wrong shape.
pub fn load(path: &Path) -> Result<Config, ConfigError> {
    load_text(path, &read(path)?)
}

/// The text of the file at `path`, refused when group or others have a permission bit on it.
fn read(path: &Path) -> Result<String, ConfigError> {
    let read = |error| ConfigError::Read {
        path: path.to_path_buf(),
        error,
    };
    let mode = fs::metadata(path).map_err(read)?.permissions().mode();
    if mode & GROUP_OR_OTHER != 0 {
        return Err(ConfigError::Permissions {
            path: path.to_path_buf(),
            mode: mode & 0o7777,
        });
    }
    fs::read_to_string(path).map_err(read)
}

/// `text` as TOML, its errors naming `path`.
fn parse(path: &Path, text: &str) -> Result<toml::Table, ConfigError> {
    // toml's `Display` quotes the offending line, which could be the token's; its
    // `message` doesn't, so only that and a line number are kept.
    text.parse().map_err(|error: toml::de::Error| {
        let line = error
            .span()
            .map_or(1, |span| text[..span.start].matches('\n').count() + 1);
        ConfigError::Syntax {
            path: path.to_path_buf(),
            line,
            message: error.message().to_string(),
        }
    })
}

/// `load`'s checks on `text`, the contents of the file at `path`.
fn load_text(path: &Path, text: &str) -> Result<Config, ConfigError> {
    let mut table = parse(path, text)?;
    let file = Checks { path };
    let slskd = file.take_table(&mut table, SLSKD)?;
    let staging = file.take_table(&mut table, STAGING)?;
    let dumps = file.take_table(&mut table, DUMPS)?;
    let backup = file.take_table(&mut table, BACKUP)?;
    let discogs_token = file.take(&mut table, DISCOGS_TOKEN)?;
    let player_token = file.take(&mut table, PLAYER_TOKEN)?;
    let data_dir = file.take(&mut table, DATA_DIR)?;
    let api_port = file.port(&mut table)?;
    let community_weight = file
        .weight(&mut table, COMMUNITY_WEIGHT)?
        .unwrap_or(DEFAULT_COMMUNITY_WEIGHT);
    file.no_more(&table, "")?;
    let discogs_token = Secret(file.required(discogs_token, DISCOGS_TOKEN)?);
    let player_token = Secret(file.required(player_token, PLAYER_TOKEN)?);
    let data_dir = file.absolute(file.required(data_dir, DATA_DIR)?, DATA_DIR)?;
    let downloads = match (slskd, staging) {
        (None, None) => None,
        (Some(_), None) => return Err(file.half(SLSKD, STAGING)),
        (None, Some(_)) => return Err(file.half(STAGING, SLSKD)),
        (Some(mut slskd), Some(mut staging)) => {
            let url = file.take(&mut slskd, SLSKD_URL)?;
            let api_key = file.take(&mut slskd, SLSKD_API_KEY)?;
            let downloads_dir = file.take(&mut slskd, SLSKD_DOWNLOADS_DIR)?;
            let stall_minutes = file
                .count(&mut slskd, SLSKD_STALL_MINUTES)?
                .unwrap_or(DEFAULT_STALL_MINUTES);
            let search_again_minutes = file
                .counts(&mut slskd, SLSKD_SEARCH_AGAIN_MINUTES)?
                .unwrap_or_else(|| DEFAULT_SEARCH_AGAIN_MINUTES.to_vec());
            let searches_per_hour = file
                .count(&mut slskd, SLSKD_SEARCHES_PER_HOUR)?
                .unwrap_or(DEFAULT_SEARCHES_PER_HOUR);
            file.no_more(&slskd, SLSKD)?;
            let staging_dir = file.take(&mut staging, STAGING_DIR)?;
            file.no_more(&staging, STAGING)?;
            let url = file.required(url, SLSKD_URL)?;
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err(ConfigError::NotAUrl {
                    path: path.to_path_buf(),
                    key: SLSKD_URL,
                });
            }
            Some(Downloads {
                slskd_url: url,
                slskd_api_key: Secret(file.required(api_key, SLSKD_API_KEY)?),
                slskd_downloads_dir: file.absolute(
                    file.required(downloads_dir, SLSKD_DOWNLOADS_DIR)?,
                    SLSKD_DOWNLOADS_DIR,
                )?,
                staging_dir: file
                    .absolute(file.required(staging_dir, STAGING_DIR)?, STAGING_DIR)?,
                stall_after: minutes(stall_minutes),
                search_again_after: search_again_minutes.into_iter().map(minutes).collect(),
                searches_per_hour,
            })
        }
    };
    Ok(Config {
        path: path.to_path_buf(),
        discogs_token,
        player_token,
        api_port,
        data_dir,
        community_weight,
        downloads,
        dumps: dumps.map(|dumps| file.dumps(dumps)).transpose()?,
        backup: backup.map(|backup| file.backup(backup)).transpose()?,
    })
}

/// The `[backup]` table of the config file at `path` as it is now, `None` when it has none.
/// The whole file is read and checked, as `load` does it; `serve` calls this each time it
/// uses the table, so a save takes effect without a restart.
///
/// # Errors
///
/// When `load` would fail on the file.
pub fn backup(path: &Path) -> Result<Option<Backup>, ConfigError> {
    Ok(load(path)?.backup)
}

/// One save at a time in this process, so two saves at once can't share the temporary file
/// or undo each other's read.
static SAVING: Mutex<()> = Mutex::new(());

/// Writes `backup` as the `[backup]` table of the config file at `path`. Only that table's
/// text changes: the lines of an existing `[backup]` table, from its header to the line its
/// last value ends on, are removed, comments between its keys with them; every other byte
/// stays as it was, the comments above its header and the blank lines and comments after its
/// last key included, and the new table goes at the end. The new text passes `load`'s checks before it replaces the file, as a
/// temporary file in the same folder, created owner-only (0600), synced and renamed over
/// the old one, so the file is never readable by others or half written.
///
/// # Errors
///
/// When `load` refuses the file as it is or as it would be, when `backup` is in a form this
/// can't rewrite without guessing ([`ConfigError::NotEditable`]), or when the new file can't
/// be written or renamed. The file is unchanged on each of these but the last one possible,
/// the folder's sync after the rename.
pub fn save_backup(path: &Path, backup: &Backup) -> Result<(), ConfigError> {
    let _saving = SAVING.lock().unwrap_or_else(PoisonError::into_inner);
    let text = read(path)?;
    load_text(path, &text)?;
    let new = with_backup(path, &text, backup)?;
    load_text(path, &new)?;
    replace(path, &new)
}

/// `text` with its `[backup]` table's lines removed, if it has one, and `backup` written at
/// the end. The result is parsed and must hold everything `text` held but `backup`, and the
/// table written, so a form the line scan misreads is refused instead of saved.
fn with_backup(path: &Path, text: &str, backup: &Backup) -> Result<String, ConfigError> {
    let not_editable = || ConfigError::NotEditable {
        path: path.to_path_buf(),
    };
    let mut old = parse(path, text)?;
    let had = old.remove(BACKUP).is_some();
    // Where the table's last value ends: a line that starts before it is the table's, even
    // one that looks like a header or a comment inside a multi-line string.
    let end = backup_end(text).unwrap_or(0);
    let mut kept = String::with_capacity(text.len());
    let (mut inside, mut headers, mut start) = (false, 0, 0);
    for line in text.split_inclusive('\n') {
        if inside && start < end {
            // The table's.
        } else if is_header(line) {
            inside = is_backup_header(line);
            headers += usize::from(inside);
        } else {
            // Blank lines and comments after the last key belong to what follows.
            inside = false;
        }
        if !inside {
            kept.push_str(line);
        }
        start += line.len();
    }
    // Dotted keys or an inline table: `backup` is there without a header of its own.
    if had && headers == 0 {
        return Err(not_editable());
    }
    if !kept.is_empty() && !kept.ends_with('\n') {
        kept.push('\n');
    }
    if !kept.is_empty() && !kept.ends_with("\n\n") {
        kept.push('\n');
    }
    let dir = backup.dir.to_str().ok_or(ConfigError::NotAString {
        path: path.to_path_buf(),
        key: BACKUP_DIR,
    })?;
    let table = format!(
        "[backup]\ndir = {}\ndaily = {}\nkeep = {}\n",
        toml::Value::String(dir.to_string()),
        backup.daily,
        backup.keep
    );
    kept.push_str(&table);
    let mut new = parse(path, &kept).map_err(|_| not_editable())?;
    let written = new.remove(BACKUP);
    let mut expected = parse(path, &table)?;
    if new != old || written != expected.remove(BACKUP) {
        return Err(not_editable());
    }
    Ok(kept)
}

/// The byte offset in `text` just past the `backup` table's last value, `None` when it has
/// no such table or the table is empty.
fn backup_end(text: &str) -> Option<usize> {
    let document = toml::de::DeTable::parse(text).ok()?;
    let (_, backup) = document
        .get_ref()
        .iter()
        .find(|(key, _)| key.get_ref() == BACKUP)?;
    match backup.get_ref() {
        toml::de::DeValue::Table(table) => table.values().map(|value| value.span().end).max(),
        _ => None,
    }
}

/// Whether `line` is a table header: its first character after spaces is `[`.
fn is_header(line: &str) -> bool {
    line.trim_start().starts_with('[')
}

/// Whether `line` is exactly `[backup]`, with spaces around it and a comment after it. Any
/// other spelling of the header is left in place, and the check of the result refuses it.
fn is_backup_header(line: &str) -> bool {
    let code = line.split_once('#').map_or(line, |(code, _)| code);
    code.trim() == "[backup]"
}

/// Puts `text` in place of the file at `path`: a temporary file beside it, owner-only,
/// written, synced and renamed over it. The folder is synced after, so the rename survives
/// a power cut. A symlink is followed first and the file it points at replaced, so the link
/// stays a link.
fn replace(path: &Path, text: &str) -> Result<(), ConfigError> {
    let failed = |at: &Path| {
        let path = at.to_path_buf();
        move |error| ConfigError::Write { path, error }
    };
    let resolved = fs::canonicalize(path).map_err(failed(path))?;
    let path = resolved.as_path();
    // `read` read the file, so it has a name.
    let name = path.file_name().ok_or_else(|| {
        failed(path)(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a file's path",
        ))
    })?;
    let next = path.with_file_name(format!(".{}.next", name.to_string_lossy()));
    // Left by a save that stopped part way; it never replaced the file.
    match fs::remove_file(&next) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return Err(failed(&next)(error));
        }
        _ => {}
    }
    let written = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&next)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&next, path));
    if let Err(error) = written {
        let _ = fs::remove_file(&next);
        return Err(failed(path)(error));
    }
    let folder = match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    File::open(folder)
        .and_then(|folder| folder.sync_all())
        .map_err(failed(folder))
}

/// The checks on one file's values, each error naming the file.
struct Checks<'a> {
    path: &'a Path,
}

impl Checks<'_> {
    /// The `[backup]` table's settings.
    fn backup(&self, mut table: toml::Table) -> Result<Backup, ConfigError> {
        let dir = self.take(&mut table, BACKUP_DIR)?;
        let daily = self.switch(&mut table, BACKUP_DAILY)?.unwrap_or(false);
        let keep = self
            .count(&mut table, BACKUP_KEEP)?
            .unwrap_or(DEFAULT_BACKUP_KEEP);
        self.no_more(&table, BACKUP)?;
        Ok(Backup {
            dir: self.absolute(self.required(dir, BACKUP_DIR)?, BACKUP_DIR)?,
            daily,
            keep,
        })
    }

    /// Removes `key` from `table`, a string or nothing. A key in a table is named in full,
    /// `slskd.url`, and looked up by its last part.
    fn take(
        &self,
        table: &mut toml::Table,
        key: &'static str,
    ) -> Result<Option<String>, ConfigError> {
        let name = key.rsplit('.').next().unwrap_or(key);
        match table.remove(name) {
            None => Ok(None),
            Some(toml::Value::String(value)) if value.is_empty() => Err(ConfigError::Empty {
                path: self.path.to_path_buf(),
                key,
            }),
            Some(toml::Value::String(value)) => Ok(Some(value)),
            Some(_) => Err(ConfigError::NotAString {
                path: self.path.to_path_buf(),
                key,
            }),
        }
    }

    /// Removes `key` from `table`, a whole number from 1 or nothing.
    fn count(
        &self,
        table: &mut toml::Table,
        key: &'static str,
    ) -> Result<Option<u32>, ConfigError> {
        let name = key.rsplit('.').next().unwrap_or(key);
        table
            .remove(name)
            .map(|value| {
                as_count(&value).ok_or(ConfigError::NotACount {
                    path: self.path.to_path_buf(),
                    key,
                })
            })
            .transpose()
    }

    /// Removes `api_port` from `table`, or the default when absent. 0 asks the OS for any
    /// free port, so a test can run `serve` without picking one another process may take.
    fn port(&self, table: &mut toml::Table) -> Result<u16, ConfigError> {
        let refused = || ConfigError::NotAPort {
            path: self.path.to_path_buf(),
            key: API_PORT,
        };
        match table.remove(API_PORT) {
            None => Ok(DEFAULT_API_PORT),
            Some(toml::Value::Integer(port)) => u16::try_from(port).map_err(|_| refused()),
            Some(_) => Err(refused()),
        }
    }

    /// Removes `key` from `table`, a number from 0 to `MAX_COMMUNITY_WEIGHT` or nothing. A
    /// whole number is taken as one, so `1` reads as `1.0`.
    fn weight(
        &self,
        table: &mut toml::Table,
        key: &'static str,
    ) -> Result<Option<f64>, ConfigError> {
        let name = key.rsplit('.').next().unwrap_or(key);
        let weight = match table.remove(name) {
            None => return Ok(None),
            Some(toml::Value::Float(weight)) => weight,
            #[expect(
                clippy::cast_precision_loss,
                reason = "a weight in range is far below 2^52; one out of it is refused anyway"
            )]
            Some(toml::Value::Integer(weight)) => weight as f64,
            Some(_) => f64::NAN,
        };
        // NaN fails both comparisons, so it is refused with the rest.
        if (0.0..=MAX_COMMUNITY_WEIGHT).contains(&weight) {
            Ok(Some(weight))
        } else {
            Err(ConfigError::NotAWeight {
                path: self.path.to_path_buf(),
                key,
            })
        }
    }

    /// The `[dumps]` table's settings.
    fn dumps(&self, mut table: toml::Table) -> Result<Dumps, ConfigError> {
        let dir = self.take(&mut table, DUMPS_DIR)?;
        let monthly = self.switch(&mut table, DUMPS_MONTHLY)?.unwrap_or(false);
        self.no_more(&table, DUMPS)?;
        Ok(Dumps {
            dir: self.absolute(self.required(dir, DUMPS_DIR)?, DUMPS_DIR)?,
            monthly,
        })
    }

    /// Removes `key` from `table`, `true`, `false` or nothing.
    fn switch(
        &self,
        table: &mut toml::Table,
        key: &'static str,
    ) -> Result<Option<bool>, ConfigError> {
        let name = key.rsplit('.').next().unwrap_or(key);
        match table.remove(name) {
            None => Ok(None),
            Some(toml::Value::Boolean(value)) => Ok(Some(value)),
            Some(_) => Err(ConfigError::NotABool {
                path: self.path.to_path_buf(),
                key,
            }),
        }
    }

    /// Removes `key` from `table`, a list of whole numbers from 1 or nothing. The list may
    /// be empty.
    fn counts(
        &self,
        table: &mut toml::Table,
        key: &'static str,
    ) -> Result<Option<Vec<u32>>, ConfigError> {
        let name = key.rsplit('.').next().unwrap_or(key);
        let refused = || ConfigError::NotAList {
            path: self.path.to_path_buf(),
            key,
        };
        match table.remove(name) {
            None => Ok(None),
            Some(toml::Value::Array(items)) => items
                .iter()
                .map(|item| as_count(item).ok_or_else(refused))
                .collect::<Result<_, _>>()
                .map(Some),
            Some(_) => Err(refused()),
        }
    }

    /// Removes the table `key` from `table`, or nothing.
    fn take_table(
        &self,
        table: &mut toml::Table,
        key: &'static str,
    ) -> Result<Option<toml::Table>, ConfigError> {
        match table.remove(key) {
            None => Ok(None),
            Some(toml::Value::Table(inner)) => Ok(Some(inner)),
            Some(_) => Err(ConfigError::NotATable {
                path: self.path.to_path_buf(),
                key,
            }),
        }
    }

    /// Refuses whatever `table` still holds after its known keys were taken; `prefix` is the
    /// table's name, empty for the top level.
    fn no_more(&self, table: &toml::Table, prefix: &str) -> Result<(), ConfigError> {
        match table.keys().next() {
            None => Ok(()),
            Some(key) => Err(ConfigError::UnknownKey {
                path: self.path.to_path_buf(),
                key: if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                },
            }),
        }
    }

    fn required(&self, value: Option<String>, key: &'static str) -> Result<String, ConfigError> {
        value.ok_or(ConfigError::MissingKey {
            path: self.path.to_path_buf(),
            key,
        })
    }

    fn absolute(&self, value: String, key: &'static str) -> Result<PathBuf, ConfigError> {
        let dir = PathBuf::from(value);
        if dir.is_absolute() {
            Ok(dir)
        } else {
            Err(ConfigError::NotAbsolute {
                path: self.path.to_path_buf(),
                key,
            })
        }
    }

    fn half(&self, present: &'static str, missing: &'static str) -> ConfigError {
        ConfigError::HalfConfigured {
            path: self.path.to_path_buf(),
            present,
            missing,
        }
    }
}

/// A TOML integer from 1 that fits a `u32`.
fn as_count(value: &toml::Value) -> Option<u32> {
    match value {
        toml::Value::Integer(n) => u32::try_from(*n).ok().filter(|&n| n != 0),
        _ => None,
    }
}

fn minutes(count: u32) -> Duration {
    Duration::from_secs(u64::from(count) * 60)
}

#[cfg(test)]
mod tests {
    use super::Secret;

    #[test]
    fn the_token_prints_as_stars() {
        let token = Secret("abc123".to_string());
        assert_eq!(format!("{token:?}"), "***");
    }
}
