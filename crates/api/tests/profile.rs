//! `POST /v1/profile` over real `TcpStream`s on `127.0.0.1`: the body `profile load` reads,
//! kept and queued for the community sync the same way, and the refusals docs/api.md lists.

#[path = "support/client.rs"]
mod client;
#[path = "../../features/tests/support/clock.rs"]
mod clock;
#[path = "../../config/tests/support/setup.rs"]
mod support;

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use client::{Reply, post, post_with, send};
use clock::{FakeClock, START};
use features::clock::SystemClock;
use features::lately;
use features::profile;
use features::rescore::Requests;
use features::status::{Community, Request};
use serde_json::{Value, json};

const PATH: &str = "/v1/profile";

/// The profile `profile load` reads in the features tests: three albums, two with ids.
fn fixture() -> String {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../features/tests/fixtures/profile.json");
    fs::read_to_string(path).unwrap()
}

/// A server on a config written for `test`, and its data directory.
fn server(test: &str) -> (SocketAddr, PathBuf) {
    let dir = support::fresh_dir("profile", test);
    let (path, data_dir) = support::write_config(&dir);
    (
        client::serve(config::load(&path).unwrap(), api::LIMITS),
        data_dir,
    )
}

fn profile(addr: SocketAddr, body: &str) -> Reply {
    send(addr, &post(PATH, body))
}

fn bad_request(reply: &Reply) -> &str {
    assert_eq!(reply.status, 400, "{reply:?}");
    assert_eq!(reply.code(), "bad_request");
    reply.body["error"]["message"].as_str().unwrap()
}

#[test]
fn keeps_and_queues_the_profile_as_profile_load_does() {
    let (addr, data_dir) = server("queues");
    let reply = profile(addr, &fixture());
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(
        reply.body,
        json!({"ok": true, "albums": 3, "with_release_id": 2, "queued": 2})
    );
    let db = Community::open(&data_dir).unwrap();
    assert_eq!(db.next_due(0).unwrap(), Some(Request::release(4242)));
    assert_eq!(db.progress(0).unwrap().library.queued, 2);
    assert_eq!(
        profile::kept(&data_dir).unwrap(),
        Some(profile::parse(fixture().as_bytes()).unwrap())
    );
    // Sent again, nothing is new.
    let again = profile(addr, &fixture());
    assert_eq!(again.body["queued"], 0, "{again:?}");
}

#[test]
fn refuses_a_profile_outside_the_contract_naming_the_field() {
    let (addr, data_dir) = server("refuses");
    let valid = fixture();
    let message = bad_request(&profile(addr, &valid.replace("\"plays\": 31,", ""))).to_string();
    assert!(message.contains("plays"), "{message}");
    let message = bad_request(&profile(
        addr,
        &valid.replace("\"loved\": 1,", "\"lovd\": 1,"),
    ))
    .to_string();
    assert!(message.contains("lovd"), "{message}");
    let message = bad_request(&profile(addr, &valid.replace("4243", "0"))).to_string();
    assert!(message.contains("albums[2]"), "{message}");
    let message = bad_request(&profile(
        addr,
        &valid.replace("\"rating\": 4", "\"rating\": 6"),
    ))
    .to_string();
    assert!(message.contains("albums[0]"), "{message}");
    bad_request(&profile(addr, "[]"));
    bad_request(&profile(addr, &valid[..valid.len() / 2]));
    // A refused profile queues nothing and isn't kept.
    let db = Community::open(&data_dir).unwrap();
    assert_eq!(db.next_due(0).unwrap(), None);
    assert!(profile::kept(&data_dir).unwrap().is_none());
}

/// A profile of `albums` albums, each with its own release id from 1.
fn library(albums: usize) -> String {
    let albums: Vec<Value> = (1..=albums)
        .map(|id| {
            json!({
                "key": format!("a{id}"),
                "artist": "Made-Up Artist", "title": format!("Made-Up Album {id}"),
                "track_count": 2, "durations": [245, 750], "catalog_numbers": ["MU 001"],
                "barcodes": ["012345678905"], "discogs_release_id": id, "plays": 31,
                "loved": 1, "rating": 4, "last_played": null, "skips": 0
            })
        })
        .collect();
    json!({"albums": albums}).to_string()
}

