//! A download job for a recommended album, built from the Discogs API against the stub with
//! made-up replies and a made-up clock: the release fetched, a master's main release, the
//! sync's pacing, and the reasons when no job is made.

#[path = "support/catalog.rs"]
mod catalog_support;
#[path = "support/clock.rs"]
mod clock;
#[path = "../../sources/tests/support/stub.rs"]
mod stub;
#[path = "../../config/tests/support/setup.rs"]
mod support;

use std::time::Duration;

use catalog::community::Community;
use clock::FakeClock;
use config::Config;
use features::candidate::Candidate;
use features::clock::Clock as _;
use features::download::{NewJob, Policy, Release, Source, Track};
use features::snapshot::{self, Client, Hold, Problem, Unfit};
use stub::{Stub, reply};

/// A made-up release, 5151, with headings and an index track, in the API's shape.
const INDEX_TRACK_JSON: &str =
    include_str!("../../sources/tests/fixtures/discogs-api/release-index-track.json");

/// A config in a fresh directory for `test`, without a catalog.
fn bare_config(test: &str) -> Config {
    let (path, _) = support::write_config(&support::fresh_dir("snapshot", test));
    config::load(&path).unwrap()
}

/// A stub that answers each release request with `INDEX_TRACK_JSON`, its id the one asked
/// for.
fn stub() -> Stub {
    Stub::start(|request| {
        let body = INDEX_TRACK_JSON.replacen(
            "\"id\": 5151",
            &format!("\"id\": {}", request.release_id()),
            1,
        );
        reply(200, &[], &body)
    })
}

fn track(position: &str, title: &str, seconds: Option<u32>) -> Track {
    Track {
        position: position.to_string(),
        title: title.to_string(),
        seconds,
    }
}

/// The job for `candidate`: its release found, and fetched from `stub` with no hold.
fn job(
    config: &Config,
    stub: &Stub,
    clock: &FakeClock,
    candidate: Candidate,
) -> Result<NewJob, Problem> {
    let client = Client::new(&stub.url, support::TOKEN);
    let release = snapshot::release(config, candidate)?;
    snapshot::job(config, &client, clock, release, &mut Hold::default())
}

#[test]
fn a_release_s_job_holds_its_snapshot_from_the_api_as_the_player_would_send_it() {
    let config = bare_config("release");
    let stub = stub();
    let job = job(&config, &stub, &FakeClock::new(), Candidate::Release(5151)).unwrap();
    assert_eq!(
        job,
        NewJob {
            release: Release {
                release_id: 5151,
                artist: "Made-Up Artist & Other Made-Up Artist".to_string(),
                title: "Made-Up Suite Album".to_string(),
                year: Some(1999),
            },
            tracklists: vec![
                vec![
                    track("A1", "Opening", Some(210)),
                    track("A2a", "Part One", Some(120)),
                    track("A2b", "Part Two", Some(150)),
                    track("B1", "Closing", None),
                ],
                vec![
                    track("A1", "Opening", Some(210)),
                    track("A2a+A2b", "The Made-Up Suite", Some(270)),
                    track("B1", "Closing", None),
                ],
            ],
            format_policy: Policy::Flac,
            source: Source::Recommendation,
            upgrade: None,
        }
    );
    let requests = stub.received();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/releases/5151");
}

#[test]
fn a_master_s_job_is_its_main_release_s() {
    let config =
        catalog_support::imported_config("snapshot", "master", catalog_support::fixture_set);
    let stub = stub();
    // The fixture set's master 100 has the main release 1001.
    let job = job(&config, &stub, &FakeClock::new(), Candidate::Master(100)).unwrap();
    assert_eq!(job.release.release_id, 1001);
    assert_eq!(stub.next_request().path, "/releases/1001");
    // A master the catalog doesn't have has no main release, and nothing is asked.
    let problem = job_problem(&config, &stub, Candidate::Master(999));
    assert!(matches!(problem, Problem::NoMaster(999)), "{problem}");
    // Without a catalog, a master can't be looked up; a release needs none.
    let bare = bare_config("master-without-catalog");
    let problem = job_problem(&bare, &stub, Candidate::Master(100));
    assert!(matches!(problem, Problem::NoCatalog), "{problem}");
    assert!(stub.received().is_empty());
}

fn job_problem(config: &Config, stub: &Stub, candidate: Candidate) -> Problem {
    job(config, stub, &FakeClock::new(), candidate).unwrap_err()
}

