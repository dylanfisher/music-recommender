//! The sync loop against the stub Discogs API, with a made-up clock: nothing waits on
//! real time.

#[path = "support/clock.rs"]
mod clock;
#[path = "../../sources/tests/support/stub.rs"]
mod stub;
#[path = "../../config/tests/support/setup.rs"]
mod support;

use std::fs;
use std::ops::Deref;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use catalog::community::{Community, ListedKind, Request, RequestKind, Tier};
use clock::{FakeClock, START};
use config::Config;
use features::clock::Clock;
use features::status::{self, Counted};
use features::sync::{self, Stopped, Summary, SyncError};
use sources::discogs::api::Client;
use stub::{Stub, reply};

/// The panic message that ends a test's `serve`, which never returns.
const STOP_SERVE: &str = "stop serve";

/// A config and a client for the stub: what `sync::run` takes. It derefs to the config,
/// which most of the tests read.
struct Rig {
    config: Config,
    client: Client,
}

impl Deref for Rig {
    type Target = Config;

    fn deref(&self) -> &Config {
        &self.config
    }
}

/// A config in a fresh directory named for the test and a client for `stub`, with `ids`
/// queued as the library's.
fn setup(test: &str, stub: &Stub, ids: &[u64]) -> Rig {
    let (path, _) = support::write_config(&support::fresh_dir("sync", test));
    let config = config::load(&path).unwrap();
    Community::open(&config.data_dir)
        .unwrap()
        .queue_releases(ids, Tier::Library)
        .unwrap();
    let client = Client::new(&stub.url, support::TOKEN);
    Rig { config, client }
}

fn run(rig: &Rig, clock: &FakeClock, limit: Option<u64>) -> Result<Summary, SyncError> {
    sync::run(&rig.config, &rig.client, clock, limit, &mut |_| {})
}

fn requested(stub: &Stub) -> Vec<u64> {
    stub.received()
        .iter()
        .map(stub::Request::release_id)
        .collect()
}

fn progress(config: &Config) -> catalog::community::Progress {
    Community::open(&config.data_dir)
        .unwrap()
        .progress(START)
        .unwrap()
}

#[test]
fn a_run_stopped_after_a_reply_continues_with_the_next_id() {
    let stub = Stub::releases();
    let config = setup("restart", &stub, &[11, 12, 13]);
    let clock = FakeClock::new();
    assert_eq!(
        run(&config, &clock, Some(1)).unwrap(),
        Summary {
            requests: 1,
            stopped: Stopped::Limit
        }
    );
    assert_eq!(requested(&stub), [11]);
    assert_eq!(
        run(&config, &clock, None).unwrap(),
        Summary {
            requests: 2,
            stopped: Stopped::Done
        }
    );
    assert_eq!(requested(&stub), [12, 13]);
    assert_eq!(progress(&config).total().with_values, 3);
    // Only the second between requests, the first run's send included.
    assert_eq!(clock.sleeps(), [Duration::from_secs(1); 2]);
}

#[test]
fn a_reply_is_stored_as_discogs_sent_it() {
    let stub = Stub::releases();
    let config = setup("whole-reply", &stub, &[15]);
    assert_eq!(run(&config, &FakeClock::new(), None).unwrap().requests, 1);
    let db = Community::open(&config.data_dir).unwrap();
    assert_eq!(
        db.reply(Request::release(15)).unwrap().as_deref(),
        Some(stub::RELEASE_JSON)
    );
}

#[test]
fn a_send_is_in_the_database_before_its_request_goes_out() {
    let data_dir = Arc::new(Mutex::new(PathBuf::new()));
    // The sends the database holds as each request is answered.
    let sends_seen = Arc::new(Mutex::new(Vec::new()));
    let stub = {
        let (data_dir, sends_seen) = (Arc::clone(&data_dir), Arc::clone(&sends_seen));
        Stub::start(move |_| {
            let dir = data_dir.lock().unwrap();
            let sends = Community::open(&dir)
                .unwrap()
                .recent_sends(SystemTime::UNIX_EPOCH)
                .unwrap();
            sends_seen.lock().unwrap().push(sends.len());
            reply(200, &[], stub::RELEASE_JSON)
        })
    };
    let config = setup("send-first", &stub, &[17, 18]);
    data_dir.lock().unwrap().clone_from(&config.data_dir);
    assert_eq!(run(&config, &FakeClock::new(), None).unwrap().requests, 2);
    assert_eq!(*sends_seen.lock().unwrap(), [1, 2]);
}

#[test]
fn the_sync_keeps_its_sends_for_an_hour() {
    let stub = Stub::releases();
    let config = setup("sends-hour", &stub, &[19, 20, 21]);
    let clock = FakeClock::new();
    assert_eq!(run(&config, &clock, Some(2)).unwrap().requests, 2);
    // Long past the pacer's span, within the hour.
    clock.sleep(Duration::from_mins(30));
    assert_eq!(run(&config, &clock, None).unwrap().requests, 1);
    assert_eq!(
        status::read(&config, &clock, &Counted::default())
            .unwrap()
            .sync
            .requests,
        3
    );
}