#[test]
fn takes_a_profile_larger_than_the_other_routes_take() {
    let (addr, _) = server("large");
    let body = library(2000);
    assert!(body.len() > api::LIMITS.max_body, "{}", body.len());
    let reply = profile(addr, &body);
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(reply.body["queued"], 2000);
    // The larger cap is the profile's alone.
    let padded = format!("{{{}}}", " ".repeat(body.len()));
    let reply = send(addr, &post("/v1/ping", &padded));
    assert_eq!(
        (reply.status, reply.code()),
        (400, "too_large"),
        "{reply:?}"
    );
}

#[test]
fn refuses_a_profile_over_its_cap_and_a_large_one_without_the_token() {
    let (addr, _) = server("over");
    let token = client::bearer();
    let over = format!(
        "POST {PATH} HTTP/1.1\r\n{token}\r\nContent-Length: {}\r\n\r\n",
        api::LIMITS.max_profile_body + 1
    );
    let reply = send(addr, over.as_bytes());
    assert_eq!(
        (reply.status, reply.code()),
        (400, "too_large"),
        "{reply:?}"
    );
    // Without the token, a body larger than the other routes take isn't read.
    let large = format!(
        "POST {PATH} HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
        api::LIMITS.max_body + 1
    );
    let reply = send(addr, large.as_bytes());
    assert_eq!(
        (reply.status, reply.code()),
        (401, "unauthorized"),
        "{reply:?}"
    );
    let reply = send(
        addr,
        &post_with(PATH, &["Authorization: Bearer wrong"], "{}"),
    );
    assert_eq!(reply.status, 401, "{reply:?}");
}

#[test]
fn a_profile_kept_asks_for_the_scores_rebuild_and_a_refused_one_does_not() {
    let dir = support::fresh_dir("profile", "rescore");
    let (path, _) = support::write_config(&dir);
    let rescore = Requests::default();
    let addr = client::serve_with(
        config::load(&path).unwrap(),
        api::LIMITS,
        Arc::new(SystemClock),
        rescore.clone(),
    );
    bad_request(&profile(addr, "[]"));
    assert!(!rescore.pending());
    let reply = profile(addr, &fixture());
    // The reply is the one it was before the scores: the player decodes it strictly.
    assert_eq!(
        reply.body,
        json!({"ok": true, "albums": 3, "with_release_id": 2, "queued": 2})
    );
    assert!(rescore.pending());
}

#[test]
fn a_profile_whose_queueing_fails_is_not_kept_and_asks_for_no_rebuild() {
    let dir = support::fresh_dir("profile", "queue-fails");
    let (path, data_dir) = support::write_config(&dir);
    // A directory where the community database's file goes, so it can't be opened.
    fs::create_dir(data_dir.join("community.sqlite")).unwrap();
    let rescore = Requests::default();
    let addr = client::serve_with(
        config::load(&path).unwrap(),
        api::LIMITS,
        Arc::new(SystemClock),
        rescore.clone(),
    );
    let reply = profile(addr, &fixture());
    assert_eq!(reply.status, 500, "{reply:?}");
    assert!(profile::kept(&data_dir).unwrap().is_none());
    assert!(!rescore.pending());
}

#[test]
fn a_profile_kept_adds_its_plays_since_the_one_before_on_the_server_s_day() {
    let dir = support::fresh_dir("profile", "history");
    let (path, data_dir) = support::write_config(&dir);
    let addr = client::serve_at(
        config::load(&path).unwrap(),
        api::LIMITS,
        Arc::new(FakeClock::new()),
    );
    let first = fixture();
    assert_eq!(profile(addr, &first).status, 200);
    let played = first.replace("\"plays\": 31,", "\"plays\": 40,");
    assert_eq!(profile(addr, &played).status, 200);
    // The fixture's albums were last played months before the server's day, so only the
    // rise counts: 9 plays of 2 tracks today.
    let kept = profile::kept(&data_dir).unwrap().unwrap();
    let played: Vec<(&str, f64)> = lately::read(&data_dir, &kept, START)
        .unwrap()
        .iter()
        .map(|played| (played.album.key.as_str(), played.listens))
        .collect();
    assert_eq!(played, [("a812", 4.5)]);
}
