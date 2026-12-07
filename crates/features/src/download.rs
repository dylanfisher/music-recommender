//! The download runner (downloads.md, Search and ranking, Downloading): one loop that searches
//! for the queued jobs, chooses their candidates, downloads them through slskd, falls to the
//! next candidate when a peer stalls, goes offline or fails, and retries the ones not found
//! on a schedule.
//! With the stager ([`crate::stager`]), which copies the `downloaded` jobs into staging on a
//! thread of its own, it is the one writer of the service's states; the API and the
//! commands only create, retry and cancel jobs and record the player's reports.
//!
//! Everything it waits on goes through the injected [`Clock`], so a test runs it against a
//! stub slskd with a made-up clock and nothing sleeps.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use catalog::community::{LockError, SyncLock};
use catalog::download::Answer;
pub use catalog::download::Outcome;
use catalog::error::DatabaseError;
// The store's types, for the API and the commands, which reach the store through here.
pub use catalog::download::{
    Candidate, CandidateFile, Chosen, Downloads, Event, File, Format, Handoff, Hold, Job, Listing,
    MAX_TRACKS, NewJob, Policy, Progress, Refusal, Release, Search, Source, Stage, State, Tagging,
    TaggingStatus, Track, Upgrade,
};
use config::Config;
use sources::slskd::client::{self as slskd, Client, Transfer, TransferState};

use crate::clock::{Clock, unix_seconds};
use crate::query::{SEARCH_TIMEOUT, queries};
use crate::rank::{self, NO_AUDIO, Peer};
use crate::staging::{self, job_folder, under};

/// How often `serve` runs a round: slskd's transfers are read this often while a job is
/// downloading. The stager's `serve` runs at the same pace.
pub(crate) const POLL: Duration = Duration::from_secs(5);

/// How long `serve` waits after a round that slskd or the database failed.
pub(crate) const SERVE_RETRY: Duration = Duration::from_mins(1);

/// The most jobs downloading at once.
const MAX_DOWNLOADING: usize = 4;

/// A file that fails this many times fails its candidate.
const FILE_FAILURES: u32 = 3;

/// The largest file and album downloaded, in bytes: 2048 MB and 4096 MB.
const MAX_FILE_BYTES: u64 = 2048 * 1024 * 1024;
const MAX_JOB_BYTES: u64 = 4096 * 1024 * 1024;

/// Reads the bytes free on the volume holding a path; [`staging::free_space`] in `serve`.
pub type FreeSpace = dyn Fn(&Path) -> io::Result<u64> + Send + Sync;

/// The least time from one search's start to the next one's, so the account isn't
/// throttled for searching too often.
const SEARCH_GAP: Duration = Duration::from_secs(15);

/// How often a running search is read back while slskd collects responses.
const SEARCH_POLL: Duration = Duration::from_secs(1);

/// How long past its timeout a search may run before it is stopped and read as it is.
const SEARCH_GRACE: Duration = Duration::from_secs(15);

/// How long to wait after slskd answers 429 to a new search, and how many times to try.
const BUSY_BACKOFF: Duration = Duration::from_secs(5);
const BUSY_TRIES: u32 = 6;

/// The wait before each search attempt after the first: a day after each of the first
/// `DAILY_RETRIES` attempts, then a week, since a missing album often turns up within days.
const DAILY: Duration = Duration::from_hours(24);
const DAILY_RETRIES: u32 = 7;
const WEEKLY: Duration = Duration::from_hours(7 * 24);

/// After this many search attempts a job stays `not_found` until the owner retries it: 7
/// daily searches and 4 weekly ones after the first, about five weeks in all.
const MAX_ATTEMPTS: u32 = 12;

/// The window `slskd.searches_per_hour` counts searches in.
const SEARCH_CAP_WINDOW: Duration = Duration::from_hours(1);

/// Soulseek.NET's words, lowercased, in a transfer's exception when the peer is offline or
/// can't be reached: slskd has no transfer state of its own for either.
const OFFLINE_WORDS: [&str; 2] = [
    "appears to be offline",
    "failed to establish a direct or indirect",
];

/// Why a candidate is dropped.
enum Drop {
    /// A file failed 3 times, is too large, or slskd wouldn't queue it: with no candidate
    /// left the job searches again at once.
    Failed(String),
    /// The peer is offline, or can't be reached.
    Offline,
    /// The candidate gained no bytes for `slskd.stall_minutes`.
    Stalled,
}

/// Why the runner couldn't run, or stopped a round of work.
#[derive(Debug)]
pub enum RunError {
    /// Another runner holds the lock file.
    Busy(std::path::PathBuf),
    /// The lock file can't be opened or locked.
    Lock(std::path::PathBuf, std::io::Error),
    /// The config has no `[slskd]` and `[staging]` tables.
    Off(PathBuf),
    /// The downloads database failed.
    Database(DatabaseError),
    /// A folder couldn't be read or written. Holds what was wrong.
    Disk(String),
    /// slskd refused the key, or is in trouble; the job waits for the next round.
    Slskd(String),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy(path) => write!(
                f,
                "another download runner is running (it holds {})",
                path.display()
            ),
            Self::Lock(path, error) => write!(f, "{}: {error}", path.display()),
            Self::Off(config) => write!(
                f,
                "the downloads are off: {} has no [slskd] and [staging] tables",
                config.display()
            ),
            Self::Database(error) => error.fmt(f),
            Self::Disk(problem) => f.write_str(problem),
            Self::Slskd(problem) => write!(f, "slskd: {problem}"),
        }
    }
}

impl std::error::Error for RunError {}