#[test]
fn pausing_stops_after_the_reply_in_flight() {
    let data_dir = Arc::new(Mutex::new(PathBuf::new()));
    let stub = {
        let data_dir = Arc::clone(&data_dir);
        // Another process pausing while request 21 is in flight.
        Stub::start(move |request| {
            if request.release_id() == 21 {
                let dir = data_dir.lock().unwrap();
                Community::open(&dir).unwrap().set_paused(true).unwrap();
            }
            reply(200, &[], stub::RELEASE_JSON)
        })
    };
    let config = setup("pause", &stub, &[21, 22]);
    data_dir.lock().unwrap().clone_from(&config.data_dir);
    let clock = FakeClock::new();
    assert_eq!(run(&config, &clock, None).unwrap().stopped, Stopped::Paused);
    assert_eq!(requested(&stub), [21]);
    let progress = progress(&config);
    assert_eq!(
        (progress.total().with_values, progress.total().queued),
        (1, 1)
    );

    // Paused, a new run sends nothing until resumed.
    assert_eq!(run(&config, &clock, None).unwrap().requests, 0);
    sync::set_paused(&config, false).unwrap();
    assert_eq!(run(&config, &clock, None).unwrap().requests, 1);
    assert_eq!(requested(&stub), [22]);
}

#[test]
fn the_sync_yields_while_another_client_sends_and_sends_again_when_it_stops() {
    let data_dir = Arc::new(Mutex::new(PathBuf::new()));
    // What the status page would read while each request is in flight.
    let yielding_since = Arc::new(Mutex::new(Vec::new()));
    let stub = {
        let (data_dir, yielding_since) = (Arc::clone(&data_dir), Arc::clone(&yielding_since));
        Stub::start(move |_| {
            let dir = data_dir.lock().unwrap();
            let since = Community::open(&dir)
                .unwrap()
                .progress(START)
                .unwrap()
                .yielding_since;
            let mut seen = yielding_since.lock().unwrap();
            seen.push(since);
            // Discogs counts 20 and 25 requests in the window while we have sent one and
            // two: another client is sending. Then only ours.
            let used = ["20", "25", "1", "2"][seen.len() - 1];
            reply(
                200,
                &[("X-Discogs-Ratelimit-Used", used)],
                stub::RELEASE_JSON,
            )
        })
    };
    let config = setup("yield", &stub, &[61, 62, 63, 64]);
    data_dir.lock().unwrap().clone_from(&config.data_dir);
    let clock = FakeClock::new();
    let mut lines = Vec::new();
    let summary = sync::run(&config.config, &config.client, &clock, None, &mut |line| {
        lines.push(line.to_string());
    })
    .unwrap();
    assert_eq!(summary.requests, 4);
    assert_eq!(requested(&stub), [61, 62, 63, 64]);
    // `OURS_SPAN` (65 s) before each probe, in slices that read the pause flag; then only the
    // second between requests.
    let mut expected = vec![Duration::from_secs(5); 26];
    expected.push(Duration::from_secs(1));
    assert_eq!(clock.sleeps(), expected);
    assert_eq!(
        *yielding_since.lock().unwrap(),
        [None, Some(START), Some(START), None]
    );
    assert_eq!(progress(&config).yielding_since, None);
    let changes: Vec<_> = lines
        .iter()
        .filter(|line| line.starts_with("yielding") || line.starts_with("sending again"))
        .collect();
    assert_eq!(changes.len(), 2, "{lines:#?}");
    assert!(changes[0].starts_with("yielding"), "{lines:#?}");
    assert!(changes[1].starts_with("sending again"), "{lines:#?}");
}

#[test]
fn a_new_run_counts_the_last_runs_requests_as_its_own() {
    let received = Arc::new(Mutex::new(0_u32));
    let stub = {
        let received = Arc::clone(&received);
        // Discogs counts every request in the window, so `Used` grows with each one.
        Stub::start(move |_| {
            let mut received = received.lock().unwrap();
            *received += 1;
            reply(
                200,
                &[("X-Discogs-Ratelimit-Used", &received.to_string())],
                stub::RELEASE_JSON,
            )
        })
    };
    let config = setup("seeded-pacer", &stub, &[71, 72, 73, 74]);
    let clock = FakeClock::new();
    let mut lines = Vec::new();
    for _ in 0..2 {
        let summary = sync::run(
            &config.config,
            &config.client,
            &clock,
            Some(2),
            &mut |line| {
                lines.push(line.to_string());
            },
        )
        .unwrap();
        assert_eq!(summary.requests, 2);
    }
    assert_eq!(requested(&stub), [71, 72, 73, 74]);
    // The second run's first reply shows four requests used, two of them the first run's.
    // Only the second between requests, across the runs too.
    assert_eq!(clock.sleeps(), [Duration::from_secs(1); 3]);
    assert!(
        lines.iter().all(|line| !line.contains("yielding")),
        "{lines:#?}"
    );
}

