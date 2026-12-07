//! The downloads store: jobs through their states, revisions and the epoch, paging, leases
//! and claims, the ledger, cleanup and the purge.

#[path = "support/dir.rs"]
mod dir;

use std::collections::HashMap;

use catalog::community::LockError;
use catalog::download::{
    Candidate, CandidateFile, Downloads, Event, File, Format, Handoff, Hold, NewJob, Policy,
    Progress, Refusal, Release, Search, Source, Stage, State, Tagging, TaggingStatus, Track,
    Upgrade,
};
use dir::data_dir;

const HOUR: i64 = 60 * 60;
const LEASE: i64 = catalog::download::LEASE.as_secs().cast_signed();
const REVIEW: i64 = catalog::download::REVIEW_CLAIM.as_secs().cast_signed();
const KEPT: i64 = catalog::download::TERMINAL_KEPT.as_secs().cast_signed();

fn new_job(release_id: i64) -> NewJob {
    NewJob {
        release: Release {
            release_id,
            artist: "Made-Up Artist".to_string(),
            title: "Made-Up Album".to_string(),
            year: Some(1999),
        },
        tracklists: vec![vec![
            Track {
                position: "1".to_string(),
                title: "First Song".to_string(),
                seconds: Some(245),
            },
            Track {
                position: "2".to_string(),
                title: "Second Song".to_string(),
                seconds: None,
            },
        ]],
        format_policy: Policy::Flac,
        source: Source::Manual,
        upgrade: None,
    }
}

fn candidate(peer: &str) -> Candidate {
    Candidate {
        peer: peer.to_string(),
        format: Format::Flac,
        bit_depth: Some(16),
        sample_rate: Some(44100),
        bitrate: None,
        variable_bitrate: None,
        tracklist: 0,
        files: vec![
            CandidateFile {
                remote: format!("{peer}\\Album\\01 First Song.flac"),
                name: "01 First Song.flac".to_string(),
                size: 100,
                position: Some("1".to_string()),
            },
            CandidateFile {
                remote: format!("{peer}\\Album\\02 Second Song.flac"),
                name: "02 Second Song.flac".to_string(),
                size: 200,
                position: Some("2".to_string()),
            },
        ],
    }
}

/// Creates a job and returns its id.
fn create(db: &mut Downloads, release_id: i64, now: i64) -> i64 {
    db.create(&new_job(release_id), now).unwrap().unwrap().id
}

/// Takes a new job to `staged`.
fn staged(db: &mut Downloads, release_id: i64, now: i64) -> i64 {
    let id = create(db, release_id, now);
    db.transition(id, Event::Search, now).unwrap().unwrap();
    db.found(id, &[candidate("peer")], now).unwrap().unwrap();
    db.transition(id, Event::Download, now).unwrap().unwrap();
    db.transition(id, Event::Downloaded, now).unwrap().unwrap();
    let files = [File {
        name: "01 First Song.flac".to_string(),
        size: 100,
        position: Some("1".to_string()),
    }];
    db.staged(id, &format!("job-{id}"), &files, now)
        .unwrap()
        .unwrap();
    id
}

fn clean() -> Handoff {
    Handoff::Tagging(Tagging {
        status: TaggingStatus::Clean,
        reasons: Vec::new(),
    })
}

#[test]
fn a_new_job_is_queued_at_the_next_revision_with_its_snapshot() {
    let mut db = Downloads::open(&data_dir("download", "create")).unwrap();
    let job = db.create(&new_job(4242), 1000).unwrap().unwrap();
    assert_eq!(job.state, State::Queued);
    assert_eq!(job.revision, 1);
    assert_eq!(job.attempt, 1);
    assert_eq!(job.release.release_id, 4242);
    assert_eq!(job.release.year, Some(1999));
    assert_eq!((job.created_at, job.updated_at), (1000, 1000));
    assert!(job.files.is_empty() && job.candidate.is_none());
    assert_eq!(job.tagging.status, TaggingStatus::None);
    assert_eq!(db.tracklists(job.id).unwrap(), new_job(4242).tracklists);
    let second = db.create(&new_job(7), 1001).unwrap().unwrap();
    assert_eq!(second.revision, 2);
}

#[test]
fn a_second_active_job_for_a_release_is_refused_until_the_first_is_terminal() {
    let mut db = Downloads::open(&data_dir("download", "active")).unwrap();
    let id = create(&mut db, 4242, 0);
    assert_eq!(
        db.create(&new_job(4242), 1).unwrap().err(),
        Some(Refusal::AlreadyActive(id))
    );
    db.transition(id, Event::Cancel, 2).unwrap().unwrap();
    let again = create(&mut db, 4242, 3);
    assert_ne!(again, id);
}

#[test]
fn the_active_jobs_of_releases_are_read_without_writing() {
    let dir = data_dir("download", "active-states");
    // No file is no jobs, and the read makes none.
    assert_eq!(Downloads::active(&dir, &[1]).unwrap(), HashMap::new());
    assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
    let mut db = Downloads::open(&dir).unwrap();
    create(&mut db, 1, 0);
    let failed = create(&mut db, 2, 0);
    db.transition(failed, Event::Search, 1).unwrap().unwrap();
    db.fail(failed, Stage::Search, "made-up failure", 1)
        .unwrap()
        .unwrap();
    let cancelled = create(&mut db, 3, 0);
    db.transition(cancelled, Event::Cancel, 1).unwrap().unwrap();
    // A failed job isn't terminal; a cancelled one is, and a release without a job has none.
    assert_eq!(
        Downloads::active(&dir, &[1, 2, 3, 4]).unwrap(),
        HashMap::from([(1, State::Queued), (2, State::Failed(Stage::Search))])
    );
}