impl From<DatabaseError> for RunError {
    fn from(error: DatabaseError) -> Self {
        Self::Database(error)
    }
}

impl From<LockError> for RunError {
    fn from(error: LockError) -> Self {
        match error {
            LockError::Busy(path) => Self::Busy(path),
            LockError::Io(path, error) => Self::Lock(path, error),
        }
    }
}

/// The words for an slskd error in a log line or a job's reason.
fn words(error: &slskd::Error) -> String {
    match error {
        slskd::Error::Refused(status) => {
            format!("slskd refused the API key (HTTP {status}); check slskd.api_key in the config")
        }
        slskd::Error::Busy => "slskd is busy starting another search (429)".to_string(),
        slskd::Error::NotFound(words) => format!("slskd answered 404: {words}"),
        slskd::Error::Trouble(problem) | slskd::Error::BadReply(problem) => problem.clone(),
    }
}

/// The runner: the downloads store, slskd, the clock, and what it remembers between rounds.
pub struct Runner<'a> {
    store: Downloads,
    client: &'a Client,
    clock: &'a dyn Clock,
    free_space: &'a FreeSpace,
    log: &'a mut dyn FnMut(&str),
    /// `slskd.downloads_dir` and `staging.dir`.
    downloads_dir: PathBuf,
    staging_dir: PathBuf,
    /// `slskd.stall_minutes`, `slskd.search_again_minutes` and `slskd.searches_per_hour`.
    stall_after: Duration,
    search_again_after: Vec<Duration>,
    searches_per_hour: u32,
    /// When the last search started.
    last_search: Option<SystemTime>,
    /// When each search of the last hour started, oldest first.
    searches: VecDeque<SystemTime>,
    /// Each downloading job's bytes received when last read, and when they last grew. Kept
    /// in memory, so a restart gives a stalled candidate its whole wait again.
    received: HashMap<i64, (u64, SystemTime)>,
    /// Each job's file failures so far, by the file's remote path, and the transfers
    /// already counted.
    failures: HashMap<(i64, String), u32>,
    counted: HashSet<String>,
    /// Lines about trouble that each round meets again, logged once.
    logged: HashSet<String>,
    _lock: SyncLock,
}

impl<'a> Runner<'a> {
    /// Takes the runner's lock in the data directory, opens the store, and puts a search a
    /// stopped runner left running back in the queue, as the same attempt. Jobs left
    /// enqueueing or downloading carry on: their transfers are adopted, never enqueued
    /// again.
    ///
    /// # Errors
    ///
    /// When the downloads are off, another runner holds the lock, or the database fails.
    pub fn start(
        config: &'a Config,
        client: &'a Client,
        clock: &'a dyn Clock,
        free_space: &'a FreeSpace,
        log: &'a mut dyn FnMut(&str),
    ) -> Result<Self, RunError> {
        let settings = config
            .downloads
            .as_ref()
            .ok_or_else(|| RunError::Off(config.path.clone()))?;
        let lock = Downloads::lock(&config.data_dir)?;
        let mut runner = Self {
            store: Downloads::open(&config.data_dir)?,
            client,
            clock,
            free_space,
            log,
            downloads_dir: settings.slskd_downloads_dir.clone(),
            staging_dir: settings.staging_dir.clone(),
            stall_after: settings.stall_after,
            search_again_after: settings.search_again_after.clone(),
            searches_per_hour: settings.searches_per_hour,
            last_search: None,
            searches: VecDeque::new(),
            received: HashMap::new(),
            failures: HashMap::new(),
            counted: HashSet::new(),
            logged: HashSet::new(),
            _lock: lock,
        };
        let now = runner.now();
        for id in runner.store.ids(State::Searching)? {
            let requeued = runner.store.transition(id, Event::Requeue, now)?;
            if runner.settle(id, requeued).is_some() {
                (runner.log)(&format!("job {id}: back in the queue after a restart"));
            }
        }
        Ok(runner)
    }

    /// One round of work: jobs that ended 30 days ago purged; rejected, cancelled and
    /// requeued jobs' transfers stopped and their files deleted, and imported jobs' empty
    /// folders removed;
    /// slskd's copies still ledgered for staged, approved and imported jobs deleted; each
    /// download read; chosen candidates enqueued, up to 4 jobs downloading; the `not_found`
    /// jobs that are due back in the queue; and the oldest queued job with nothing left to
    /// delete searched for, unless `slskd.searches_per_hour` searches started in the last
    /// hour. The stager copies the downloaded jobs meanwhile.
    ///
    /// # Errors
    ///
    /// When the database fails, a folder can't be used, or slskd can't be; the job it was
    /// on carries on in the next round.
    pub fn tick(&mut self) -> Result<(), RunError> {
        let purged = self.store.purge(self.now())?;
        if purged > 0 {
            (self.log)(&format!("purged {purged} jobs that ended 30 days ago"));
        }
        self.cleanup()?;
        self.clear_imported()?;
        self.retry_slskd_deletes()?;
        for id in self.store.ids(State::Downloading)? {
            self.poll(id)?;
        }
        for id in self.store.ids(State::CandidateFound)? {
            if self.store.ids(State::Downloading)?.len() >= MAX_DOWNLOADING {
                break;
            }
            self.enqueue(id)?;
        }
        self.requeue_due()?;
        if let Some(id) = self.next_queued()?
            && self.may_search()
        {
            self.search(id)?;
        }
        Ok(())
    }

    /// The oldest queued job whose files from before a requeue are gone. One still deleting
    /// them waits: its new copy would be staged in the same folder, and its new download
    /// ledgered beside the paths the cleanup deletes.
    fn next_queued(&self) -> Result<Option<i64>, RunError> {
        let deleting: HashSet<i64> = self.store.cleanup_pending()?.into_iter().collect();
        let queued = self.store.ids(State::Queued)?;
        Ok(queued.into_iter().find(|id| !deleting.contains(id)))
    }