#[test]
fn a_new_run_counts_every_send_of_runs_that_ended_on_429s_and_trouble() {
    let received = Arc::new(Mutex::new(0_usize));
    let stub = {
        let received = Arc::clone(&received);
        // The first run gets a fetch and two 429s, the second two 503s, the third a fetch.
        // Discogs counts every request in the window, so `Used` grows with each one.
        Stub::start(move |_| {
            let mut received = received.lock().unwrap();
            *received += 1;
            let used = received.to_string();
            let headers = [("X-Discogs-Ratelimit-Used", used.as_str())];
            match *received {
                2 | 3 => reply(429, &[headers[0], ("Retry-After", "0")], "{}"),
                4 | 5 => reply(503, &headers, ""),
                _ => reply(200, &headers, stub::RELEASE_JSON),
            }
        })
    };
    let config = setup("seeded-streaks", &stub, &[81, 82]);
    let clock = FakeClock::new();
    let mut lines = Vec::new();
    for limit in [3, 2, 1] {
        let summary = sync::run(
            &config.config,
            &config.client,
            &clock,
            Some(limit),
            &mut |line| {
                lines.push(line.to_string());
            },
        )
        .unwrap();
        assert_eq!(summary.requests, limit);
    }
    assert_eq!(requested(&stub), [81, 82, 82, 82, 82, 82]);
    // The waits are the second between requests, the first 429's and the first 503's; none
    // is `OURS_SPAN`.
    assert_eq!(
        clock.sleeps(),
        [
            Duration::from_secs(1),
            Duration::from_secs(5),
            Duration::from_secs(1),
            Duration::from_secs(5),
            Duration::from_secs(1)
        ]
    );
    assert!(
        lines.iter().all(|line| !line.contains("yielding")),
        "{lines:#?}"
    );
}

#[test]
fn a_run_that_stops_on_an_error_as_it_sends_again_clears_the_time() {
    let calls = Mutex::new(0);
    let stub = Stub::start(move |_| {
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        if *calls == 1 {
            reply(
                200,
                &[("X-Discogs-Ratelimit-Used", "20")],
                stub::RELEASE_JSON,
            )
        } else {
            // The probe's reply shows no other client, and the token is refused.
            reply(401, &[("X-Discogs-Ratelimit-Used", "1")], "{}")
        }
    });
    let config = setup("yield-error", &stub, &[66, 67]);
    let mut lines = Vec::new();
    let error = sync::run(
        &config.config,
        &config.client,
        &FakeClock::new(),
        None,
        &mut |line| lines.push(line.to_string()),
    )
    .unwrap_err();
    assert!(matches!(error, SyncError::TokenRefused(_, 401)), "{error}");
    assert_eq!(requested(&stub), [66, 67]);
    assert_eq!(progress(&config).yielding_since, None);
    let changes: Vec<_> = lines
        .iter()
        .filter(|line| line.starts_with("yielding") || line.starts_with("sending again"))
        .collect();
    assert_eq!(changes.len(), 2, "{lines:#?}");
    assert!(changes[1].starts_with("sending again"), "{lines:#?}");
}

#[test]
fn a_run_that_ends_while_yielding_clears_the_time() {
    let stub = Stub::start(|_| {
        reply(
            200,
            &[("X-Discogs-Ratelimit-Used", "20")],
            stub::RELEASE_JSON,
        )
    });
    let config = setup("yield-end", &stub, &[65]);
    assert_eq!(run(&config, &FakeClock::new(), None).unwrap().requests, 1);
    assert_eq!(progress(&config).yielding_since, None);
    // A run killed while yielding leaves the time set; the next run clears it.
    Community::open(&config.data_dir)
        .unwrap()
        .set_yielding(Some(START))
        .unwrap();
    assert_eq!(run(&config, &FakeClock::new(), None).unwrap().requests, 0);
    assert_eq!(progress(&config).yielding_since, None);
}

#[test]
fn a_second_sync_refuses_to_start() {
    let (arrived, wait_for_arrival) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    let stub = Stub::start(move |_| {
        arrived.send(()).unwrap();
        released.lock().unwrap().recv().unwrap();
        reply(200, &[], stub::RELEASE_JSON)
    });
    let config = Arc::new(setup("second", &stub, &[31]));
    let first = {
        let config = Arc::clone(&config);
        thread::spawn(move || run(&config, &FakeClock::new(), None))
    };
    wait_for_arrival
        .recv_timeout(Duration::from_secs(30))
        .unwrap();
    let error = run(&config, &FakeClock::new(), None).unwrap_err();
    assert!(matches!(error, SyncError::Busy(_)), "{error}");
    assert!(error.to_string().contains("sync.lock"), "{error}");
    release.send(()).unwrap();
    assert_eq!(first.join().unwrap().unwrap().requests, 1);
    // The lock is free once the first run ends.
    assert_eq!(run(&config, &FakeClock::new(), None).unwrap().requests, 0);
}