#[test]
fn an_upgrade_keeps_its_old_paths() {
    let mut db = Downloads::open(&data_dir("download", "upgrade")).unwrap();
    let mut job = new_job(1);
    job.source = Source::Upgrade;
    job.upgrade = Some(Upgrade {
        current_quality: "MP3 320".to_string(),
        old_paths: vec![
            "library/A/B/01.mp3".to_string(),
            "library/A/B/02.mp3".to_string(),
        ],
    });
    let stored = db.create(&job, 0).unwrap().unwrap();
    assert_eq!(stored.upgrade, job.upgrade);
    assert_eq!(stored.source, Source::Upgrade);
}

#[test]
fn a_job_goes_from_queued_to_imported_and_every_change_takes_a_revision() {
    let mut db = Downloads::open(&data_dir("download", "path")).unwrap();
    let id = create(&mut db, 4242, 0);
    let searching = db.transition(id, Event::Search, 10).unwrap().unwrap();
    assert_eq!((searching.state, searching.revision), (State::Searching, 2));
    let found = db
        .found(id, &[candidate("first"), candidate("second")], 20)
        .unwrap()
        .unwrap();
    assert_eq!(found.state, State::CandidateFound);
    let chosen = found.candidate.unwrap();
    assert_eq!(
        (chosen.peer.as_str(), chosen.file_count, chosen.bytes),
        ("first", 2, 300)
    );
    assert_eq!(found.files[1].name, "02 Second Song.flac");
    assert_eq!(found.files[1].position.as_deref(), Some("2"));
    assert_eq!(db.candidates(id).unwrap().len(), 2);

    db.transition(id, Event::Download, 30).unwrap().unwrap();
    let progress = Progress {
        files_done: 1,
        files_total: 2,
        bytes_done: 100,
        bytes_total: 300,
    };
    let downloading = db.progress(id, progress, 40).unwrap().unwrap();
    assert_eq!(downloading.progress, Some(progress));
    assert_eq!(downloading.revision, 5);
    db.transition(id, Event::Downloaded, 50).unwrap().unwrap();
    let files = [File {
        name: "CD1/01 First Song.flac".to_string(),
        size: 100,
        position: Some("1".to_string()),
    }];
    let staged = db.staged(id, "job-1", &files, 60).unwrap().unwrap();
    assert_eq!(staged.state, State::Staged);
    assert_eq!(staged.staged_path.as_deref(), Some("job-1"));
    assert_eq!(staged.files, files);
    assert_eq!(staged.progress, None);

    let m = "Living Room";
    db.handoff(id, m, &Handoff::Lease, 70).unwrap().unwrap();
    db.handoff(id, m, &clean(), 71).unwrap().unwrap();
    db.handoff(id, m, &Handoff::Claim { take_over: false }, 72)
        .unwrap()
        .unwrap();
    db.handoff(id, m, &Handoff::Approved, 73).unwrap().unwrap();
    let imported = db.handoff(id, m, &Handoff::Imported, 74).unwrap().unwrap();
    assert_eq!(imported.state, State::Imported);
    assert_eq!(imported.updated_at, 74);
    assert_eq!(db.events(id).unwrap().len(), 8);
}

#[test]
fn the_copy_s_progress_is_kept_while_downloaded_and_cleared_when_staged() {
    let mut db = Downloads::open(&data_dir("download", "copy-progress")).unwrap();
    let id = create(&mut db, 1, 0);
    db.transition(id, Event::Search, 1).unwrap().unwrap();
    db.found(id, &[candidate("first")], 2).unwrap().unwrap();
    db.transition(id, Event::Download, 3).unwrap().unwrap();
    let downloaded = db.transition(id, Event::Downloaded, 4).unwrap().unwrap();
    assert_eq!(downloaded.progress, None);
    let copied = Progress {
        files_done: 1,
        files_total: 2,
        bytes_done: 100,
        bytes_total: 300,
    };
    let copying = db.progress(id, copied, 5).unwrap().unwrap();
    assert_eq!(copying.progress, Some(copied));
    assert_eq!(copying.revision, downloaded.revision + 1);
    let staged = db.staged(id, "job-1", &[], 6).unwrap().unwrap();
    assert_eq!(staged.progress, None);
    assert_eq!(
        db.progress(id, copied, 7).unwrap().err(),
        Some(Refusal::Illegal(State::Staged))
    );
}

#[test]
fn an_illegal_transition_is_refused_with_the_state_and_changes_nothing() {
    let mut db = Downloads::open(&data_dir("download", "illegal")).unwrap();
    let id = create(&mut db, 1, 0);
    assert_eq!(
        db.transition(id, Event::Downloaded, 1).unwrap().err(),
        Some(Refusal::Illegal(State::Queued))
    );
    assert_eq!(db.job(id, 1).unwrap().unwrap().revision, 1);
    assert_eq!(
        db.transition(99, Event::Search, 1).unwrap().err(),
        Some(Refusal::NoSuchJob)
    );
}

