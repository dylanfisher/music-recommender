//! A master's rating, as Discogs shows one on a master's page and its API doesn't give (ADR
//! 0038): the vote-weighted mean of the ratings of its most-owned versions. The sync lists a
//! library master's versions to the end and fetches the most owned of them; `ratings` reads
//! the mean for `POST /v1/community`.

use std::collections::HashSet;
use std::path::Path;

use catalog::community::{Community, Reading, Request, RequestKind, Stored, Tier, Versions};
use catalog::discogs::{self, Catalog};
use catalog::error::DatabaseError;
use config::Config;

use crate::community::ReadError;
use crate::community_factor::count;
use crate::profile;
use crate::sync::SyncError;

/// How many of a master's versions, the most owned, its rating is the mean of.
pub(crate) const CHOSEN: u32 = 20;

/// A master's rating, for a release of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rating {
    /// The master.
    pub master_id: u64,
    /// The mean of the votes on the releases counted, weighted by their votes, and the votes
    /// summed; `None` when none of them has a vote.
    pub rating: Option<(f64, u64)>,
    /// How many releases have votes in `rating`.
    pub versions_rated: u64,
    /// How many versions the mean is over, the `CHOSEN` most owned or every one when the
    /// master has fewer; `None` until its versions are listed to the end.
    pub versions_chosen: Option<u64>,
}

/// Queues the versions of the masters of the kept profile's releases in the library tier,
/// every page, moving pages the sweep queued there; queues the next page of a list the sweep
/// stopped at its cap, and the most-owned versions of each master already listed. Nothing
/// without a profile or a catalog. `log` gets a line saying how many masters it queued.
///
/// # Errors
///
/// When the kept profile, the catalog or the community database fail.
pub(crate) fn queue_library(
    db: &mut Community,
    data_dir: &Path,
    log: &mut dyn FnMut(&str),
) -> Result<(), SyncError> {
    let Some(profile) = profile::kept(data_dir)? else {
        return Ok(());
    };
    let discogs::Reading::Open(catalog) = Catalog::open_read_only(data_dir)? else {
        return Ok(());
    };
    let mut seen = HashSet::new();
    let mut masters = Vec::new();
    for release_id in profile
        .albums
        .iter()
        .filter_map(|album| album.discogs_release_id)
    {
        // 0 is a release without a master, as Discogs writes it.
        if let Some(master_id) = catalog.release_master(release_id)?.filter(|&id| id > 0)
            && seen.insert(master_id)
        {
            masters.push(master_id);
        }
    }
    if masters.is_empty() {
        return Ok(());
    }
    let added = db.queue_versions(&masters, Tier::Library)?;
    let mut requests = Vec::new();
    for &master_id in &masters {
        match db.versions(master_id)? {
            Versions::Listed => requests.extend(chosen(db, master_id)?),
            Versions::Stopped(page) => {
                let request = Request {
                    kind: RequestKind::MasterVersions,
                    id: master_id,
                    page,
                };
                requests.push((request, 0.0));
            }
            Versions::Unlisted => {}
        }
    }
    db.queue(&requests, Tier::Library)?;
    log(&format!(
        "library masters: {} masters' versions queued ({added} new)",
        masters.len()
    ));
    Ok(())
}

/// Queues the `CHOSEN` most-owned versions of `master_id` in the library tier, the most owned
/// at the highest priority, so it is fetched first. Returns how many.
///
/// # Errors
///
/// When the community database fails.
pub(crate) fn choose(db: &mut Community, master_id: u64) -> Result<usize, DatabaseError> {
    let requests = chosen(db, master_id)?;
    db.queue(&requests, Tier::Library)?;
    Ok(requests.len())
}

/// The release requests `choose` queues, each with its priority: `CHOSEN` for the most owned,
/// down to 1.
fn chosen(db: &Community, master_id: u64) -> Result<Vec<(Request, f64)>, DatabaseError> {
    Ok(db
        .most_owned_versions(master_id, CHOSEN)?
        .into_iter()
        .zip(0..CHOSEN)
        .map(|(id, rank)| (Request::release(id), f64::from(CHOSEN - rank)))
        .collect())
}

/// The rating of the master of each of `release_ids`, in their order: `None` for a release
/// the catalog has without a master or doesn't have, and for every one when there is no
/// catalog. `stored` is what the community database holds for each, as
/// [`crate::community::stored`] gives it: before its versions are listed to the end, a
/// master's rating is its release's own.
///
/// # Errors
///
/// When the catalog or the community database fail, or the community database is of another
/// shape.
pub fn ratings(
    config: &Config,
    release_ids: &[u64],
    stored: &[Stored],
) -> Result<Vec<Option<Rating>>, ReadError> {
    let data_dir = &config.data_dir;
    let catalog = match Catalog::open_read_only(data_dir).map_err(ReadError::Catalog)? {
        discogs::Reading::Open(catalog) => catalog,
        discogs::Reading::Missing | discogs::Reading::OtherShape => {
            return Ok(vec![None; release_ids.len()]);
        }
    };
    let db = match Community::open_read_only(data_dir).map_err(ReadError::Database)? {
        Reading::Open(db) => Some(db),
        Reading::Missing => None,
        Reading::OtherShape => return Err(ReadError::OtherShape),
    };
    release_ids
        .iter()
        .zip(stored)
        .map(|(&release_id, own)| {
            let master = catalog
                .release_master(release_id)
                .map_err(ReadError::Catalog)?
                .filter(|&id| id > 0);
            master
                .map(|master_id| rating(db.as_ref(), master_id, *own))
                .transpose()
                .map_err(ReadError::Database)
        })
        .collect()
}

/// Master `master_id`'s rating from `db`, `own` its release's values.
fn rating(db: Option<&Community>, master_id: u64, own: Stored) -> Result<Rating, DatabaseError> {
    let (counted, versions_chosen) = match db {
        Some(db) if db.versions(master_id)? == Versions::Listed => {
            let ids = db.most_owned_versions(master_id, CHOSEN)?;
            (db.stored(&ids)?, Some(ids.len() as u64))
        }
        _ => (vec![own], None),
    };
    let rated: Vec<(f64, u64)> = counted
        .into_iter()
        .filter_map(|stored| match stored {
            Stored::Fetched { values, .. }
            | Stored::Failed {
                values: Some(values),
                ..
            } => Some(values),
            _ => None,
        })
        .filter(|values| values.rating_count > 0)
        .map(|values| (values.rating_average, values.rating_count))
        .collect();
    let votes: u64 = rated.iter().map(|&(_, votes)| votes).sum();
    let rating = (votes > 0).then(|| {
        let sum: f64 = rated
            .iter()
            .map(|&(average, votes)| average * count(votes))
            .sum();
        (sum / count(votes), votes)
    });
    Ok(Rating {
        master_id,
        rating,
        versions_rated: rated.len() as u64,
        versions_chosen,
    })
}
