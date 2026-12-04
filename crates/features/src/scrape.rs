//! What the sync queues after the library's releases (ADR 0030), worked out between requests
//! from the scores, the catalog and what the community database holds, so the sync never
//! runs out of work: the versions of the library's masters when the profile or the catalog
//! changes (ADR 0038), the candidates of the lists the owner asked for whenever one is asked for, the
//! popularity sweep once for each list the rebuild computes, then the candidates' ratings a
//! batch at a time.
//!
//! Each look starts from the stored list, so with no catalog or no list nothing is queued
//! here and the sync fetches the library and its refresh alone.

use std::path::Path;
use std::time::SystemTime;

use catalog::community::{Community, Request, RequestKind, Tier};
use catalog::discogs::{Catalog, Reading};
use catalog::score::{self, Scores};

use crate::asked::{self, Asked};
use crate::master;
use crate::profile;
use crate::ratings;
use crate::seed::Seeds;
use crate::sweep;
use crate::sync::SyncError;

/// What the planner last looked at, so a look that would find nothing new costs a `stat`
/// and a query.
#[derive(Debug, Default)]
pub(crate) struct Planner {
    /// The scores file's modification time at the last look; `None` before the first, or
    /// when there was no file.
    scores: Option<SystemTime>,
    /// Whether the list looked at last has no candidate left to queue, or there is none.
    exhausted: bool,
    /// The lists asked for at the last look, with when.
    asked: Vec<(SystemTime, Asked)>,
    /// The kept profile's and the scores file's modification times when the library's
    /// masters were last queued; `None` before the first look. A catalog rebuilt brings a
    /// new list, so the scores file's time also says when the masters may have changed.
    library: Option<(Option<SystemTime>, Option<SystemTime>)>,
}

impl Planner {
    /// Whether a look now could queue something the last didn't: the list was rebuilt, or a
    /// list was asked for.
    ///
    /// # Errors
    ///
    /// When the scores file or the seed lists exist but can't be read.
    pub(crate) fn changed(&self, data_dir: &Path) -> Result<bool, SyncError> {
        Ok(modified(&score::path(data_dir))? != self.scores
            || asked::lists(data_dir)? != self.asked
            || Some(library_files(data_dir)?) != self.library)
    }

    /// Queues what the scores, the catalog and the profile call for that isn't queued yet
    /// at `now`: the library's masters' versions when the profile or the list changed, the
    /// candidates of the lists asked for when one was asked for since the last look, the sweep of a list not swept before, and the next batch of ratings when nothing
    /// never fetched is due. `log` gets a line for each thing queued.
    ///
    /// # Errors
    ///
    /// When the community database, the scores, the catalog or the kept profile fail.
    pub(crate) fn plan(
        &mut self,
        db: &mut Community,
        data_dir: &Path,
        now: i64,
        log: &mut dyn FnMut(&str),
    ) -> Result<(), SyncError> {
        let library = library_files(data_dir)?;
        if Some(library) != self.library {
            master::queue_library(db, data_dir, log)?;
            // Only once they are queued, so a look that failed is tried again.
            self.library = Some(library);
        }
        // A rebuild renames a new file in, so its time changes with the list.
        let scores_modified = modified(&score::path(data_dir))?;
        if scores_modified != self.scores {
            sweep(db, data_dir, log)?;
            // Only once it is queued, so a sweep that failed is tried again.
            self.scores = scores_modified;
            self.exhausted = false;
        }
        let lists = asked::lists(data_dir)?;
        if lists != self.asked {
            // Only the lists asked for since the last look: the others' candidates keep the
            // times they were queued at.
            let new: Vec<(SystemTime, Asked)> = lists
                .iter()
                .filter(|list| !self.asked.contains(list))
                .cloned()
                .collect();
            asked::queue(db, data_dir, &new, log)?;
            self.asked = lists;
        }
        if !self.exhausted && !db.has_unfetched_due(now)? {
            self.exhausted = !ratings(db, data_dir, log)?;
        }
        Ok(())
    }
}

/// Queues the sweep of the list stored in `data_dir` if it wasn't swept before.
fn sweep(db: &mut Community, data_dir: &Path, log: &mut dyn FnMut(&str)) -> Result<(), SyncError> {
    let Reading::Open(scores) = Scores::open_read_only(data_dir)? else {
        return Ok(());
    };
    let computed = scores.computed()?;
    if db.swept()? == Some(computed.finished_at) {
        return Ok(());
    }
    let Reading::Open(catalog) = Catalog::open_read_only(data_dir)? else {
        return Ok(());
    };
    let Some(profile) = profile::kept(data_dir)? else {
        return Ok(());
    };
    let seeds = Seeds::read(&profile, &catalog)?;
    let artists = sweep::artists(&seeds, &catalog)?;
    let masters = sweep::masters(&scores, &catalog)?;
    let list = |kind, items: &[(u64, f64)]| -> Vec<(Request, f64)> {
        items
            .iter()
            .map(|&(id, priority)| (Request { kind, id, page: 1 }, priority))
            .collect()
    };
    let added_artists = db.queue(&list(RequestKind::ArtistReleases, &artists), Tier::Artists)?;
    let added_masters = db.queue(&list(RequestKind::MasterVersions, &masters), Tier::Masters)?;
    db.set_swept(computed.finished_at)?;
    log(&format!(
        "sweep: {} artists ({added_artists} new) and {} masters ({added_masters} new) queued",
        artists.len(),
        masters.len()
    ));
    Ok(())
}

/// Queues the next batch of ratings from the list stored in `data_dir`, and returns whether
/// there was one: false when there is no list or every candidate was queued.
fn ratings(
    db: &mut Community,
    data_dir: &Path,
    log: &mut dyn FnMut(&str),
) -> Result<bool, SyncError> {
    let Reading::Open(scores) = Scores::open_read_only(data_dir)? else {
        return Ok(false);
    };
    let batch = ratings::next_batch(&scores, db)?;
    let Some(&(_, first)) = batch.first() else {
        return Ok(false);
    };
    db.queue(&batch, Tier::Ratings)?;
    log(&format!(
        "ratings: {} candidates queued, the first at priority {first:.3}",
        batch.len()
    ));
    Ok(true)
}

/// The kept profile's and the scores file's modification times, `None` for a file that
/// isn't there.
fn library_files(data_dir: &Path) -> Result<(Option<SystemTime>, Option<SystemTime>), SyncError> {
    Ok((
        modified(&profile::path(data_dir))?,
        modified(&score::path(data_dir))?,
    ))
}

/// A file's modification time, `None` when there is no file.
fn modified(path: &Path) -> Result<Option<SystemTime>, SyncError> {
    match std::fs::metadata(path) {
        Ok(metadata) => metadata
            .modified()
            .map(Some)
            .map_err(|error| SyncError::Io(path.to_path_buf(), error)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(SyncError::Io(path.to_path_buf(), error)),
    }
}