#[test]
fn not_found_records_the_reason_and_the_next_attempt_and_requeueing_counts_one() {
    let mut db = Downloads::open(&data_dir("download", "not-found")).unwrap();
    let id = create(&mut db, 1, 0);
    db.transition(id, Event::Search, 1).unwrap().unwrap();
    let job = db
        .not_found(id, "FLAC, 9 of 12 tracks", Some(6 * HOUR), 2)
        .unwrap()
        .unwrap();
    assert_eq!(job.state, State::NotFound);
    assert_eq!(job.reason.as_deref(), Some("FLAC, 9 of 12 tracks"));
    assert_eq!(job.next_attempt_at, Some(6 * HOUR));
    let job = db
        .transition(id, Event::Requeue, 6 * HOUR)
        .unwrap()
        .unwrap();
    assert_eq!(
        (job.state, job.attempt, job.next_attempt_at),
        (State::Queued, 2, None)
    );
    // The miss stays through the next search, until that attempt ends.
    assert_eq!(job.reason.as_deref(), Some("FLAC, 9 of 12 tracks"));
    let job = db.transition(id, Event::Search, 6 * HOUR).unwrap().unwrap();
    assert_eq!(job.reason.as_deref(), Some("FLAC, 9 of 12 tracks"));
    let job = db
        .not_found(id, "only MP3 found", Some(30 * HOUR), 6 * HOUR + 1)
        .unwrap()
        .unwrap();
    assert_eq!(job.reason.as_deref(), Some("only MP3 found"));
    let job = db.retry(id, None, 6 * HOUR + 2).unwrap().unwrap();
    assert_eq!(
        (job.state, job.attempt, job.reason.as_deref()),
        (State::Queued, 3, Some("only MP3 found"))
    );
}

#[test]
fn a_search_records_what_its_query_collected_until_it_ends() {
    let mut db = Downloads::open(&data_dir("download", "search")).unwrap();
    let id = create(&mut db, 1, 0);
    let search = Search {
        query: "made up artist made up album".to_string(),
        number: 1,
        count: 2,
        peers: 3,
        files: 41,
        started_at: 1,
    };
    assert_eq!(
        db.search(id, &search, 1).unwrap().err(),
        Some(Refusal::Illegal(State::Queued))
    );
    let searching = db.transition(id, Event::Search, 1).unwrap().unwrap();
    assert_eq!(searching.search, None);
    let job = db.search(id, &search, 2).unwrap().unwrap();
    assert_eq!(job.search.as_ref(), Some(&search));
    assert!(job.revision > searching.revision);
    // The same counts again take no revision.
    assert_eq!(
        db.search(id, &search, 3).unwrap().unwrap().revision,
        job.revision
    );
    let job = db
        .not_found(id, "only MP3 found", None, 4)
        .unwrap()
        .unwrap();
    assert_eq!(job.search, None);
}

#[test]
fn falling_to_the_next_candidate_until_none_is_left() {
    let mut db = Downloads::open(&data_dir("download", "next")).unwrap();
    let id = create(&mut db, 1, 0);
    db.transition(id, Event::Search, 1).unwrap().unwrap();
    db.found(id, &[candidate("first"), candidate("second")], 2)
        .unwrap()
        .unwrap();
    db.transition(id, Event::Download, 3).unwrap().unwrap();
    let next = db.next_candidate(id, 4).unwrap().unwrap().unwrap();
    assert_eq!(next.state, State::CandidateFound);
    assert_eq!(next.candidate.unwrap().peer, "second");
    assert_eq!(db.next_candidate(id, 5).unwrap().unwrap(), None);
    let job = db.transition(id, Event::Requeue, 6).unwrap().unwrap();
    assert_eq!((job.state, job.attempt), (State::Queued, 2));
    assert!(job.candidate.is_none() && job.files.is_empty());
    assert_eq!(db.candidates(id).unwrap(), Vec::new());
}

#[test]
fn an_upgrade_takes_a_lossless_policy_only() {
    let mut db = Downloads::open(&data_dir("download", "upgrade-policy")).unwrap();
    let mut job = new_job(1);
    job.source = Source::Upgrade;
    job.format_policy = Policy::Mp3320;
    job.upgrade = Some(Upgrade {
        current_quality: "MP3 320".to_string(),
        old_paths: vec!["library/A/T/01 S.mp3".to_string()],
    });
    assert_eq!(
        db.create(&job, 0).unwrap().err(),
        Some(Refusal::LossyUpgrade(Policy::Mp3320))
    );
    job.format_policy = Policy::Lossless;
    let id = db.create(&job, 0).unwrap().unwrap().id;
    db.transition(id, Event::Search, 1).unwrap().unwrap();
    db.fail(id, Stage::Search, "slskd answered 500", 2)
        .unwrap()
        .unwrap();
    assert_eq!(
        db.retry(id, Some(Policy::Any), 3).unwrap().err(),
        Some(Refusal::LossyUpgrade(Policy::Any))
    );
    let job = db.retry(id, Some(Policy::Flac), 3).unwrap().unwrap();
    assert_eq!(
        (job.state, job.format_policy),
        (State::Queued, Policy::Flac)
    );
}

#[test]
fn retry_returns_each_failed_stage_to_its_state() {
    let mut db = Downloads::open(&data_dir("download", "retry")).unwrap();
    // A search failure goes back to the queue with a new attempt and another policy.
    let id = create(&mut db, 1, 0);
    db.transition(id, Event::Search, 1).unwrap().unwrap();
    db.fail(id, Stage::Search, "slskd answered 500", 2)
        .unwrap()
        .unwrap();
    let job = db.retry(id, Some(Policy::Lossless), 3).unwrap().unwrap();
    assert_eq!(
        (job.state, job.attempt, job.format_policy, job.reason),
        (State::Queued, 2, Policy::Lossless, None)
    );

    // A stage failure goes back to downloaded, and refuses a new policy.
    let id = create(&mut db, 2, 0);
    db.transition(id, Event::Search, 1).unwrap().unwrap();
    db.found(id, &[candidate("p")], 1).unwrap().unwrap();
    db.transition(id, Event::Download, 1).unwrap().unwrap();
    db.transition(id, Event::Downloaded, 1).unwrap().unwrap();
    db.fail(id, Stage::Stage, "staging isn't mounted", 2)
        .unwrap()
        .unwrap();
    assert_eq!(
        db.retry(id, Some(Policy::Any), 3).unwrap().err(),
        Some(Refusal::Illegal(State::Failed(Stage::Stage)))
    );
    let job = db.retry(id, None, 3).unwrap().unwrap();
    assert_eq!((job.state, job.attempt), (State::Downloaded, 1));

    // A tag failure goes back to staged with tagging none.
    let id = staged(&mut db, 3, 0);
    let m = "Den";
    db.handoff(id, m, &Handoff::Lease, 1).unwrap().unwrap();
    db.handoff(
        id,
        m,
        &Handoff::Failed {
            stage: Stage::Tag,
            reason: "unreadable".to_string(),
        },
        2,
    )
    .unwrap()
    .unwrap();
    let job = db.retry(id, None, 3).unwrap().unwrap();
    assert_eq!(
        (job.state, job.tagging.status),
        (State::Staged, TaggingStatus::None)
    );

    // A queued job has nothing to retry.
    let id = create(&mut db, 4, 0);
    assert_eq!(
        db.retry(id, None, 1).unwrap().err(),
        Some(Refusal::Illegal(State::Queued))
    );
}