    /// Whether fewer than `slskd.searches_per_hour` searches started in the last hour; the
    /// first time it isn't, a line says so.
    fn may_search(&mut self) -> bool {
        let now = self.clock.now();
        while self
            .searches
            .front()
            .is_some_and(|&at| now.duration_since(at).unwrap_or_default() >= SEARCH_CAP_WINDOW)
        {
            self.searches.pop_front();
        }
        let room = self.searches.len() < self.searches_per_hour as usize;
        if !room {
            self.log_once(format!(
                "downloads: {} searches started in the last hour, the most                  slskd.searches_per_hour allows; the queue waits",
                self.searches_per_hour
            ));
        }
        room
    }

    fn now(&self) -> i64 {
        unix_seconds(self.clock.now())
    }

    /// Puts each `not_found` job whose next attempt is due back in the queue.
    fn requeue_due(&mut self) -> Result<(), RunError> {
        let now = self.now();
        for id in self.store.ids(State::NotFound)? {
            let Some(job) = self.store.job(id, now)? else {
                continue;
            };
            if job.next_attempt_at.is_some_and(|at| at <= now) {
                let requeued = self.store.transition(id, Event::Requeue, now)?;
                self.settle(id, requeued);
            }
        }
        Ok(())
    }

    /// Searches for job `id`: each query in turn, stopping at the first with an accepted
    /// candidate.
    fn search(&mut self, id: i64) -> Result<(), RunError> {
        let searching = self.store.transition(id, Event::Search, self.now())?;
        let Some(job) = self.settle(id, searching) else {
            return Ok(());
        };
        self.searches.push_back(self.clock.now());
        let tracklists = self.store.tracklists(id)?;
        let tried = match self.store.tried_peers(id)? {
            Ok(tried) => tried,
            Err(refusal) => {
                self.settle(id, Err(refusal));
                return Ok(());
            }
        };
        let release = rank::Release {
            artist: &job.release.artist,
            title: &job.release.title,
            year: job.release.year,
            tracklists: &tracklists,
        };
        let mut reason = String::new();
        // The tried peers any query's answers would have accepted, best first.
        let mut tried_matches: Vec<String> = Vec::new();
        let texts = queries(&job.release.artist, &job.release.title);
        for (number, text) in (1..).zip(&texts) {
            let peers = match self.query(id, text, number, texts.len(), &tried) {
                Ok(peers) => peers,
                Err(error) => return self.search_failed(id, &error),
            };
            // A peer a download was started from is never chosen again for the job.
            let (peers, tried_answers): (Vec<Peer>, Vec<Peer>) = peers
                .into_iter()
                .partition(|peer| !tried.contains(&peer.username));
            match rank::rank(&release, &peers, job.format_policy) {
                Ok(candidates) => {
                    let found = self.store.found(id, &candidates, self.now())?;
                    if let Some(job) = self.settle(id, found) {
                        let what = format!(
                            "{} candidates, the first from {}",
                            candidates.len(),
                            candidates[0].peer
                        );
                        self.log_job(&job, &what);
                    }
                    return Ok(());
                }
                // The first query's miss stands unless it found no audio at all.
                Err(miss) => {
                    if reason.is_empty() || reason == NO_AUDIO {
                        reason = miss;
                    }
                }
            }
            if let Ok(candidates) = rank::rank(&release, &tried_answers, job.format_policy) {
                for candidate in candidates {
                    if !tried_matches.contains(&candidate.peer) {
                        tried_matches.push(candidate.peer);
                    }
                }
            }
        }
        // No untried peer had it in any query; say so when a tried one did.
        if !tried_matches.is_empty() {
            reason = format!(
                "only peers already tried have it: {}",
                tried_matches.join(", ")
            );
        }
        let next = next_attempt(job.attempt).map(|after| self.now() + secs(after));
        let not_found = self.store.not_found(id, &reason, next, self.now())?;
        if let Some(job) = self.settle(id, not_found) {
            self.log_job(&job, &format!("not found: {reason}"));
        }
        Ok(())
    }

    /// A search that slskd couldn't run. A reply slskd doesn't send fails the job's search;
    /// anything else puts the job back as the same attempt and stops the round.
    fn search_failed(&mut self, id: i64, error: &slskd::Error) -> Result<(), RunError> {
        let now = self.now();
        if let slskd::Error::BadReply(problem) = error {
            let reason = format!("slskd's search reply: {problem}");
            let failed = self.store.fail(id, Stage::Search, &reason, now)?;
            if self.settle(id, failed).is_some() {
                (self.log)(&format!("job {id}: search failed: {reason}"));
            }
            return Ok(());
        }
        let requeued = self.store.transition(id, Event::Requeue, now)?;
        self.settle(id, requeued);
        Err(RunError::Slskd(words(error)))
    }