#[test]
fn a_refused_token_stops_the_sync_naming_the_config_file() {
    let stub = Stub::start(|_| reply(401, &[], "{\"message\": \"You must authenticate.\"}"));
    let config = setup("refused", &stub, &[41, 42]);
    let error = run(&config, &FakeClock::new(), None).unwrap_err();
    assert!(matches!(error, SyncError::TokenRefused(_, 401)), "{error}");
    let message = error.to_string();
    assert!(
        message.contains(&config.path.display().to_string()),
        "{message}"
    );
    assert!(!message.contains("made-up-token"), "{message}");
    assert_eq!(requested(&stub), [41]);
    let progress = progress(&config);
    assert_eq!(progress.total().queued, 2);
    assert!(progress.last_error.unwrap().1.contains("refused"));
}

#[test]
fn a_429_waits_what_it_says_and_retries_the_same_release() {
    let calls = Mutex::new(0);
    let stub = Stub::start(move |_| {
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        if *calls == 1 {
            reply(429, &[("Retry-After", "7")], "{}")
        } else {
            reply(200, &[], stub::RELEASE_JSON)
        }
    });
    let config = setup("429", &stub, &[51]);
    let clock = FakeClock::new();
    assert_eq!(run(&config, &clock, None).unwrap().requests, 2);
    assert_eq!(requested(&stub), [51, 51]);
    assert_eq!(clock.slept(), Duration::from_secs(7));
    assert_eq!(progress(&config).total().with_values, 1);
}

#[test]
fn a_404_marks_the_release_gone() {
    let stub = Stub::start(|request| {
        if request.release_id() == 71 {
            reply(404, &[], "{\"message\": \"Release not found.\"}")
        } else {
            reply(200, &[], stub::RELEASE_JSON)
        }
    });
    let config = setup("404", &stub, &[71, 72]);
    assert_eq!(run(&config, &FakeClock::new(), None).unwrap().requests, 2);
    let progress = progress(&config);
    assert_eq!(
        (progress.total().gone, progress.total().with_values),
        (1, 1)
    );
}

#[test]
fn a_429_with_no_wait_still_waits_and_is_recorded() {
    let calls = Mutex::new(0);
    let stub = Stub::start(move |_| {
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        if *calls <= 3 {
            reply(429, &[("Retry-After", "0")], "{}")
        } else {
            reply(200, &[], stub::RELEASE_JSON)
        }
    });
    let config = setup("429-zero", &stub, &[101]);
    let clock = FakeClock::new();
    assert_eq!(run(&config, &clock, None).unwrap().requests, 4);
    assert_eq!(clock.slept(), Duration::from_secs(5 + 10 + 20));
    assert_eq!(
        progress(&config).last_error.unwrap().1,
        "release 101: rate-limited (429)"
    );
}

#[test]
fn a_pause_during_a_long_wait_stops_the_run_within_five_seconds() {
    let stub = Stub::start(|_| reply(429, &[("Retry-After", "3600")], "{}"));
    let config = Arc::new(setup("pause-in-wait", &stub, &[111]));
    let mut clock = FakeClock::new();
    clock.on_sleep = {
        let config = Arc::clone(&config);
        // `sync pause` from another process, during the third sleep.
        Box::new(move |sleeps| {
            if sleeps == 3 {
                sync::set_paused(&config, true).unwrap();
            }
        })
    };
    let summary = run(&config, &clock, None).unwrap();
    assert_eq!(summary.stopped, Stopped::Paused);
    assert_eq!(summary.requests, 1);
    assert_eq!(clock.slept(), Duration::from_secs(15));
    assert!(clock.sleeps().iter().all(|s| s.as_secs() <= 5));
}

#[test]
fn an_idle_serve_notices_a_resume_and_new_work_within_15_seconds() {
    let stub = Stub::releases();
    let config = Arc::new(setup("idle", &stub, &[]));
    sync::set_paused(&config, true).unwrap();
    let mut clock = FakeClock::new();
    clock.on_sleep = {
        let config = Arc::clone(&config);
        Box::new(move |sleeps| match sleeps {
            // Queue work while paused: still nothing to do.
            2 => {
                Community::open(&config.data_dir)
                    .unwrap()
                    .queue_releases(&[121], Tier::Library)
                    .unwrap();
            }
            4 => {
                sync::set_paused(&config, false).unwrap();
            }
            // serve never returns; stop it once it is idle again.
            6 => panic!("{STOP_SERVE}"),
            _ => {}
        })
    };
    let stopped = panic::catch_unwind(AssertUnwindSafe(|| {
        sync::serve(&config, &config.client, &clock, &mut |_| {});
    }))
    .unwrap_err();
    assert_eq!(stopped.downcast_ref::<String>().unwrap(), STOP_SERVE);
    // Four polls while paused, then the run fetched release 121, then two polls.
    assert_eq!(clock.sleeps(), [Duration::from_secs(15); 6]);
    assert_eq!(requested(&stub), [121]);
}