#[test]
fn reopening_keeps_the_jobs_the_revision_and_the_epoch() {
    let dir = data_dir("download", "reopen");
    let (epoch, id) = {
        let mut db = Downloads::open(&dir).unwrap();
        let id = create(&mut db, 1, 0);
        db.transition(id, Event::Search, 1).unwrap().unwrap();
        (db.epoch().to_string(), id)
    };
    let mut db = Downloads::open(&dir).unwrap();
    assert_eq!(db.epoch(), epoch);
    assert_eq!(epoch.len(), 16);
    assert_eq!(db.job(id, 2).unwrap().unwrap().state, State::Searching);
    assert_eq!(create(&mut db, 2, 2), id + 1);
    assert_eq!(db.job(id + 1, 2).unwrap().unwrap().revision, 3);
}

#[test]
fn a_file_of_another_shape_starts_again_with_a_new_epoch() {
    let dir = data_dir("download", "other-shape");
    let epoch = Downloads::open(&dir).unwrap().epoch().to_string();
    let connection = rusqlite::Connection::open(dir.join("downloads.sqlite")).unwrap();
    connection
        .execute_batch("CREATE TABLE old (x INTEGER)")
        .unwrap();
    drop(connection);
    let db = Downloads::open(&dir).unwrap();
    assert_ne!(db.epoch(), epoch);
}

#[test]
fn list_pages_after_a_revision_in_ascending_order() {
    let mut db = Downloads::open(&data_dir("download", "list")).unwrap();
    let epoch = db.epoch().to_string();
    for release in 1..=205 {
        create(&mut db, release, 0);
    }
    let first = db.list(None, 0, 1).unwrap();
    assert_eq!(
        (first.jobs.len(), first.more, first.reset),
        (200, true, false)
    );
    assert_eq!(first.revision, 205);
    assert_eq!(first.epoch, epoch);
    let last = first.jobs.last().unwrap().revision;
    let second = db.list(Some(&epoch), last, 1).unwrap();
    assert_eq!((second.jobs.len(), second.more), (5, false));
    // A job that changes comes again, once, with its higher revision.
    db.transition(1, Event::Search, 2).unwrap().unwrap();
    let third = db.list(Some(&epoch), 205, 3).unwrap();
    assert_eq!(third.jobs.len(), 1);
    assert_eq!((third.jobs[0].id, third.jobs[0].revision), (1, 206));
    assert_eq!(db.list(Some(&epoch), 206, 3).unwrap().jobs, Vec::new());
}

#[test]
fn list_resets_for_another_epoch_or_a_revision_past_the_store() {
    let mut db = Downloads::open(&data_dir("download", "reset")).unwrap();
    create(&mut db, 1, 0);
    create(&mut db, 2, 0);
    let epoch = db.epoch().to_string();
    let other = db.list(Some("0000000000000000"), 2, 1).unwrap();
    assert!(other.reset);
    assert_eq!(other.jobs.len(), 2);
    let ahead = db.list(Some(&epoch), 9, 1).unwrap();
    assert!(ahead.reset);
    assert_eq!(ahead.jobs.len(), 2);
    assert!(!db.list(Some(&epoch), 2, 1).unwrap().reset);
}

#[test]
fn the_purge_drops_old_terminal_jobs_and_resets_clients_once() {
    let mut db = Downloads::open(&data_dir("download", "purge")).unwrap();
    let old = create(&mut db, 1, 0);
    db.transition(old, Event::Cancel, 0).unwrap().unwrap();
    let kept = create(&mut db, 2, 0);
    let epoch = db.epoch().to_string();
    let after = db.list(Some(&epoch), 0, 0).unwrap().revision;

    assert_eq!(db.purge(KEPT - 1).unwrap(), 0);
    assert_eq!(db.purge(KEPT).unwrap(), 1);
    assert_eq!(db.job(old, KEPT).unwrap(), None);

    // The client holding the purged row starts again, and paging through ends past the
    // purge, so the next poll doesn't reset again.
    let reset = db.list(Some(&epoch), after, KEPT).unwrap();
    assert!(reset.reset);
    assert_eq!(reset.jobs.iter().map(|j| j.id).collect::<Vec<_>>(), [kept]);
    let after = reset.jobs.last().unwrap().revision;
    let next = db.list(Some(&epoch), after, KEPT).unwrap();
    assert!(!next.reset);
    assert_eq!(next.jobs, Vec::new());
}

