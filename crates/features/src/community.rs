//! The community values the sync stored, read for the player's library columns
//! (`POST /v1/community`).

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use catalog::community::{Community, Reading};
pub use catalog::community::{Stored, Values};
use catalog::discogs::CatalogError;
use catalog::error::DatabaseError;
use config::Config;

use crate::status::OTHER_SHAPE;

/// Why the stored values couldn't be read.
#[derive(Debug)]
pub enum ReadError {
    /// The community database failed.
    Database(DatabaseError),
    /// The catalog failed.
    Catalog(CatalogError),
    /// The file's tables are from another build, so it wasn't read.
    OtherShape,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(error) => error.fmt(f),
            Self::Catalog(error) => error.fmt(f),
            Self::OtherShape => write!(f, "community database: {OTHER_SHAPE}"),
        }
    }
}

impl std::error::Error for ReadError {}

/// What the community database holds for each of `release_ids`, in their order. It only
/// reads: with no database yet, every id is `Stored::NotQueued`, and no file is created.
///
/// # Errors
///
/// When the database fails, or its file is of another shape.
pub fn stored(config: &Config, release_ids: &[u64]) -> Result<Vec<Stored>, ReadError> {
    stored_in(&config.data_dir, release_ids)
}

/// What the community database in `data_dir` holds for each of `release_ids`, by release
/// id: the rows a list's albums look up by their representatives.
///
/// # Errors
///
/// As for [`stored`].
pub fn stored_by_id(
    data_dir: &Path,
    release_ids: impl IntoIterator<Item = u64>,
) -> Result<HashMap<u64, Stored>, ReadError> {
    let ids: Vec<u64> = release_ids.into_iter().collect();
    let stored = stored_in(data_dir, &ids)?;
    Ok(ids.into_iter().zip(stored).collect())
}

/// [`stored`] from the community database in `data_dir`.
pub(crate) fn stored_in(data_dir: &Path, release_ids: &[u64]) -> Result<Vec<Stored>, ReadError> {
    match Community::open_read_only(data_dir).map_err(ReadError::Database)? {
        Reading::Missing => Ok(vec![Stored::NotQueued; release_ids.len()]),
        Reading::OtherShape => Err(ReadError::OtherShape),
        Reading::Open(db) => db.stored(release_ids).map_err(ReadError::Database),
    }
}