#[test]
fn status_gives_the_time_left_as_a_lower_bound_at_a_second_a_request() {
    let stub = Stub::releases();
    let ids: Vec<u64> = (1..=200).collect();
    let config = setup("status-left", &stub, &ids);
    let status = status::read(&config, &FakeClock::new(), &Counted::default())
        .unwrap()
        .to_string();
    assert!(
        status.contains("\ntime left: at least 3 min at 60 a minute\n"),
        "{status}"
    );
}

#[test]
fn serve_waits_while_another_sync_holds_the_lock_and_logs_it_once() {
    let stub = Stub::releases();
    let config = Arc::new(setup("serve-busy", &stub, &[141]));
    // Another process syncing: it holds the lock file.
    let other = fs::File::create(config.data_dir.join("sync.lock")).unwrap();
    other.try_lock().unwrap();
    let other = Mutex::new(Some(other));
    let mut clock = FakeClock::new();
    clock.on_sleep = Box::new(move |sleeps| match sleeps {
        3 => drop(other.lock().unwrap().take()),
        // The run got the lock and fetched; serve is idle again.
        4 => panic!("{STOP_SERVE}"),
        _ => {}
    });
    let mut lines = Vec::new();
    let stopped = panic::catch_unwind(AssertUnwindSafe(|| {
        sync::serve(&config, &config.client, &clock, &mut |line| {
            lines.push(line.to_string());
            // Without a wait between tries, serve would log forever.
            assert!(lines.len() < 20, "serve is busy-looping");
        });
    }))
    .unwrap_err();
    assert_eq!(stopped.downcast_ref::<String>().unwrap(), STOP_SERVE);
    assert_eq!(clock.sleeps(), [Duration::from_secs(15); 4]);
    assert_eq!(requested(&stub), [141]);
    let busy = lines.iter().filter(|l| l.contains("another sync")).count();
    assert_eq!(busy, 1, "{lines:?}");
}

#[test]
fn a_wait_reads_only_the_pause_flag_and_keeps_the_release_it_picked() {
    let calls = Mutex::new(0);
    let stub = Stub::start(move |_| {
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        if *calls == 1 {
            reply(429, &[("Retry-After", "20")], "{}")
        } else {
            reply(200, &[], stub::RELEASE_JSON)
        }
    });
    let config = Arc::new(setup("wait-keeps", &stub, &[]));
    Community::open(&config.data_dir)
        .unwrap()
        .queue_releases(&[131], Tier::Ratings)
        .unwrap();
    let mut clock = FakeClock::new();
    clock.on_sleep = {
        let config = Arc::clone(&config);
        // A library release is queued during the wait for the retry of 131.
        Box::new(move |sleeps| {
            if sleeps == 2 {
                Community::open(&config.data_dir)
                    .unwrap()
                    .queue_releases(&[132], Tier::Library)
                    .unwrap();
            }
        })
    };
    assert_eq!(run(&config, &clock, None).unwrap().requests, 3);
    // 131 is retried as picked; the new library release goes next.
    assert_eq!(requested(&stub), [131, 131, 132]);
}

#[test]
fn a_bad_reply_defers_the_release_and_the_others_go_first() {
    let stub = Stub::start(|request| match request.release_id() {
        201 => reply(418, &[], ""),
        _ => reply(200, &[], stub::RELEASE_JSON),
    });
    let config = setup("deferred", &stub, &[201, 202, 203]);
    let clock = FakeClock::new();
    // 201 is deferred a minute; 202 and 203 don't wait for it, and the run ends with it
    // still waiting.
    let summary = run(&config, &clock, None).unwrap();
    assert_eq!(summary.stopped, Stopped::Done);
    assert_eq!(requested(&stub), [201, 202, 203]);
    assert_eq!(
        progress(&config).last_error.unwrap().1,
        "release 201: unexpected status 418"
    );

    // Each later bad reply doubles its wait: 1 min, 2, 4, 8. It is sent again exactly when
    // the wait ends, at 1, 3, 7 and 15 minutes from the first reply.
    let elapsed = |clock: &FakeClock| {
        clock
            .now()
            .duration_since(SystemTime::UNIX_EPOCH + Duration::from_secs(START.unsigned_abs()))
            .unwrap()
    };
    for due in [60, 180, 420, 900] {
        clock.sleep(
            Duration::from_secs(due - 1)
                .checked_sub(elapsed(&clock))
                .unwrap(),
        );
        assert_eq!(run(&config, &clock, None).unwrap().requests, 0, "{due}");
        clock.sleep(Duration::from_secs(1));
        assert_eq!(run(&config, &clock, None).unwrap().requests, 1, "{due}");
        assert_eq!(requested(&stub), [201], "{due}");
    }
}

