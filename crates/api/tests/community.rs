//! `POST /v1/community` over real `TcpStream`s on `127.0.0.1`, against a community database
//! written through the store: each release id's values, or why it has none, and its master's
//! rating, as docs/api.md writes them.

#[path = "support/client.rs"]
mod client;
#[path = "../../features/tests/support/clock.rs"]
mod clock;
#[path = "../../config/tests/support/setup.rs"]
mod support;

use std::fs;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use client::{Reply, post, send};
use clock::FakeClock;
use features::import;
use features::status::{Community, Listed, ListedKind, Request, RequestKind, Tier, Values};
use serde_json::{Value, json};

const VALUES: Values = Values {
    rating_average: 4.25,
    rating_count: 87,
    have: 1203,
    want: 340,
    num_for_sale: Some(12),
    lowest_price: None,
};

/// A server on a config written for `test`, and its data directory.
fn server(test: &str) -> (SocketAddr, PathBuf) {
    let dir = support::fresh_dir("community", test);
    let (path, data_dir) = support::write_config(&dir);
    (
        client::serve(config::load(&path).unwrap(), api::LIMITS),
        data_dir,
    )
}

fn community(addr: SocketAddr, body: &Value) -> Reply {
    send(addr, &post("/v1/community", &body.to_string()))
}

fn ok(addr: SocketAddr, body: &Value) -> Value {
    let reply = community(addr, body);
    assert_eq!(
        (reply.status, &reply.body["ok"]),
        (200, &json!(true)),
        "{reply:?}"
    );
    reply.body
}

fn bad_request(addr: SocketAddr, body: &Value) {
    let reply = community(addr, body);
    assert_eq!((reply.status, reply.code()), (400, "bad_request"), "{body}");
}

#[test]
fn answers_each_release_with_its_values_or_why_it_has_none() {
    let (addr, data_dir) = server("each");
    let mut db = Community::open(&data_dir).unwrap();
    db.queue_releases(&[1, 2, 3, 4, 5], Tier::Library).unwrap();
    db.record(1, VALUES, "{}", 1_794_060_000).unwrap();
    db.record_gone(Request::release(2), 1_794_060_100).unwrap();
    db.record(3, VALUES, "{}", 1_794_060_200).unwrap();
    for attempt in 0..10 {
        db.record_failure(
            Request::release(3),
            "a release problem",
            1_794_070_000 + attempt,
        )
        .unwrap();
        db.record_failure(
            Request::release(4),
            "a release problem",
            1_794_080_000 + attempt,
        )
        .unwrap();
    }
    let values = json!({"rating_average": 4.25, "rating_count": 87, "have": 1203,
                        "want": 340, "num_for_sale": 12, "lowest_price": null});
    // A repeated id is answered once, where it first came. With no catalog no release has
    // a master.
    let body = ok(addr, &json!({"release_ids": [1, 2, 3, 4, 5, 6, 1]}));
    assert_eq!(
        body,
        json!({"ok": true, "releases": [
            {"release_id": 1, "status": "fetched", "checked_at": 1_794_060_000, "values": values,
             "master": null},
            {"release_id": 2, "status": "gone", "checked_at": 1_794_060_100, "values": null,
             "master": null},
            {"release_id": 3, "status": "failed", "checked_at": 1_794_070_009, "values": values,
             "master": null},
            {"release_id": 4, "status": "failed", "checked_at": 1_794_080_009, "values": null,
             "master": null},
            {"release_id": 5, "status": "queued", "checked_at": null, "values": null,
             "master": null},
            {"release_id": 6, "status": "not_queued", "checked_at": null, "values": null,
             "master": null},
        ]})
    );
    assert_eq!(ok(addr, &json!({"release_ids": []}))["releases"], json!([]));
}

/// A server for `test` with the sources crate's fixture set imported, and its data
/// directory. Master 100 has releases 1001 and 1002; 1003 has no master.
fn server_with_catalog(test: &str) -> (SocketAddr, PathBuf) {
    let dir = support::fresh_dir("community", test);
    let (path, data_dir) = support::write_config(&dir);
    let dumps = dir.join("discogs");
    fs::create_dir_all(&dumps).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sources/tests/fixtures/dumps");
    for entry in fs::read_dir(fixtures).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), dumps.join(entry.file_name())).unwrap();
    }
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(format!("[dumps]\ndir = \"{}\"\n", dumps.display()).as_bytes())
        .unwrap();
    let config = config::load(&path).unwrap();
    import::run(&config, &FakeClock::new(), import::BATCH, &mut |_| {}).unwrap();
    (client::serve(config, api::LIMITS), data_dir)
}