/// Pages the way the player does: `after` is the last job's revision, nothing else.
fn page_through(db: &Downloads, epoch: &str, mut after: i64) -> (usize, usize) {
    let (mut resets, mut jobs) = (0, 0);
    for _ in 0..10 {
        let page = db.list(Some(epoch), after, KEPT).unwrap();
        resets += usize::from(page.reset);
        jobs += page.jobs.len();
        if let Some(last) = page.jobs.last() {
            after = last.revision;
        } else if page.reset {
            after = 0;
        }
        if !page.more {
            return (resets, jobs);
        }
    }
    panic!("paging never ended");
}

#[test]
fn a_reset_after_a_purge_pages_through_more_than_one_page_once() {
    let mut db = Downloads::open(&data_dir("download", "purge-pages")).unwrap();
    let old = create(&mut db, 1, 0);
    db.transition(old, Event::Cancel, 0).unwrap().unwrap();
    for release in 2..=251 {
        create(&mut db, release, KEPT);
    }
    let epoch = db.epoch().to_string();
    assert_eq!(db.purge(KEPT).unwrap(), 1);
    assert_eq!(page_through(&db, &epoch, 1), (1, 250));
    let last = db.list(Some(&epoch), 0, KEPT).unwrap().revision;
    assert_eq!(page_through(&db, &epoch, last), (0, 0));
}

#[test]
fn a_reset_after_every_job_was_purged_happens_once() {
    let mut db = Downloads::open(&data_dir("download", "purge-all")).unwrap();
    for release in 1..=3 {
        let id = create(&mut db, release, 0);
        db.transition(id, Event::Cancel, 0).unwrap().unwrap();
    }
    let epoch = db.epoch().to_string();
    let held = db.list(Some(&epoch), 0, 0).unwrap().revision;
    assert_eq!(db.purge(KEPT).unwrap(), 3);
    assert_eq!(page_through(&db, &epoch, held), (1, 0));
    assert_eq!(page_through(&db, &epoch, 0), (0, 0));
    // A client that takes the reply's revision as its cursor doesn't reset again either.
    let revision = db.list(Some(&epoch), 0, KEPT).unwrap().revision;
    assert!(!db.list(Some(&epoch), revision, KEPT).unwrap().reset);
}

#[test]
fn the_purge_waits_for_cleanup() {
    let mut db = Downloads::open(&data_dir("download", "purge-cleanup")).unwrap();
    let id = staged(&mut db, 1, 0);
    db.handoff(id, "Den", &Handoff::Claim { take_over: false }, 0)
        .unwrap()
        .unwrap();
    let rejected = db
        .handoff(id, "Den", &Handoff::Rejected, 0)
        .unwrap()
        .unwrap();
    assert!(rejected.cleanup_pending);
    assert_eq!(db.cleanup_pending().unwrap(), [id]);
    assert_eq!(db.purge(KEPT).unwrap(), 0);
    let done = db.cleanup_done(id, KEPT).unwrap().unwrap();
    assert!(!done.cleanup_pending);
    assert_eq!(db.cleanup_pending().unwrap(), Vec::new());
    assert_eq!(db.purge(KEPT).unwrap(), 1);
}

#[test]
fn cancelling_a_job_that_may_have_files_marks_cleanup() {
    let mut db = Downloads::open(&data_dir("download", "cancel")).unwrap();
    let queued = create(&mut db, 1, 0);
    let job = db.transition(queued, Event::Cancel, 1).unwrap().unwrap();
    assert_eq!((job.state, job.cleanup_pending), (State::Cancelled, false));
    // Cancelling again answers the job unchanged.
    let again = db.transition(queued, Event::Cancel, 2).unwrap().unwrap();
    assert_eq!(again, job);

    let downloading = create(&mut db, 2, 0);
    db.transition(downloading, Event::Search, 1)
        .unwrap()
        .unwrap();
    db.found(downloading, &[candidate("p")], 1)
        .unwrap()
        .unwrap();
    db.transition(downloading, Event::Download, 1)
        .unwrap()
        .unwrap();
    let job = db
        .transition(downloading, Event::Cancel, 2)
        .unwrap()
        .unwrap();
    assert!(job.cleanup_pending);
}

#[test]
fn the_ledger_holds_each_path_once_until_removed() {
    let mut db = Downloads::open(&data_dir("download", "ledger")).unwrap();
    let id = create(&mut db, 1, 0);
    db.ledger_add(id, "/downloads/job-1/a.flac").unwrap();
    db.ledger_add(id, "/downloads/job-1/b.flac").unwrap();
    db.ledger_add(id, "/downloads/job-1/a.flac").unwrap();
    assert_eq!(
        db.ledger(id).unwrap(),
        ["/downloads/job-1/a.flac", "/downloads/job-1/b.flac"]
    );
    db.ledger_remove(id, "/downloads/job-1/a.flac").unwrap();
    assert_eq!(db.ledger(id).unwrap(), ["/downloads/job-1/b.flac"]);
}