#[test]
fn a_release_is_failed_after_ten_bad_replies_keeping_its_values() {
    let stub = Stub::start(|_| reply(418, &[], ""));
    let config = setup("ten-attempts", &stub, &[211]);
    let values = catalog::community::Values {
        rating_average: 3.0,
        rating_count: 1,
        have: 1,
        want: 1,
        num_for_sale: None,
        lowest_price: None,
    };
    let clock = FakeClock::new();
    Community::open(&config.data_dir)
        .unwrap()
        .record(211, values, "{}", START)
        .unwrap();
    // 91 days on, it is due for a refresh.
    clock.sleep(Duration::from_hours(91 * 24));
    for attempt in 1..=10 {
        assert_eq!(run(&config, &clock, None).unwrap().requests, 1, "{attempt}");
        // Past any wait: the longest of the first nine is 256 minutes.
        clock.sleep(Duration::from_hours(5));
    }
    assert_eq!(requested(&stub).len(), 10);
    let progress = progress(&config);
    assert_eq!(
        (progress.total().failed, progress.total().with_values),
        (1, 1)
    );
    let status = status::read(&config, &clock, &Counted::default())
        .unwrap()
        .to_string();
    assert!(
        status.contains(
            "1 failed, 0 gone, 0 due for refresh\n\
             candidates: 0 queued, 0 with values, 0 failed, 0 gone, 0 due for refresh\n\
             lists: 0 queued, 0 with values, 0 failed, 0 gone, 0 due for refresh\n\
             failed releases, newest first:\n  release 211: unexpected status 418\n"
        ),
        "{status}"
    );
    // It comes due again only at the next refresh.
    assert_eq!(run(&config, &clock, None).unwrap().requests, 0);
}

#[test]
fn a_429_leaves_the_release_untouched() {
    let stub = Stub::start(|_| reply(429, &[("Retry-After", "1")], "{}"));
    let config = setup("429-untouched", &stub, &[231, 232]);
    let summary = run(&config, &FakeClock::new(), Some(5)).unwrap();
    assert_eq!(summary.stopped, Stopped::Limit);
    // The same release is retried after each wait, and nothing is deferred or failed.
    assert_eq!(requested(&stub), [231; 5]);
    let progress = progress(&config);
    assert_eq!((progress.total().failed, progress.total().queued), (0, 2));
}

#[test]
fn an_outage_fails_no_release_and_stops_the_run_after_ten_replies() {
    let stub = Stub::start(|_| reply(503, &[], ""));
    let ids: Vec<u64> = (301..=315).collect();
    let config = setup("outage", &stub, &ids);
    let error = run(&config, &FakeClock::new(), None).unwrap_err();
    assert!(matches!(error, SyncError::Trouble(_)), "{error}");
    assert_eq!(
        error.to_string(),
        "10 replies in a row without values, the last: Discogs answered 503; \
         check the network and Discogs's status"
    );
    // The release is untouched: the same one is sent each time, none deferred or failed.
    assert_eq!(requested(&stub), [301; 10]);
    let progress = progress(&config);
    assert_eq!((progress.total().failed, progress.total().queued), (0, 15));
    assert_eq!(progress.last_error.unwrap().1, error.to_string());
}

#[test]
fn a_network_error_leaves_the_release_untouched_and_backs_off() {
    // A stub that closes the connection without a reply.
    let stub = Stub::start(|_| String::new());
    let config = setup("network", &stub, &[91]);
    let clock = FakeClock::new();
    let summary = run(&config, &clock, Some(3)).unwrap();
    assert_eq!((summary.requests, summary.stopped), (3, Stopped::Limit));
    assert_eq!(clock.slept(), Duration::from_secs(5 + 10));
    let progress = progress(&config);
    assert_eq!((progress.total().failed, progress.total().queued), (0, 1));
    assert!(
        progress
            .last_error
            .unwrap()
            .1
            .starts_with("release 91: network:")
    );
}

#[test]
fn a_408_backs_off_like_a_5xx_and_the_release_is_retried() {
    let calls = Mutex::new(0);
    let stub = Stub::start(move |_| {
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        if *calls <= 2 {
            reply(408, &[], "")
        } else {
            reply(200, &[], stub::RELEASE_JSON)
        }
    });
    let config = setup("408", &stub, &[241]);
    let clock = FakeClock::new();
    assert_eq!(run(&config, &clock, None).unwrap().requests, 3);
    assert_eq!(clock.slept(), Duration::from_secs(5 + 10));
    assert_eq!(progress(&config).total().with_values, 1);
}