/// A release's values with `rating_count` votes averaging `rating_average`.
const fn rated(rating_average: f64, rating_count: u64) -> Values {
    Values {
        rating_average,
        rating_count,
        ..VALUES
    }
}

#[test]
fn a_release_s_master_rating_is_its_own_until_the_versions_are_listed_then_their_mean() {
    let (addr, data_dir) = server_with_catalog("master");
    let mut db = Community::open(&data_dir).unwrap();
    db.queue_releases(&[1001, 1002, 1003], Tier::Library)
        .unwrap();
    let master = |body: &Value, row: usize| body["releases"][row]["master"].clone();
    // Nothing fetched yet; 1003 has no master and 4242 isn't in the catalog.
    let body = ok(addr, &json!({"release_ids": [1001, 1003, 4242]}));
    let nothing = json!({"master_id": 100, "rating_average": null, "rating_count": null,
                         "versions_rated": 0, "versions_chosen": null});
    assert_eq!(master(&body, 0), nothing);
    assert_eq!(master(&body, 1), Value::Null);
    assert_eq!(master(&body, 2), Value::Null);
    // Before the versions are listed, each release's own values; no votes count as none.
    db.record(1001, VALUES, "{}", 1_794_060_000).unwrap();
    db.record(1002, rated(0.0, 0), "{}", 1_794_060_000).unwrap();
    let body = ok(addr, &json!({"release_ids": [1001, 1002]}));
    assert_eq!(
        master(&body, 0),
        json!({"master_id": 100, "rating_average": 4.25, "rating_count": 87,
               "versions_rated": 1, "versions_chosen": null})
    );
    assert_eq!(master(&body, 1), nothing);
    // Listed, the vote-weighted mean of the versions with votes, for each release of it.
    let versions = Request {
        kind: RequestKind::MasterVersions,
        id: 100,
        page: 1,
    };
    let rows = [1001, 1002, 1004].map(|id| Listed {
        kind: ListedKind::Release,
        id,
        have: 10,
        want: 0,
    });
    db.queue(&[(versions, 0.0)], Tier::Library).unwrap();
    db.record_list(
        versions,
        &rows,
        r#"{"pagination": {"pages": 1}, "versions": []}"#,
        None,
        1_794_060_000,
    )
    .unwrap();
    db.queue_releases(&[1004], Tier::Library).unwrap();
    db.record(1004, rated(3.0, 13), "{}", 1_794_060_000)
        .unwrap();
    let body = ok(addr, &json!({"release_ids": [1001, 1002]}));
    let mean = json!({"master_id": 100, "rating_average": 4.0875, "rating_count": 100,
                      "versions_rated": 2, "versions_chosen": 3});
    assert_eq!((master(&body, 0), master(&body, 1)), (mean.clone(), mean));
}

#[test]
fn reads_no_database_yet_as_nothing_queued_and_creates_none() {
    let (addr, data_dir) = server("missing");
    let body = ok(addr, &json!({"release_ids": [4242]}));
    assert_eq!(body["releases"][0]["status"], "not_queued", "{body}");
    assert_eq!(support::files(&data_dir), Vec::<String>::new());
}

#[test]
fn refuses_a_list_outside_the_contract() {
    let (addr, _) = server("refuses");
    let most: Vec<u64> = (1..=1000).collect();
    let body = ok(addr, &json!({"release_ids": most}));
    assert_eq!(body["releases"].as_array().unwrap().len(), 1000);
    let over: Vec<u64> = (1..=1001).collect();
    for body in [
        json!({"release_ids": over}),
        json!({}),
        json!({"release_ids": [1], "extra": true}),
        json!({"release_ids": 1}),
        json!({"release_ids": [0]}),
        json!({"release_ids": [-1]}),
        json!({"release_ids": ["1"]}),
        json!({"release_ids": [1.5]}),
        json!({"release_ids": [9_223_372_036_854_775_808_u64]}),
    ] {
        bad_request(addr, &body);
    }
}

#[test]
fn a_database_of_another_shape_is_a_500_and_is_left_alone() {
    let (addr, data_dir) = server("other-shape");
    let file = data_dir.join("community.sqlite");
    let old = include_bytes!("../../features/tests/fixtures/previous-schema.sqlite");
    std::fs::write(&file, old).unwrap();
    let before = support::files(&data_dir);
    let reply = community(addr, &json!({"release_ids": [1]}));
    assert_eq!((reply.status, reply.code()), (500, "internal"), "{reply:?}");
    let message = reply.body["error"]["message"].as_str().unwrap();
    assert!(message.contains("another version"), "{message}");
    assert_eq!(std::fs::read(&file).unwrap(), old);
    assert_eq!(support::files(&data_dir), before);
}