#[test]
fn a_lease_is_one_machine_s_until_it_expires() {
    let mut db = Downloads::open(&data_dir("download", "lease")).unwrap();
    let id = staged(&mut db, 1, 0);
    let job = db.handoff(id, "A", &Handoff::Lease, 100).unwrap().unwrap();
    assert_eq!(
        job.lease,
        Some(Hold {
            machine: "A".to_string(),
            expires_at: 100 + LEASE
        })
    );
    assert_eq!(
        db.handoff(id, "B", &Handoff::Lease, 101).unwrap().err(),
        Some(Refusal::Claimed(Hold {
            machine: "A".to_string(),
            expires_at: 100 + LEASE
        }))
    );
    assert_eq!(
        db.handoff(id, "B", &clean(), 101).unwrap().err(),
        Some(Refusal::Claimed(Hold {
            machine: "A".to_string(),
            expires_at: 100 + LEASE
        }))
    );
    // Expired, it reads as none and anyone may take it.
    let expired = 100 + LEASE;
    assert_eq!(db.job(id, expired).unwrap().unwrap().lease, None);
    assert_eq!(
        db.handoff(id, "B", &clean(), expired).unwrap().err(),
        Some(Refusal::NotClaimed)
    );
    let job = db
        .handoff(id, "B", &Handoff::Lease, expired)
        .unwrap()
        .unwrap();
    assert_eq!(job.lease.unwrap().machine, "B");
    let job = db.handoff(id, "B", &clean(), expired).unwrap().unwrap();
    assert_eq!(job.tagging.status, TaggingStatus::Clean);
    // Releasing someone else's lease, or none, changes nothing.
    let before = db
        .handoff(id, "A", &Handoff::ReleaseLease, expired)
        .unwrap()
        .unwrap();
    assert_eq!(before.lease.unwrap().machine, "B");
    let released = db
        .handoff(id, "B", &Handoff::ReleaseLease, expired)
        .unwrap()
        .unwrap();
    assert_eq!(released.lease, None);
}

#[test]
fn approving_needs_a_clean_tagging_and_the_claim() {
    let mut db = Downloads::open(&data_dir("download", "approve")).unwrap();
    let id = staged(&mut db, 1, 0);
    assert_eq!(
        db.handoff(id, "A", &Handoff::Approved, 1).unwrap().err(),
        Some(Refusal::Illegal(State::Staged))
    );
    db.handoff(id, "A", &Handoff::Lease, 1).unwrap().unwrap();
    db.handoff(id, "A", &clean(), 1).unwrap().unwrap();
    assert_eq!(
        db.handoff(id, "A", &Handoff::Approved, 1).unwrap().err(),
        Some(Refusal::NotClaimed)
    );
    db.handoff(id, "A", &Handoff::Claim { take_over: false }, 2)
        .unwrap()
        .unwrap();
    assert_eq!(
        db.handoff(id, "B", &Handoff::Claim { take_over: false }, 3)
            .unwrap()
            .err(),
        Some(Refusal::Claimed(Hold {
            machine: "A".to_string(),
            expires_at: 2 + REVIEW
        }))
    );
    // take_over is only for an import another Mac left.
    assert!(matches!(
        db.handoff(id, "B", &Handoff::Claim { take_over: true }, 3)
            .unwrap()
            .err(),
        Some(Refusal::Claimed(_))
    ));
    assert!(matches!(
        db.handoff(id, "B", &Handoff::Approved, 3).unwrap().err(),
        Some(Refusal::Claimed(_))
    ));
    let approved = db.handoff(id, "A", &Handoff::Approved, 4).unwrap().unwrap();
    assert_eq!(approved.state, State::Approved);
    // A repeat is answered with the job unchanged.
    let again = db.handoff(id, "A", &Handoff::Approved, 5).unwrap().unwrap();
    assert_eq!(again, approved);
    // Another Mac resumes the import on the owner's word.
    db.handoff(id, "A", &Handoff::Importing, 6)
        .unwrap()
        .unwrap();
    let taken = db
        .handoff(id, "B", &Handoff::Claim { take_over: true }, 7)
        .unwrap()
        .unwrap();
    assert_eq!(taken.review.unwrap().machine, "B");
    assert_eq!(
        db.handoff(id, "A", &Handoff::Imported, 8).unwrap().err(),
        Some(Refusal::Claimed(Hold {
            machine: "B".to_string(),
            expires_at: 7 + REVIEW
        }))
    );
    let imported = db.handoff(id, "B", &Handoff::Imported, 8).unwrap().unwrap();
    assert_eq!(imported.state, State::Imported);
    let replay = db
        .handoff(id, "B", &Handoff::Imported, 9 + REVIEW)
        .unwrap()
        .unwrap();
    assert_eq!(replay, db.job(id, 9 + REVIEW).unwrap().unwrap());
    assert_eq!(replay.revision, imported.revision);
}

#[test]
fn a_tagging_report_repeated_changes_nothing() {
    let mut db = Downloads::open(&data_dir("download", "tagging-repeat")).unwrap();
    let id = staged(&mut db, 1, 0);
    db.handoff(id, "A", &Handoff::Lease, 1).unwrap().unwrap();
    let report = Handoff::Tagging(Tagging {
        status: TaggingStatus::Discrepancy,
        reasons: vec!["track 4 title differs".to_string()],
    });
    let first = db.handoff(id, "A", &report, 2).unwrap().unwrap();
    assert_eq!(first.tagging.reasons, ["track 4 title differs"]);
    let second = db.handoff(id, "A", &report, 3).unwrap().unwrap();
    assert_eq!(second, first);
}

#[test]
fn ids_lists_the_jobs_in_a_state_oldest_first() {
    let mut db = Downloads::open(&data_dir("download", "ids")).unwrap();
    let first = create(&mut db, 1, 100);
    let second = create(&mut db, 2, 100);
    let third = create(&mut db, 3, 100);
    db.transition(second, Event::Search, 110).unwrap().unwrap();
    db.fail(third, Stage::Search, "slskd's reply", 120)
        .unwrap()
        .unwrap();
    assert_eq!(db.ids(State::Queued).unwrap(), [first]);
    assert_eq!(db.ids(State::Searching).unwrap(), [second]);
    assert_eq!(db.ids(State::Failed(Stage::Search)).unwrap(), [third]);
    assert_eq!(db.ids(State::Failed(Stage::Download)).unwrap(), []);
}

#[test]
fn a_second_runner_lock_is_refused_until_the_first_drops() {
    let dir = data_dir("download", "runner-lock");
    let lock = Downloads::lock(&dir).unwrap();
    let error = Downloads::lock(&dir).unwrap_err();
    assert!(matches!(error, LockError::Busy(_)), "{error:?}");
    drop(lock);
    Downloads::lock(&dir).unwrap();
}