#[test]
fn a_429_neither_counts_toward_the_outage_limit_nor_resets_it() {
    let calls = Mutex::new(0);
    let stub = Stub::start(move |_| {
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        if *calls == 6 {
            reply(429, &[("Retry-After", "1")], "{}")
        } else {
            reply(503, &[], "")
        }
    });
    let config = setup("outage-429", &stub, &[251]);
    let error = run(&config, &FakeClock::new(), None).unwrap_err();
    assert!(matches!(error, SyncError::Trouble(_)), "{error}");
    // Nine 503s, a 429 between them, then the tenth 503: 11 requests.
    assert_eq!(requested(&stub).len(), 11);
}

#[test]
fn a_reply_that_is_an_answer_resets_the_outage_count() {
    let calls = Mutex::new(0);
    let stub = Stub::start(move |_| {
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        // Nine 503s, then a bad body (an answer, about its release), then nine more.
        match *calls {
            10 => reply(200, &[], "{}"),
            _ => reply(503, &[], ""),
        }
    });
    let config = setup("outage-reset", &stub, &[261, 262]);
    let summary = run(&config, &FakeClock::new(), Some(19)).unwrap();
    assert_eq!(summary.stopped, Stopped::Limit);
}

#[test]
fn fifty_release_problems_in_a_row_stop_the_run_and_a_fetch_resets_the_count() {
    let stub = Stub::start(|request| match request.release_id() {
        // The 30th release answers, so the count starts again there.
        330 => reply(200, &[], stub::RELEASE_JSON),
        _ => reply(400, &[], "{}"),
    });
    let ids: Vec<u64> = (301..=400).collect();
    let config = setup("release-problems", &stub, &ids);
    let error = run(&config, &FakeClock::new(), None).unwrap_err();
    assert!(matches!(error, SyncError::ReleaseProblems(_)), "{error}");
    assert_eq!(
        error.to_string(),
        "Discogs refused 50 releases without a fetch in between, the last: \
         unexpected status 400; check the client"
    );
    // 29 problems, the fetch, then 50 more: 80 requests. No release failed, and the
    // problems didn't slow the pace.
    assert_eq!(requested(&stub).len(), 80);
    assert_eq!(progress(&config).total().failed, 0);
}

#[test]
fn a_release_that_always_gets_trouble_waits_its_turn_after_the_run_stops() {
    let stub = Stub::start(|request| match request.release_id() {
        401 => reply(503, &[], ""),
        _ => reply(200, &[], stub::RELEASE_JSON),
    });
    let config = setup("trouble-one-release", &stub, &[401, 402, 403]);
    let clock = FakeClock::new();
    let error = run(&config, &clock, None).unwrap_err();
    assert!(matches!(error, SyncError::Trouble(_)), "{error}");
    assert_eq!(requested(&stub), [401; 10]);
    // The next run fetches the others, and 401 waits out its minute.
    let summary = run(&config, &clock, None).unwrap();
    assert_eq!(summary.stopped, Stopped::Done);
    assert_eq!(requested(&stub), [402, 403]);
    assert_eq!(progress(&config).total().queued, 1);
}

/// The owner's recorded list replies.
const ARTIST_RELEASES: &str =
    include_str!("../../sources/tests/fixtures/discogs-api/artist-releases.json");
const MASTER_VERSIONS: &str =
    include_str!("../../sources/tests/fixtures/discogs-api/master-versions.json");

#[test]
fn a_list_is_fetched_page_by_page_to_its_cap_and_its_rows_kept() {
    // The artist's list has 29 pages; the master's one.
    let stub = Stub::start(|request| {
        if request.path.starts_with("/artists/") {
            reply(200, &[], ARTIST_RELEASES)
        } else {
            reply(200, &[], MASTER_VERSIONS)
        }
    });
    let config = setup("lists", &stub, &[]);
    let request = |kind, id| Request { kind, id, page: 1 };
    let mut db = Community::open(&config.data_dir).unwrap();
    db.queue(
        &[(request(RequestKind::ArtistReleases, 72872), 1.0)],
        Tier::Artists,
    )
    .unwrap();
    db.queue(
        &[(request(RequestKind::MasterVersions, 96559), 1.0)],
        Tier::Masters,
    )
    .unwrap();
    let clock = FakeClock::new();
    assert_eq!(run(&config, &clock, None).unwrap().requests, 4);
    let paths: Vec<String> = stub.received().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            "/artists/72872/releases?per_page=100&page=1",
            "/artists/72872/releases?per_page=100&page=2",
            "/artists/72872/releases?per_page=100&page=3",
            "/masters/96559/versions?per_page=100&page=1",
        ]
    );
    // Paced as releases are.
    assert_eq!(clock.sleeps(), [Duration::from_secs(1); 3]);
    assert_eq!(db.listed(ListedKind::Master, 96554).unwrap(), Some(463));
    assert_eq!(db.listed(ListedKind::Release, 182_213).unwrap(), Some(1396));
    assert_eq!(
        db.reply(request(RequestKind::MasterVersions, 96559))
            .unwrap()
            .as_deref(),
        Some(MASTER_VERSIONS)
    );
    let lists = progress(&config).lists;
    assert_eq!((lists.queued, lists.with_values), (0, 4));
}