    /// Runs one search for `text`, query `number` of `count` for job `id`, and answers the
    /// peers' responses: waits out the gap since the last search, starts it (backing off
    /// while slskd is busy), reads it back until it completes, writing to the job what it
    /// has collected each time that grows, leaving out the `tried_peers` it can't choose,
    /// and deletes it.
    fn query(
        &mut self,
        id: i64,
        text: &str,
        number: u32,
        count: usize,
        tried_peers: &[String],
    ) -> Result<Vec<Peer>, slskd::Error> {
        if let Some(last) = self.last_search {
            let since = self.clock.now().duration_since(last).unwrap_or_default();
            if let Some(left) = SEARCH_GAP.checked_sub(since).filter(|left| !left.is_zero()) {
                self.clock.sleep(left);
            }
        }
        let mut tries = 0;
        let started = loop {
            self.last_search = Some(self.clock.now());
            match self.client.start_search(text, SEARCH_TIMEOUT) {
                Err(slskd::Error::Busy) if tries + 1 < BUSY_TRIES => {
                    tries += 1;
                    self.clock.sleep(BUSY_BACKOFF);
                }
                other => break other?,
            }
        };
        let began = self.clock.now();
        let mut report = Search {
            query: text.to_string(),
            number,
            count: u32::try_from(count).expect("an attempt has at most 2 queries"),
            peers: 0,
            files: 0,
            started_at: unix_seconds(began),
        };
        // Cleared after a write the store refuses (the job was cancelled or retried
        // meanwhile) or fails; either is logged once, and the search runs on.
        let mut reporting = true;
        let mut stopped = false;
        let mut search = started;
        loop {
            if reporting {
                let choosable = || {
                    search
                        .responses
                        .iter()
                        .filter(|r| !tried_peers.contains(&r.username))
                };
                report.peers = choosable().count() as u64;
                report.files = choosable().map(|r| r.files.len() as u64).sum();
                match self.store.search(id, &report, self.now()) {
                    Ok(answer) => reporting = self.settle(id, answer).is_some(),
                    Err(error) => {
                        (self.log)(&format!("job {id}: can't record its search: {error}"));
                        reporting = false;
                    }
                }
            }
            if search.complete || stopped {
                break;
            }
            self.clock.sleep(SEARCH_POLL);
            let running = self.clock.now().duration_since(began).unwrap_or_default();
            if running > SEARCH_TIMEOUT + SEARCH_GRACE {
                self.client.cancel_search(&search.id)?;
                stopped = true;
            }
            search = self.client.search(&search.id)?;
        }
        self.client.delete_search(&search.id)?;
        Ok(search.responses.into_iter().map(peer).collect())
    }

    /// Enqueues the chosen candidate of job `id`, recorded before anything is sent. The
    /// peer's transfers are read first, and files slskd already has (a runner stopped
    /// between the request and its record) are adopted rather than enqueued again, since
    /// slskd would download a second copy under another name.
    fn enqueue(&mut self, id: i64) -> Result<(), RunError> {
        let Some(candidate) = self.store.chosen(id)? else {
            return Ok(());
        };
        let total: u64 = candidate.files.iter().map(|file| file.size).sum();
        if let Some(file) = candidate.files.iter().find(|f| f.size > MAX_FILE_BYTES) {
            let reason = format!("{} is over {} MB", file.name, MAX_FILE_BYTES >> 20);
            return self.fall_back(id, &candidate, Drop::Failed(reason));
        }
        if total > MAX_JOB_BYTES {
            let reason = format!("the album is over {} MB", MAX_JOB_BYTES >> 20);
            return self.fall_back(id, &candidate, Drop::Failed(reason));
        }
        let free = (self.free_space)(&self.downloads_dir).map_err(|error| {
            RunError::Disk(format!(
                "free space on {}: {error}",
                self.downloads_dir.display()
            ))
        })?;
        if free < total {
            let reason = format!(
                "{} MB free in slskd's downloads folder, and the album needs {} MB",
                free >> 20,
                total.div_ceil(1 << 20)
            );
            let failed = self.store.fail(id, Stage::Download, &reason, self.now())?;
            if let Some(job) = self.settle(id, failed) {
                self.log_job(&job, &format!("download failed: {reason}"));
            }
            return Ok(());
        }
        let transfers = self.transfers(&candidate.peer)?;
        // A transfer already in slskd for the file is adopted when it is live, or succeeded
        // with the file there. Any other record is stale: it is removed and the file
        // enqueued again.
        let mut missing = Vec::new();
        for file in &candidate.files {
            let kept = match transfers.iter().rev().find(|t| t.filename == file.remote) {
                None => false,
                Some(transfer) => {
                    let kept = match transfer.state {
                        TransferState::Succeeded => {
                            located(&self.downloads_dir, id, file).is_some()
                        }
                        TransferState::Requested
                        | TransferState::Queued
                        | TransferState::QueuedLocally
                        | TransferState::QueuedRemotely
                        | TransferState::Initializing
                        | TransferState::InProgress => true,
                        _ => false,
                    };
                    if !kept {
                        for stale in transfers.iter().filter(|t| t.filename == file.remote) {
                            self.cancel_transfer(&candidate.peer, &stale.id)?;
                        }
                    }
                    kept
                }
            };
            if !kept {
                missing.push((file.remote.clone(), file.size));
            }
        }
        let adopted = candidate.files.len() - missing.len();
        if !missing.is_empty() {
            match self
                .client
                .enqueue(&candidate.peer, &missing, &job_folder(id))
            {
                Ok(queued) => {
                    // A transfer slskd took makes the peer tried, and no later search for
                    // the job picks it again; a peer refused at once, offline, never was.
                    if queued.failures.len() < missing.len() {
                        self.store.add_tried_peer(id, &candidate.peer)?;
                    }
                    if let Some((file, message)) = queued.failures.first() {
                        let reason = format!("slskd didn't queue {file}: {message}");
                        return self.fall_back(id, &candidate, Drop::Failed(reason));
                    }
                }
                Err(slskd::Error::NotFound(words)) => {
                    (self.log)(&format!("job {id}: slskd answered 404: {words}"));
                    return self.fall_back(id, &candidate, Drop::Offline);
                }
                Err(error) => return Err(RunError::Slskd(words(&error))),
            }
        }
        if missing.is_empty() {
            // Every file was in slskd already: a runner stopped after slskd took them.
            self.store.add_tried_peer(id, &candidate.peer)?;
        }
        let downloading = self.store.transition(id, Event::Download, self.now())?;
        if let Some(job) = self.settle(id, downloading) {
            let what = format!(
                "downloading {} files from {} ({adopted} already in slskd)",
                candidate.files.len(),
                candidate.peer
            );
            self.log_job(&job, &what);
        }
        Ok(())
    }