#[test]
fn chosen_is_the_candidate_being_downloaded() {
    let mut db = Downloads::open(&data_dir("download", "chosen")).unwrap();
    let id = create(&mut db, 1, 100);
    assert_eq!(db.chosen(id).unwrap(), None);
    db.transition(id, Event::Search, 100).unwrap().unwrap();
    db.found(id, &[candidate("one"), candidate("two")], 100)
        .unwrap()
        .unwrap();
    assert_eq!(db.chosen(id).unwrap(), Some(candidate("one")));
    db.next_candidate(id, 100).unwrap().unwrap().unwrap();
    assert_eq!(db.chosen(id).unwrap(), Some(candidate("two")));
}

#[test]
fn ledgered_in_names_the_jobs_with_a_file_in_a_folder() {
    let mut db = Downloads::open(&data_dir("download", "ledgered-in")).unwrap();
    db.ledger_add(1, "/d/Album/01.flac").unwrap();
    db.ledger_add(2, "/d/Album 2/01.flac").unwrap();
    db.ledger_add(3, "/d/Album/sub/01.flac").unwrap();
    assert_eq!(db.ledgered_in("/d/Album").unwrap(), [1, 3]);
    assert_eq!(db.ledgered_in("/d/Other").unwrap(), []);
}

#[test]
fn a_dropped_peer_with_no_candidate_left_waits_to_search_again_until_retried() {
    let mut db = Downloads::open(&data_dir("download", "search-again")).unwrap();
    let id = create(&mut db, 4242, 1000);
    db.transition(id, Event::Search, 1000).unwrap().unwrap();
    db.found(id, &[candidate("peer")], 1000).unwrap().unwrap();
    db.transition(id, Event::Download, 1000).unwrap().unwrap();
    let job = db
        .search_again(id, "peer is offline", 1000 + HOUR, 1100)
        .unwrap()
        .unwrap();
    assert_eq!(job.state, State::NotFound);
    assert_eq!(job.reason.as_deref(), Some("peer is offline"));
    assert_eq!(job.next_attempt_at, Some(1000 + HOUR));
    assert_eq!((job.attempt, job.searched_again), (1, 1));
    // Back in the queue it is a new attempt, still counted, with the reason kept.
    let job = db.transition(id, Event::Requeue, 2000).unwrap().unwrap();
    assert_eq!((job.attempt, job.searched_again), (2, 1));
    assert_eq!(job.reason.as_deref(), Some("peer is offline"));
    // Only a job with a chosen peer can drop it.
    assert_eq!(
        db.search_again(id, "peer is offline", 3000, 2000).unwrap(),
        Err(Refusal::Illegal(State::Queued))
    );
    db.transition(id, Event::Search, 2000).unwrap().unwrap();
    db.found(id, &[candidate("peer")], 2000).unwrap().unwrap();
    db.transition(id, Event::Download, 2000).unwrap().unwrap();
    db.fail(id, Stage::Download, "gave up", 2000)
        .unwrap()
        .unwrap();
    let job = db.retry(id, None, 2100).unwrap().unwrap();
    assert_eq!((job.state, job.searched_again), (State::Queued, 0));
}

#[test]
fn a_staged_job_takes_another_release_and_its_tracklists() {
    let mut db = Downloads::open(&data_dir("download", "set-release")).unwrap();
    let id = staged(&mut db, 4242, 1000);
    let other = create(&mut db, 5151, 1000);
    let mut snapshot = new_job(4343);
    snapshot.release.title = "Made-Up Album (Deluxe)".to_string();
    snapshot.tracklists[0].push(Track {
        position: "3".to_string(),
        title: "Bonus".to_string(),
        seconds: None,
    });
    let before = db.job(id, 1000).unwrap().unwrap();
    let job = db
        .set_release(id, &snapshot.release, &snapshot.tracklists, 1100)
        .unwrap()
        .unwrap();
    assert_eq!(job.release, snapshot.release);
    assert_eq!(job.state, State::Staged);
    assert!(job.revision > before.revision);
    assert_eq!(job.files, before.files);
    assert_eq!(db.tracklists(id).unwrap(), snapshot.tracklists);
    // The same report again changes nothing.
    let again = db
        .set_release(id, &snapshot.release, &snapshot.tracklists, 1200)
        .unwrap()
        .unwrap();
    assert_eq!(again.revision, job.revision);
    // The old release is free to queue again, and the new one isn't.
    assert!(db.create(&new_job(4242), 1300).unwrap().is_ok());
    assert_eq!(
        db.create(&new_job(4343), 1300).unwrap(),
        Err(Refusal::AlreadyActive(id))
    );
    // Another active job's release is refused, and so is a job past tagging.
    let mine = new_job(5151);
    assert_eq!(
        db.set_release(id, &mine.release, &mine.tracklists, 1400)
            .unwrap(),
        Err(Refusal::AlreadyActive(other))
    );
    assert_eq!(
        db.set_release(other, &snapshot.release, &snapshot.tracklists, 1400)
            .unwrap(),
        Err(Refusal::Illegal(State::Queued))
    );
    db.fail(id, Stage::Tag, "no match", 1500).unwrap().unwrap();
    let back = new_job(4545);
    let job = db
        .set_release(id, &back.release, &back.tracklists, 1600)
        .unwrap()
        .unwrap();
    assert_eq!(
        (job.state, job.release.release_id),
        (State::Failed(Stage::Tag), 4545)
    );
    assert_eq!(
        db.set_release(999, &back.release, &back.tracklists, 1600)
            .unwrap(),
        Err(Refusal::NoSuchJob)
    );
}