#[test]
fn a_list_answered_404_is_gone_and_a_bad_page_is_deferred_like_a_release() {
    let stub = Stub::start(|request| {
        if request.path.starts_with("/artists/1/") {
            reply(404, &[], "{}")
        } else {
            reply(200, &[], "{\"pagination\": {}}")
        }
    });
    let config = setup("list-problems", &stub, &[]);
    let request = |id| Request {
        kind: RequestKind::ArtistReleases,
        id,
        page: 1,
    };
    Community::open(&config.data_dir)
        .unwrap()
        .queue(&[(request(1), 2.0), (request(2), 1.0)], Tier::Artists)
        .unwrap();
    let mut lines = Vec::new();
    let summary = sync::run(
        &config.config,
        &config.client,
        &FakeClock::new(),
        None,
        &mut |line| lines.push(line.to_string()),
    )
    .unwrap();
    assert_eq!(summary.requests, 2);
    let lists = progress(&config).lists;
    assert_eq!((lists.gone, lists.queued), (1, 1));
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("artist 2's releases, page 1: artist releases JSON")),
        "{lines:#?}"
    );
}

#[test]
fn the_pause_flag_stops_list_requests_until_resumed() {
    let stub = Stub::start(|_| reply(200, &[], MASTER_VERSIONS));
    let config = setup("pause-lists", &stub, &[]);
    Community::open(&config.data_dir)
        .unwrap()
        .queue(
            &[(
                Request {
                    kind: RequestKind::MasterVersions,
                    id: 96559,
                    page: 1,
                },
                1.0,
            )],
            Tier::Masters,
        )
        .unwrap();
    sync::set_paused(&config, true).unwrap();
    let clock = FakeClock::new();
    assert_eq!(
        run(&config, &clock, None).unwrap(),
        Summary {
            requests: 0,
            stopped: Stopped::Paused
        }
    );
    assert!(stub.received().is_empty());
    sync::set_paused(&config, false).unwrap();
    assert_eq!(run(&config, &clock, None).unwrap().requests, 1);
}

/// A master's versions page of a list `pages` long, listing `ids` with `have(id)` owners.
fn versions_page(pages: u64, ids: impl Iterator<Item = u64>, have: fn(u64) -> u64) -> String {
    let rows: Vec<String> = ids
        .map(|id| {
            format!(
                r#"{{"id": {id}, "stats": {{"community": {{"in_collection": {}, "in_wantlist": 0}}}}}}"#,
                have(id)
            )
        })
        .collect();
    format!(
        r#"{{"pagination": {{"pages": {pages}}}, "versions": [{}]}}"#,
        rows.join(", ")
    )
}

#[test]
fn a_library_master_s_versions_are_listed_to_the_end_and_its_most_owned_fetched_first() {
    // Master 7's 25 versions over 3 pages: 25 is the most owned, then 3 and 4 alike, then
    // the lower the id the more owners.
    fn have(id: u64) -> u64 {
        match id {
            25 => 1000,
            3 | 4 => 500,
            _ => 100 - 3 * id,
        }
    }
    let stub = Stub::start(|request| {
        if request.path.starts_with("/masters/7/") {
            let page: u64 = request.path.rsplit('=').next().unwrap().parse().unwrap();
            let first = (page - 1) * 10 + 1;
            reply(
                200,
                &[],
                &versions_page(3, first..(first + 10).min(26), have),
            )
        } else if request.path.starts_with("/masters/8/") {
            reply(200, &[], &versions_page(3, std::iter::empty(), have))
        } else {
            reply(200, &[], stub::RELEASE_JSON)
        }
    });
    let config = setup("library-master", &stub, &[]);
    let mut db = Community::open(&config.data_dir).unwrap();
    db.queue(
        &[(
            Request {
                kind: RequestKind::MasterVersions,
                id: 8,
                page: 1,
            },
            1.0,
        )],
        Tier::Masters,
    )
    .unwrap();
    db.queue_versions(&[7], Tier::Library).unwrap();
    run(&config, &FakeClock::new(), None).unwrap();
    let paths: Vec<String> = stub.received().into_iter().map(|r| r.path).collect();
    let mut expected: Vec<String> = (1..=3)
        .map(|page| format!("/masters/7/versions?per_page=100&page={page}"))
        .collect();
    // The 20 most owned, the most owned first; 20 to 24 are left out.
    let chosen = [25, 3, 4, 1, 2].into_iter().chain(5..=19);
    expected.extend(chosen.map(|id| format!("/releases/{id}")));
    // The sweep's master stops at its cap of 2 pages.
    expected.extend((1..=2).map(|page| format!("/masters/8/versions?per_page=100&page={page}")));
    assert_eq!(paths, expected);
}