    /// Reads job `id`'s transfers: each finished file is found on disk and ledgered, a
    /// failed one is enqueued again until it has failed 3 times, and a candidate whose
    /// file fails 3 times, whose peer is offline, or that gains no bytes for
    /// `slskd.stall_minutes` (every file queued, locally or remotely, or nothing arriving),
    /// falls to the next candidate.
    fn poll(&mut self, id: i64) -> Result<(), RunError> {
        let Some(candidate) = self.store.chosen(id)? else {
            return Ok(());
        };
        let transfers = self.transfers(&candidate.peer)?;
        let ledger: HashSet<String> = self.store.ledger(id)?.into_iter().collect();
        let now = self.clock.now();
        let mut done = 0;
        let mut bytes_done = 0;
        for file in &candidate.files {
            if located(&self.downloads_dir, id, file)
                .is_some_and(|(path, _)| ledger.contains(&path))
            {
                done += 1;
                bytes_done += file.size;
                continue;
            }
            // slskd keeps a file's last transfer at the end of the list.
            let transfer = transfers.iter().rev().find(|t| t.filename == file.remote);
            let problem = match transfer.map(|t| t.state) {
                // slskd marks a transfer done a moment before it moves the file out of its
                // incomplete folder, so a file not there yet is waited for: it stays
                // missing only while the candidate gains no bytes, and then it stalls.
                Some(TransferState::Succeeded)
                    if located(&self.downloads_dir, id, file).is_none() =>
                {
                    self.log_once(format!(
                        "job {id}: slskd finished {} but it isn't in {} with its size yet",
                        file.name,
                        self.downloads_dir.display()
                    ));
                    None
                }
                Some(TransferState::Succeeded) => match self.adopt(id, file)? {
                    Ok(()) => {
                        done += 1;
                        bytes_done += file.size;
                        None
                    }
                    Err(reason) => Some(Drop::Failed(reason)),
                },
                Some(
                    TransferState::Errored
                    | TransferState::Rejected
                    | TransferState::TimedOut
                    | TransferState::Cancelled
                    | TransferState::Aborted,
                ) if transfer.is_some_and(offline) => Some(Drop::Offline),
                Some(
                    TransferState::Errored
                    | TransferState::Rejected
                    | TransferState::TimedOut
                    | TransferState::Cancelled
                    | TransferState::Aborted,
                )
                | None => self.failed_file(id, &candidate.peer, file, transfer)?,
                Some(TransferState::InProgress) => {
                    bytes_done += transfer.map_or(0, |t| t.bytes_transferred);
                    None
                }
                Some(_) => None,
            };
            if let Some(drop) = problem {
                return self.fall_back(id, &candidate, drop);
            }
        }
        if done == candidate.files.len() {
            self.received.remove(&id);
            let downloaded = self
                .store
                .transition(id, Event::Downloaded, unix_seconds(now))?;
            if let Some(job) = self.settle(id, downloaded) {
                self.log_job(&job, State::Downloaded.name());
            }
            return Ok(());
        }
        if self.stalled(id, bytes_done, now) {
            return self.fall_back(id, &candidate, Drop::Stalled);
        }
        let now = unix_seconds(now);
        let progress = Progress {
            files_done: done as u64,
            files_total: candidate.files.len() as u64,
            bytes_done,
            bytes_total: candidate.files.iter().map(|file| file.size).sum(),
        };
        let progressed = self.store.progress(id, progress, now)?;
        self.settle(id, progressed);
        Ok(())
    }

    /// Whether job `id`, with `received` bytes now, has gained none for
    /// `slskd.stall_minutes`. The wait starts the first time the runner reads the job.
    fn stalled(&mut self, id: i64, received: u64, now: SystemTime) -> bool {
        let (last, since) = self.received.entry(id).or_insert((received, now));
        if received > *last {
            *since = now;
        }
        // A failed file enqueued again starts from nothing, so this can fall.
        *last = received;
        now.duration_since(*since).unwrap_or_default() >= self.stall_after
    }

    /// A file whose transfer failed or is gone from slskd: counted once, then enqueued
    /// again, or why its candidate is dropped: the third failure, or the peer offline when
    /// it is enqueued again.
    fn failed_file(
        &mut self,
        id: i64,
        peer: &str,
        file: &CandidateFile,
        transfer: Option<&Transfer>,
    ) -> Result<Option<Drop>, RunError> {
        if let Some(transfer) = transfer
            && !self.counted.insert(transfer.id.clone())
        {
            return Ok(None);
        }
        let count = self.failures.entry((id, file.remote.clone())).or_insert(0);
        *count += 1;
        if *count >= FILE_FAILURES {
            let why = transfer
                .and_then(|t| t.exception.clone())
                .unwrap_or_else(|| "gone from slskd".to_string());
            return Ok(Some(Drop::Failed(format!(
                "{} failed {FILE_FAILURES} times, the last: {why}",
                file.name
            ))));
        }
        if let Some(transfer) = transfer {
            self.cancel_transfer(peer, &transfer.id)?;
        }
        match self
            .client
            .enqueue(peer, &[(file.remote.clone(), file.size)], &job_folder(id))
        {
            Ok(_) => Ok(None),
            Err(slskd::Error::NotFound(words)) => {
                (self.log)(&format!("job {id}: slskd answered 404: {words}"));
                Ok(Some(Drop::Offline))
            }
            Err(error) => Err(RunError::Slskd(words(&error))),
        }
    }