#[test]
fn tried_peers_are_kept_once_in_the_order_first_tried_across_retries() {
    let mut db = Downloads::open(&data_dir("download", "tried")).unwrap();
    let id = create(&mut db, 1, 0);
    assert_eq!(db.tried_peers(id).unwrap(), Ok(Vec::new()));
    db.transition(id, Event::Search, 1).unwrap().unwrap();
    db.found(id, &[candidate("first"), candidate("second")], 2)
        .unwrap()
        .unwrap();
    db.add_tried_peer(id, "first").unwrap();
    db.next_candidate(id, 3).unwrap().unwrap().unwrap();
    db.add_tried_peer(id, "second").unwrap();
    db.fail(id, Stage::Download, "gave up", 4).unwrap().unwrap();
    db.retry(id, None, 5).unwrap().unwrap();
    db.add_tried_peer(id, "third").unwrap();
    db.add_tried_peer(id, "first").unwrap();
    assert_eq!(
        db.tried_peers(id).unwrap().unwrap(),
        ["first", "second", "third"]
    );
    assert_eq!(db.tried_peers(999).unwrap(), Err(Refusal::NoSuchJob));
}

#[test]
fn requeue_puts_a_staged_job_back_in_the_queue_with_its_staged_files_to_delete() {
    let mut db = Downloads::open(&data_dir("download", "requeue")).unwrap();
    let id = staged(&mut db, 1, 0);
    let job = db.requeue(id, 10).unwrap().unwrap();
    assert_eq!(
        (job.state, job.attempt, job.reason.as_deref()),
        (State::Queued, 1, None)
    );
    assert!(job.candidate.is_none() && job.files.is_empty());
    assert_eq!((job.staged_path, job.cleanup_pending), (None, true));
    assert_eq!(job.tagging.status, TaggingStatus::None);
    assert_eq!(job.format_policy, Policy::Flac);
    assert_eq!(job.release.release_id, 1);
    // The staged files stay the ledger the cleanup deletes by, until it is done.
    assert_eq!(db.staged_files(id).unwrap(), ["01 First Song.flac"]);
    assert_eq!(db.cleanup_pending().unwrap(), [id]);
    let done = db.cleanup_done(id, 11).unwrap().unwrap();
    assert!(!done.cleanup_pending);
    assert_eq!(db.staged_files(id).unwrap(), Vec::<String>::new());

    // Only a staged job can be requeued.
    assert_eq!(
        db.requeue(id, 12).unwrap().err(),
        Some(Refusal::Illegal(State::Queued))
    );
    assert_eq!(db.requeue(999, 12).unwrap().err(), Some(Refusal::NoSuchJob));
}

#[test]
fn requeue_waits_for_every_lease_and_claim_to_be_given_up() {
    let mut db = Downloads::open(&data_dir("download", "requeue-held")).unwrap();
    let id = staged(&mut db, 1, 0);
    db.handoff(id, "A", &Handoff::Lease, 1).unwrap().unwrap();
    assert_eq!(
        db.requeue(id, 2).unwrap().err(),
        Some(Refusal::Claimed(Hold {
            machine: "A".to_string(),
            expires_at: 1 + LEASE
        }))
    );
    db.handoff(id, "A", &Handoff::ReleaseLease, 3)
        .unwrap()
        .unwrap();
    db.handoff(id, "B", &Handoff::Claim { take_over: false }, 4)
        .unwrap()
        .unwrap();
    assert_eq!(
        db.requeue(id, 5).unwrap().err(),
        Some(Refusal::Claimed(Hold {
            machine: "B".to_string(),
            expires_at: 4 + REVIEW
        }))
    );
    // An expired claim holds nothing.
    let job = db.requeue(id, 4 + REVIEW).unwrap().unwrap();
    assert_eq!((job.state, job.review), (State::Queued, None));
}

#[test]
fn cancelling_a_requeued_job_keeps_its_cleanup() {
    let mut db = Downloads::open(&data_dir("download", "requeue-cancel")).unwrap();
    let id = staged(&mut db, 1, 0);
    db.requeue(id, 1).unwrap().unwrap();
    let job = db.transition(id, Event::Cancel, 2).unwrap().unwrap();
    assert_eq!((job.state, job.cleanup_pending), (State::Cancelled, true));
}

#[test]
fn a_requeued_job_s_held_cleanup_says_why_until_it_is_done() {
    let mut db = Downloads::open(&data_dir("download", "requeue-held-reason")).unwrap();
    let id = staged(&mut db, 1, 0);
    db.requeue(id, 1).unwrap().unwrap();
    let job = db
        .cleanup_held(id, "waiting to delete job-1", 2)
        .unwrap()
        .unwrap();
    assert_eq!(job.reason.as_deref(), Some("waiting to delete job-1"));
    // The same line again takes no revision.
    let again = db
        .cleanup_held(id, "waiting to delete job-1", 3)
        .unwrap()
        .unwrap();
    assert_eq!(again.revision, job.revision);
    let done = db.cleanup_done(id, 4).unwrap().unwrap();
    assert_eq!((done.state, done.reason), (State::Queued, None));

    // A rejected job keeps its own reason; the line is only for a requeued one.
    let rejected = staged(&mut db, 2, 0);
    db.handoff(rejected, "A", &Handoff::Claim { take_over: false }, 5)
        .unwrap()
        .unwrap();
    db.handoff(rejected, "A", &Handoff::Rejected, 6)
        .unwrap()
        .unwrap();
    assert_eq!(
        db.cleanup_held(rejected, "x", 7).unwrap().err(),
        Some(Refusal::Illegal(State::Rejected))
    );
}