#[test]
fn the_request_waits_for_the_sync_s_pacing_and_is_recorded_as_a_send() {
    let config = bare_config("paced");
    let stub = stub();
    let clock = FakeClock::new();
    // The sync sent a request a quarter of a second ago: at 60 a minute, the next may go a
    // second after it.
    let sent = clock.now() - Duration::from_millis(250);
    Community::open(&config.data_dir)
        .unwrap()
        .record_send(sent, Duration::from_hours(1))
        .unwrap();
    job(&config, &stub, &clock, Candidate::Release(5151)).unwrap();
    assert_eq!(clock.sleeps(), [Duration::from_millis(750)]);
    // Its send is recorded at the time it went, for the sync's next run and the status.
    let sends = Community::open(&config.data_dir)
        .unwrap()
        .recent_sends(sent - Duration::from_secs(1))
        .unwrap();
    assert_eq!(sends, [sent, clock.now()]);
    // With no recent send, it goes at once.
    let clock = FakeClock::new();
    clock.sleep(Duration::from_mins(5));
    job(&config, &stub, &clock, Candidate::Release(5151)).unwrap();
    assert_eq!(clock.sleeps(), [Duration::from_mins(5)]);
}

#[test]
fn a_release_discogs_doesn_t_send_or_that_doesn_t_fit_is_a_problem_in_words() {
    let config = bare_config("problems");
    let stub = Stub::start(|request| match request.release_id() {
        1 => reply(404, &[], "{}"),
        2 => reply(429, &[("Retry-After", "20")], "{}"),
        3 => reply(503, &[], ""),
        4 => reply(401, &[], "{}"),
        5 => reply(200, &[], "<html>"),
        _ => reply(
            200,
            &[],
            r#"{"id": 6, "title": "T", "artists": [{"name": "A", "join": ""}],
                "tracklist": [{"position": "1", "title": "x", "duration": ""},
                              {"position": "1", "title": "y", "duration": ""}]}"#,
        ),
    });
    for (id, words) in [
        (1, "Discogs has no release 1"),
        (2, "try again in 20 s"),
        (3, "Discogs answered 503"),
        (4, "check discogs_token"),
        (5, "can't be read"),
    ] {
        let problem = job_problem(&config, &stub, Candidate::Release(id));
        assert!(matches!(problem, Problem::Fetch(_)), "{id}: {problem:?}");
        assert!(problem.to_string().contains(words), "{id}: {problem}");
    }
    let problem = job_problem(&config, &stub, Candidate::Release(6));
    assert!(
        matches!(problem, Problem::Unfit(Unfit::Positions(6))),
        "{problem:?}"
    );
    assert_eq!(
        problem.to_string(),
        "release 6 has tracks without a position, or two with the same one"
    );
}

#[test]
fn a_429_holds_the_next_presses_for_its_retry_after_within_bounds() {
    let config = bare_config("held");
    // Releases 1 to 3 are 429s asking for 20 s, 0 s and an hour; release 4 takes the
    // window's last request; any other is sent.
    let stub = Stub::start(|request| {
        let body = INDEX_TRACK_JSON.replacen(
            "\"id\": 5151",
            &format!("\"id\": {}", request.release_id()),
            1,
        );
        match request.release_id() {
            1 => reply(429, &[("Retry-After", "20")], "{}"),
            2 => reply(429, &[("Retry-After", "0")], "{}"),
            3 => reply(429, &[("Retry-After", "3600")], "{}"),
            4 => reply(200, &[("X-Discogs-Ratelimit-Remaining", "1")], &body),
            _ => reply(200, &[("X-Discogs-Ratelimit-Remaining", "30")], &body),
        }
    });
    let client = Client::new(&stub.url, support::TOKEN);
    let clock = FakeClock::new();
    let mut hold = Hold::default();
    let mut press = |release| snapshot::job(&config, &client, &clock, release, &mut hold);
    let problem = press(1).unwrap_err();
    assert!(matches!(problem, Problem::Fetch(_)), "{problem:?}");
    assert!(
        problem.to_string().contains("try again in 20 s"),
        "{problem}"
    );
    assert_eq!(stub.received().len(), 1);
    // Until the 20 s are up, a press asks Discogs nothing and says how long is left,
    // rounded up.
    clock.sleep(Duration::from_millis(18_500));
    let problem = press(9).unwrap_err();
    assert!(matches!(problem, Problem::Held(_)), "{problem:?}");
    assert_eq!(
        problem.to_string(),
        "Discogs asked for a pause; press again in 2 s"
    );
    assert!(stub.received().is_empty());
    clock.sleep(Duration::from_millis(1_500));
    press(9).unwrap();
    assert_eq!(stub.next_request().path, "/releases/9");
    // A `Retry-After` of 0 still holds for the pacer's first backoff, 5 s.
    press(2).unwrap_err();
    stub.next_request();
    clock.sleep(Duration::from_secs(4));
    assert!(matches!(press(9), Err(Problem::Held(_))));
    clock.sleep(Duration::from_secs(1));
    press(9).unwrap();
    stub.next_request();
    // An hour holds for the pacer's longest wait, 10 minutes.
    let problem = press(3).unwrap_err();
    assert!(
        problem.to_string().contains("try again in 600 s"),
        "{problem}"
    );
    stub.next_request();
    clock.sleep(Duration::from_mins(10));
    press(9).unwrap();
    stub.next_request();
    // A reply that took the window's last request holds nothing: the next press waits only
    // the pacer's spacing.
    press(4).unwrap();
    stub.next_request();
    press(9).unwrap();
    assert_eq!(stub.next_request().path, "/releases/9");
}