    /// Ledgers a file slskd finished, where it landed, or answers why it can't be.
    fn adopt(&mut self, id: i64, file: &CandidateFile) -> Result<Result<(), String>, RunError> {
        let Some((path, folder)) = located(&self.downloads_dir, id, file) else {
            return Ok(Err(format!(
                "slskd finished {} but it isn't in {} with its size",
                file.name,
                self.downloads_dir.display()
            )));
        };
        // A file that landed outside the job's folder shares slskd's folder with whatever
        // else came from that peer's folder; a second job there would ledger the first's.
        if !folder.ends_with(&job_folder(id))
            && let Some(other) = self
                .store
                .ledgered_in(&folder)?
                .into_iter()
                .find(|&other| other != id)
        {
            return Ok(Err(format!(
                "{} shares {folder} with job {other}",
                file.name
            )));
        }
        self.store.ledger_add(id, &path)?;
        Ok(Ok(()))
    }

    /// Drops the candidate: ledgers the files slskd finished for it and deletes them with
    /// the rest it ledgered, cancels and removes its transfers, and chooses the next stored
    /// candidate. With none left, a failed candidate's job searches again at once as a new
    /// attempt, or fails after the last; a stalled or offline one's waits the next of
    /// `slskd.search_again_minutes`, or gives up after the last.
    fn fall_back(&mut self, id: i64, candidate: &Candidate, drop: Drop) -> Result<(), RunError> {
        let reason = match &drop {
            Drop::Failed(reason) => reason.clone(),
            Drop::Offline => format!("{} is offline", candidate.peer),
            Drop::Stalled => format!(
                "{} sent nothing for {} min",
                candidate.peer,
                self.stall_after.as_secs() / 60
            ),
        };
        self.ledger_finished(id, candidate)?;
        self.stop_transfers(candidate)?;
        self.remove_downloads(id)?;
        self.failures.retain(|(job, _), _| *job != id);
        self.received.remove(&id);
        let now = self.now();
        (self.log)(&format!("job {id}: dropped {}: {reason}", candidate.peer));
        let next = match self.store.next_candidate(id, now)? {
            Ok(Some(job)) => {
                let next = self.store.chosen(id)?.map(|c| c.peer).unwrap_or_default();
                self.log_job(&job, &format!("trying the next candidate, from {next}"));
                return Ok(());
            }
            Ok(None) => {
                let Some(job) = self.store.job(id, now)? else {
                    return Ok(());
                };
                let again = usize::try_from(job.searched_again).unwrap_or(usize::MAX);
                match (drop, self.search_again_after.get(again)) {
                    (Drop::Failed(_), _) if job.attempt >= MAX_ATTEMPTS => {
                        let reason = format!("every candidate failed; the last: {reason}");
                        self.store.fail(id, Stage::Download, &reason, now)?
                    }
                    (Drop::Failed(_), _) => self.store.transition(id, Event::Requeue, now)?,
                    (_, Some(&wait)) => {
                        self.store
                            .search_again(id, &reason, now + secs(wait), now)?
                    }
                    (_, None) => {
                        let reason = match again {
                            0 => format!("gave up: {reason}"),
                            _ => format!("gave up after searching again {again} times: {reason}"),
                        };
                        self.store.fail(id, Stage::Download, &reason, now)?
                    }
                }
            }
            Err(refusal) => Err(refusal),
        };
        if let Some(job) = self.settle(id, next) {
            self.log_job(&job, "no candidate left");
        }
        Ok(())
    }

    /// Ledgers each of the candidate's files that slskd finished and the runner hasn't
    /// ledgered yet, so that dropping or cancelling it deletes the file rather than leaving
    /// it for a later candidate to adopt. A file that can't be adopted is left, and logged
    /// once.
    fn ledger_finished(&mut self, id: i64, candidate: &Candidate) -> Result<(), RunError> {
        let transfers = self.transfers(&candidate.peer)?;
        let ledger: HashSet<String> = self.store.ledger(id)?.into_iter().collect();
        for file in &candidate.files {
            let finished = transfers
                .iter()
                .rev()
                .find(|t| t.filename == file.remote)
                .is_some_and(|t| t.state == TransferState::Succeeded);
            let ledgered = located(&self.downloads_dir, id, file)
                .is_some_and(|(path, _)| ledger.contains(&path));
            if finished
                && !ledgered
                && let Err(reason) = self.adopt(id, file)?
            {
                self.log_once(format!("job {id}: {reason}, so it stays"));
            }
        }
        Ok(())
    }

    /// Cancels every transfer slskd has for the candidate's files, and drops its record.
    fn stop_transfers(&mut self, candidate: &Candidate) -> Result<(), RunError> {
        for transfer in self.transfers(&candidate.peer)? {
            if candidate
                .files
                .iter()
                .any(|f| f.remote == transfer.filename)
            {
                self.cancel_transfer(&candidate.peer, &transfer.id)?;
            }
        }
        Ok(())
    }

    fn cancel_transfer(&mut self, peer: &str, id: &str) -> Result<(), RunError> {
        match self.client.cancel_download(peer, id) {
            Ok(()) | Err(slskd::Error::NotFound(_)) => Ok(()),
            Err(error) => Err(RunError::Slskd(words(&error))),
        }
    }

    /// The peer's transfers slskd has a record of; none when it answers 404 for a user
    /// with none.
    fn transfers(&self, peer: &str) -> Result<Vec<Transfer>, RunError> {
        match self.client.downloads(peer) {
            Ok(transfers) => Ok(transfers),
            Err(slskd::Error::NotFound(_)) => Ok(Vec::new()),
            Err(error) => Err(RunError::Slskd(words(&error))),
        }
    }

    /// Deletes each file job `id` ledgered under slskd's downloads folder, and answers
    /// whether all are gone. One that can't be deleted stays ledgered and is logged.
    fn remove_downloads(&mut self, id: i64) -> Result<bool, RunError> {
        let mut all = true;
        for path in self.store.ledger(id)? {
            match staging::remove_ledgered(&self.downloads_dir, &path) {
                Ok(()) => self.store.ledger_remove(id, &path)?,
                Err(error) => {
                    self.log_once(format!("job {id}: can't delete {path}: {error}"));
                    all = false;
                }
            }
        }
        Ok(all)
    }

    /// For each job with `cleanup_pending`: a cancelled job's finished files are ledgered
    /// and its transfers stopped, then its files deleted, slskd's and the staged ones, and the flag cleared once they are
    /// gone. A staged folder holding a file the ledger doesn't keeps the flag, and is logged
    /// once.
    fn cleanup(&mut self) -> Result<(), RunError> {
        let now = self.now();
        for id in self.store.cleanup_pending()? {
            let Some(job) = self.store.job(id, now)? else {
                continue;
            };
            if job.state == State::Cancelled
                && let Some(candidate) = self.store.chosen(id)?
            {
                self.ledger_finished(id, &candidate)?;
                self.stop_transfers(&candidate)?;
            }
            let downloads_gone = self.remove_downloads(id)?;
            // A requeued job no longer shows its staged copy; the stager's ledger and the
            // folder it always uses still name it.
            let folder = job.staged_path.clone().unwrap_or_else(|| job_folder(id));
            let names = self.store.staged_files(id)?;
            let staged_problem = if names.is_empty() {
                None
            } else {
                self.remove_staged(&job, &folder, &names, true)
            };
            if job.state == State::Queued
                && let Some(problem) = &staged_problem
            {
                let reason = format!("waiting to delete {folder} in the staging folder: {problem}");
                let held = self.store.cleanup_held(id, &reason, now)?;
                self.settle(id, held);
            }
            if downloads_gone && staged_problem.is_none() {
                let done = self.store.cleanup_done(id, now)?;
                if let Some(job) = self.settle(id, done) {
                    self.log_job(&job, "its files are deleted");
                }
            }
        }
        Ok(())
    }

    /// Deletes the job's staged `folder` through its ledger, the `names` the stager copied,
    /// or with `delete_files` false only the folders an import left empty, and answers why
    /// it isn't gone, or `None` once it is. What can't be deleted is logged once and tried
    /// again next round.
    fn remove_staged(
        &mut self,
        job: &Job,
        folder: &str,
        names: &[String],
        delete_files: bool,
    ) -> Option<String> {
        match staging::remove_staged(&self.staging_dir, folder, names, delete_files) {
            Ok(true) => None,
            Ok(false) => {
                self.log_once(format!(
                    "job {}: {folder} in the staging folder holds files it didn't stage; \
                     they stay",
                    job.id
                ));
                Some("it holds files the service didn't stage".to_string())
            }
            Err(error) => {
                self.log_once(format!(
                    "job {}: can't remove {folder} in the staging folder: {error}",
                    job.id
                ));
                Some(error.to_string())
            }
        }
    }

    /// Removes each imported job's staged folder once the player has moved every file out.
    fn clear_imported(&mut self) -> Result<(), RunError> {
        let now = self.now();
        for id in self.store.ids(State::Imported)? {
            if let Some(job) = self.store.job(id, now)?
                && let Some(folder) = &job.staged_path
            {
                let names: Vec<String> = job.files.iter().map(|f| f.name.clone()).collect();
                self.remove_staged(&job, folder, &names, false);
            }
        }
        Ok(())
    }

    /// Deletes the slskd copies still ledgered for staged, approved and imported jobs: the
    /// first round after the stager staged a job, and again while a delete fails.
    fn retry_slskd_deletes(&mut self) -> Result<(), RunError> {
        for state in [State::Staged, State::Approved, State::Imported] {
            for id in self.store.ids(state)? {
                self.remove_downloads(id)?;
            }
        }
        Ok(())
    }

    fn log_once(&mut self, line: String) {
        if !self.logged.contains(&line) {
            (self.log)(&line);
            self.logged.insert(line);
        }
    }

    fn settle(&mut self, id: i64, answer: Answer<Job>) -> Option<Job> {
        settle(self.log, id, answer)
    }

    fn log_job(&mut self, job: &Job, what: &str) {
        log_job(self.log, job, what);
    }
}

/// The job after one of the runner's or the stager's own changes, or `None` when the store
/// refused it: the owner cancelled or retried the job meanwhile, which the log says.
pub(crate) fn settle(log: &mut dyn FnMut(&str), id: i64, answer: Answer<Job>) -> Option<Job> {
    match answer {
        Ok(job) => Some(job),
        Err(refusal) => {
            log(&format!(
                "job {id}: left as it is, it changed meanwhile: {refusal:?}"
            ));
            None
        }
    }
}

/// Logs `what` about `job`, with its album: `job 42 (Artist - Album): staged in job-42`.
pub(crate) fn log_job(log: &mut dyn FnMut(&str), job: &Job, what: &str) {
    log(&format!(
        "job {} ({} - {}): {what}",
        job.id, job.release.artist, job.release.title
    ));
}

/// The store, for the commands: open only when the config has the downloads tables.
///
/// # Errors
///
/// When the downloads are off, or the database can't be opened.
pub fn store(config: &Config) -> Result<Downloads, RunError> {
    if config.downloads.is_none() {
        return Err(RunError::Off(config.path.clone()));
    }
    Ok(Downloads::open(&config.data_dir)?)
}

/// A job in one line, as the commands print a job they changed: `job 42: Made-Up Artist -
/// Made-Up Album (1999), queued, flac`.
#[must_use]
pub fn describe(job: &Job) -> String {
    format!(
        "job {}: {}, {}, {}",
        job.id,
        album(job),
        state(job),
        job.format_policy.name()
    )
}

/// A job as a row of `downloads list`: its id, state, policy, album and reason.
#[must_use]
pub fn row(job: &Job) -> String {
    let mut row = format!(
        "{}  {}  {}  {}",
        job.id,
        state(job),
        job.format_policy.name(),
        album(job)
    );
    if let Some(reason) = &job.reason {
        row.push_str("  ");
        row.push_str(reason);
    }
    row
}

fn album(job: &Job) -> String {
    let release = &job.release;
    match release.year {
        Some(year) => format!("{} - {} ({year})", release.artist, release.title),
        None => format!("{} - {}", release.artist, release.title),
    }
}

/// The state's name, with the stage of a failed job: `failed (stage)`.
fn state(job: &Job) -> String {
    match job.state.failed_stage() {
        Some(stage) => format!("{} ({})", job.state.name(), stage.name()),
        None => job.state.name().to_string(),
    }
}

/// The launch agent's download loop, on its own thread beside the sync: starts the runner
/// and runs a round every 5 s, waiting a minute after a round that failed or a start that
/// couldn't take the lock. Never returns.
pub fn serve(
    config: &Config,
    client: &Client,
    clock: &dyn Clock,
    free_space: &FreeSpace,
    log: &mut dyn FnMut(&str),
) -> ! {
    loop {
        let error = match Runner::start(config, client, clock, free_space, log) {
            Ok(mut runner) => loop {
                match runner.tick() {
                    Ok(()) => clock.sleep(POLL),
                    Err(error) => {
                        (runner.log)(&format!("downloads: error: {error}"));
                        clock.sleep(SERVE_RETRY);
                    }
                }
            },
            Err(error) => error,
        };
        log(&format!("downloads: error: {error}"));
        clock.sleep(SERVE_RETRY);
    }
}

/// Where slskd put a file of job `id` under `downloads_dir`, if it is there with its size:
/// the job's folder, or, when slskd didn't honor the destination, a folder named for the
/// peer's. The path and its folder, canonical.
pub(crate) fn located(
    downloads_dir: &Path,
    id: i64,
    file: &CandidateFile,
) -> Option<(String, String)> {
    let parts: Vec<&str> = file.remote.split(['\\', '/']).collect();
    let name = *parts.last()?;
    let mut folders = vec![job_folder(id)];
    if parts.len() > 1 {
        folders.push(parts[parts.len() - 2].to_string());
    }
    folders.into_iter().find_map(|folder| {
        let path = under(downloads_dir, &Path::new(&folder).join(name)).ok()?;
        let metadata = std::fs::symlink_metadata(&path).ok()?;
        (metadata.is_file() && metadata.len() == file.size).then(|| {
            let folder = path.parent().map(|p| p.display().to_string());
            (path.display().to_string(), folder.unwrap_or_default())
        })
    })
}

/// Whether slskd failed `transfer` because its peer is offline or can't be reached.
fn offline(transfer: &Transfer) -> bool {
    transfer.exception.as_deref().is_some_and(|exception| {
        let exception = exception.to_lowercase();
        OFFLINE_WORDS.iter().any(|words| exception.contains(words))
    })
}

/// The wait before the attempt after attempt `attempt`, or `None` after the last.
fn next_attempt(attempt: u32) -> Option<Duration> {
    if attempt >= MAX_ATTEMPTS {
        None
    } else if attempt <= DAILY_RETRIES {
        Some(DAILY)
    } else {
        Some(WEEKLY)
    }
}

/// A duration in whole seconds, as the store's times are.
fn secs(duration: Duration) -> i64 {
    duration.as_secs().cast_signed()
}

/// A peer's answer as ranking reads it: its locked files with the rest.
fn peer(response: slskd::Response) -> Peer {
    let files = response
        .files
        .into_iter()
        .chain(response.locked_files)
        .map(|file| rank::File {
            path: file.filename,
            size: file.size,
            length: file.length,
            bitrate: file.bit_rate,
            bit_depth: file.bit_depth,
            sample_rate: file.sample_rate,
            variable_bitrate: file.variable_bit_rate,
            locked: file.locked,
        })
        .collect();
    Peer {
        username: response.username,
        free_slot: response.has_free_upload_slot,
        queue_length: response.queue_length,
        upload_speed: response.upload_speed,
        files,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{MAX_ATTEMPTS, next_attempt};

    #[test]
    fn retries_daily_for_7_attempts_then_weekly_for_4_more() {
        let hours = |attempt| next_attempt(attempt).map(|d: Duration| d.as_secs() / 3600);
        let waits: Vec<_> = (1..=MAX_ATTEMPTS).map(hours).collect();
        assert_eq!(
            waits,
            [
                Some(24),
                Some(24),
                Some(24),
                Some(24),
                Some(24),
                Some(24),
                Some(24),
                Some(168),
                Some(168),
                Some(168),
                Some(168),
                None
            ]
        );
    }
}
