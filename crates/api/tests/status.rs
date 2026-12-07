//! `GET /status` over real `TcpStream`s on `127.0.0.1`: the Basic sign-in, the page against
//! the status read from the same fixture database, the escaping, and which requests take
//! the page's path and which keep the bearer and POST.

#[path = "support/client.rs"]
mod client;
#[path = "../../features/tests/support/clock.rs"]
mod clock;
#[path = "../../config/tests/support/setup.rs"]
mod support;

use std::net::SocketAddr;
use std::sync::Arc;

use client::{NEW_TAB, basic, bearer, fetch, get_with, post, post_with, send};
use clock::{FakeClock, START};
use config::Config;
use features::status::{self, Community, Counted, Request, Tier, Values};

const HTML: &str = "text/html; charset=utf-8";

/// A last error holding every character the page has to escape.
const HOSTILE: &str = r#"<script>alert(1)</script> "double" 'single' & more"#;

const VALUES: Values = Values {
    rating_average: 3.5,
    rating_count: 4,
    have: 10,
    want: 2,
    num_for_sale: None,
    lowest_price: None,
};

/// A server on a config written for `test`, its clock at `START`, and the config.
fn start(test: &str) -> (SocketAddr, Config) {
    let dir = support::fresh_dir("status", test);
    let (path, _) = support::write_config(&dir);
    let addr = client::serve_at(
        config::load(&path).unwrap(),
        api::LIMITS,
        Arc::new(FakeClock::new()),
    );
    (addr, config::load(&path).unwrap())
}

/// A Basic header with the token as the password, which no POST route takes.
fn basic_token() -> String {
    basic("owner", support::PLAYER_TOKEN)
}

/// The library's releases 1 to 3 (fetched, gone, never fetched) and the candidates' 10 and
/// 11 (fetched 91 days ago and so due, never fetched), release 3 failed with a hostile error,
/// and a hostile last error.
fn fixture(config: &Config) {
    let mut db = Community::open(&config.data_dir).unwrap();
    db.queue_releases(&[1, 2, 3, 4], Tier::Library).unwrap();
    db.queue_releases(&[10, 11], Tier::Ratings).unwrap();
    db.record(1, VALUES, "{}", START - 600).unwrap();
    db.record_gone(Request::release(2), START - 600).unwrap();
    for attempt in 0..10 {
        db.record_failure(Request::release(3), HOSTILE, START - 300 + attempt)
            .unwrap();
    }
    db.record(10, VALUES, "{}", START - 91 * 24 * 3600).unwrap();
    db.record_error(HOSTILE, START - 120).unwrap();
}

#[test]
fn opens_without_a_sign_in_whatever_the_browser_sends() {
    let (addr, _) = start("open");
    let wrong_basic = basic("owner", "wrong");
    for headers in [vec![], vec![wrong_basic.as_str()]] {
        let page = fetch(addr, &get_with("/status", &headers));
        assert_eq!(page.status, 200, "{headers:?}: {page:?}");
        assert_eq!(page.header("www-authenticate"), None, "{headers:?}");
        assert_eq!(page.header("content-type"), Some(HTML));
        assert_eq!(page.header("connection"), Some("close"));
        assert!(
            page.body
                .contains(r#"<meta http-equiv="refresh" content="30">"#),
            "{page:?}"
        );
        assert!(page.body.starts_with("<!doctype html>"), "{page:?}");
        assert!(!page.body.contains(support::PLAYER_TOKEN), "{page:?}");
    }
}

#[test]
fn shows_the_syncs_state_as_badges_and_its_last_error_as_an_alert() {
    let (addr, config) = start("badges");
    let page = fetch(addr, &get_with("/status", &[]));
    assert!(
        page.body.contains("<dt>Last error</dt><dd>none</dd>"),
        "{}",
        page.body
    );
    assert!(!page.body.contains("Paused"), "{}", page.body);
    assert!(!page.body.contains("class=\"alert"), "{}", page.body);
    let mut db = Community::open(&config.data_dir).unwrap();
    db.set_paused(true).unwrap();
    db.record_error("Discogs answered 502", START - 120)
        .unwrap();
    let page = fetch(addr, &get_with("/status", &[]));
    for html in [
        "<span class=\"badge badge-secondary\">Paused</span>\
         <span class=\"badge badge-secondary\">Not running</span>",
        "<div class=\"alert alert-destructive\"><strong>Last error, 2 min ago</strong>\
         <p>Discogs answered 502</p></div>",
    ] {
        assert!(page.body.contains(html), "{html}\n{}", page.body);
    }
    assert!(!page.body.contains("<dt>Last error</dt>"), "{}", page.body);
}

#[test]
fn escapes_text_from_the_database() {
    let (addr, config) = start("escaped");
    fixture(&config);
    let page = fetch(addr, &get_with("/status", &[]));
    assert_eq!(page.status, 200, "{page:?}");
    let escaped = "&lt;script&gt;alert(1)&lt;/script&gt; &quot;double&quot; &#39;single&#39; \
                   &amp; more";
    // As the failed release's error, in the list of those fetched last, and as the last
    // error.
    assert_eq!(page.body.matches(escaped).count(), 3, "{}", page.body);
    assert!(!page.body.contains("<script>"), "{}", page.body);
    assert!(!page.body.contains("'single'"), "{}", page.body);
}

#[test]
fn shows_the_counts_the_status_reads() {
    let (addr, config) = start("counts");
    fixture(&config);
    let page = fetch(addr, &get_with("/status", &[]));
    assert_eq!(page.status, 200, "{page:?}");
    let status = status::read(&config, &FakeClock::new(), &Counted::default()).unwrap();
    let progress = &status.sync.progress;
    for (name, counts) in [
        ("Library", progress.library),
        ("Candidates", progress.candidates),
    ] {
        let row = format!(
            "<tr><th>{name}</th><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            counts.queued, counts.with_values, counts.failed, counts.gone, counts.due
        );
        assert!(page.body.contains(&row), "{row}\n{}", page.body);
    }
    // The fixture's counts, so the comparison above isn't of two empty tables.
    assert!(
        page.body.contains(
            "<tr><th>Library</th><td>1</td><td>1</td><td>1</td><td>1</td><td>0</td></tr>"
        ),
        "{}",
        page.body
    );
    for line in [
        "<span class=\"badge badge-secondary\">Not running</span>".to_string(),
        format!(
            "<dt>Discogs requests in the last hour</dt><dd>{}</dd>",
            status.sync.requests
        ),
        "<dt>Time left</dt><dd>at least 3 s at 60 a minute</dd>".to_string(),
    ] {
        assert!(page.body.contains(&line), "{line}\n{}", page.body);
    }
}

#[test]
fn the_page_and_the_sync_status_share_the_counts_they_keep() {
    let (addr, config) = start("counts-kept");
    fixture(&config);
    let row = "<tr><th>Library</th><td>1</td><td>1</td><td>1</td><td>1</td><td>0</td></tr>";
    let page = fetch(addr, &get_with("/status", &[]));
    assert!(page.body.contains(row), "{}", page.body);

    // The server's clock stands still, so the counts stay the ones first counted.
    let mut db = Community::open(&config.data_dir).unwrap();
    db.queue_releases(&[5, 6], Tier::Library).unwrap();
    let page = fetch(addr, &get_with("/status", &[]));
    assert!(page.body.contains(row), "{}", page.body);
    let reply = send(addr, &post("/v1/sync/status", "{}"));
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(reply.body["sync"]["library"]["queued"], 1, "{reply:?}");
}

#[test]
fn shows_the_yield_while_a_sync_holds_the_lock() {
    let (addr, config) = start("yield");
    let db = Community::open(&config.data_dir).unwrap();
    db.set_yielding(Some(START - 300)).unwrap();
    let page = fetch(addr, &get_with("/status", &[]));
    assert!(!page.body.contains("Yielding"), "{}", page.body);
    let _lock = Community::lock(&config.data_dir).unwrap();
    let page = fetch(addr, &get_with("/status", &[]));
    assert!(
        page.body
            .contains("<span class=\"badge badge-on\">Running</span>")
            && page
                .body
                .contains("<dt>Yielding to another client</dt><dd>for 5 min</dd>"),
        "{}",
        page.body
    );
}

#[test]
fn every_other_request_keeps_post_and_the_bearer() {
    let (addr, _) = start("others");
    // POST to the page's path is a POST route like any other: the bearer first, then no
    // route.
    let reply = send(addr, &post_with("/status", &[], "{}"));
    assert_eq!(reply.status, 401, "{reply:?}");
    assert_eq!(reply.header("www-authenticate"), Some("Bearer"));
    assert_eq!(send(addr, &post("/status", "{}")).status, 404);
    let reply = send(addr, &post_with("/v1/ping", &[&basic_token()], "{}"));
    assert_eq!(reply.status, 401, "{reply:?}");
    // A GET of any other path, a query string included, is refused before any sign-in.
    for (path, header) in [
        ("/v1/ping", bearer()),
        ("/v1/ping", basic_token()),
        ("/status?x=1", basic_token()),
        ("/status/", basic_token()),
        ("/", basic_token()),
    ] {
        let reply = send(addr, &get_with(path, &[&header]));
        assert_eq!(reply.status, 405, "{path}: {reply:?}");
        assert_eq!(reply.code(), "method_not_allowed");
        assert_eq!(reply.header("allow"), Some("POST"));
    }
    // The page's own path is allowed GET only, for the methods that aren't it.
    for method in ["HEAD", "PUT", "DELETE"] {
        let raw = format!("{method} /status HTTP/1.1\r\nHost: test\r\n\r\n");
        let reply = send(addr, raw.as_bytes());
        assert_eq!(reply.status, 405, "{method}: {reply:?}");
        assert_eq!(reply.header("allow"), Some("GET"), "{method}");
    }
    // A GET has no body.
    let with_body = get_with("/status", &["Content-Length: 2"]);
    let reply = send(addr, &[with_body, b"{}".to_vec()].concat());
    assert_eq!(reply.status, 400, "{reply:?}");
    assert_eq!(reply.code(), "bad_request");
}

#[test]
fn the_page_on_a_missing_database_creates_nothing() {
    let (addr, config) = start("missing");
    let before = support::files(&config.data_dir);
    let page = fetch(addr, &get_with("/status", &[]));
    assert_eq!(page.status, 200, "{page:?}");
    assert!(
        page.body.contains(
            "<tr><th>Library</th><td>0</td><td>0</td><td>0</td><td>0</td><td>0</td></tr>"
        ),
        "{}",
        page.body
    );
    assert!(!page.body.contains("another version"), "{}", page.body);
    assert_eq!(support::files(&config.data_dir), before);
}

#[test]
fn the_page_on_a_database_of_another_shape_leaves_it_and_says_so() {
    let (addr, config) = start("other-shape");
    let file = config.data_dir.join("community.sqlite");
    let old = include_bytes!("../../features/tests/fixtures/previous-schema.sqlite");
    std::fs::write(&file, old).unwrap();
    let before = support::files(&config.data_dir);
    let page = fetch(addr, &get_with("/status", &[]));
    assert_eq!(page.status, 200, "{page:?}");
    assert!(
        page.body
            .contains("<dt>Database</dt><dd>its tables are from another version"),
        "{}",
        page.body
    );
    assert_eq!(std::fs::read(&file).unwrap(), old);
    assert_eq!(support::files(&config.data_dir), before);
}

#[test]
fn a_get_may_say_its_body_is_empty_but_not_that_it_has_one() {
    let (addr, _) = start("content-length");
    for length in ["Content-Length: 0", "Content-Length: 00"] {
        let page = fetch(addr, &get_with("/status", &[length]));
        assert_eq!(page.status, 200, "{length}: {page:?}");
    }
    for header in [
        "Content-Length: 1",
        "Content-Length: +0",
        "Content-Length: ",
        "Content-Length: 0x0",
        "Transfer-Encoding: chunked",
    ] {
        let reply = send(addr, &get_with("/status", &[header]));
        assert_eq!(reply.status, 400, "{header}: {reply:?}");
        assert_eq!(reply.code(), "bad_request", "{header}");
    }
    // Two lengths that are both zero still say there is no body.
    let both = get_with("/status", &["Content-Length: 0", "Content-Length: 0"]);
    assert_eq!(fetch(addr, &both).status, 200);
}

#[test]
fn the_page_is_not_cached() {
    let (addr, _) = start("no-store");
    let page = fetch(addr, &get_with("/status", &[]));
    assert_eq!(page.status, 200);
    assert_eq!(page.header("cache-control"), Some("no-store"));
}

/// A server on a config written for `test` with `[dumps]` pointing at `dumps` (or at a
/// copy of the sources crate's fixture set when `None`), and the config.
fn start_with_dumps(test: &str, dumps: Option<&str>) -> (SocketAddr, Config) {
    let dir = support::fresh_dir("status", test);
    let (path, _) = support::write_config(&dir);
    let folder = if let Some(name) = dumps {
        dir.join(name)
    } else {
        let folder = dir.join("discogs");
        std::fs::create_dir_all(&folder).unwrap();
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../sources/tests/fixtures/dumps");
        for entry in std::fs::read_dir(fixtures).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), folder.join(entry.file_name())).unwrap();
        }
        folder
    };
    let config_text = std::fs::read_to_string(&path).unwrap()
        + &format!("[dumps]\ndir = \"{}\"\n", folder.display());
    std::fs::write(&path, config_text).unwrap();
    let addr = client::serve_at(
        config::load(&path).unwrap(),
        api::LIMITS,
        Arc::new(FakeClock::new()),
    );
    (addr, config::load(&path).unwrap())
}

#[test]
fn shows_the_catalog_and_each_dumps_counts() {
    let (addr, config) = start_with_dumps("dumps", None);
    features::import::run(&config, &FakeClock::new(), 100, &mut |_| {}).unwrap();
    let page = fetch(addr, &get_with("/status", &[]));
    assert_eq!(page.status, 200, "{page:?}");
    assert!(
        page.body.contains("<section class=\"card\" id=\"dumps\">")
            && page.body.contains("<h2>Dumps and import</h2>"),
        "{}",
        page.body
    );
    for line in [
        "<dt>Newest complete set</dt><dd>20000101</dd>",
        "<dt>Fetch or import running</dt><dd>no</dd>",
        "<dt>Catalog</dt><dd>the set of 20000101, swapped in under a minute ago</dd>",
        "<tr><th>releases</th><td>12 in the catalog</td></tr>",
    ] {
        assert!(page.body.contains(line), "{line}\n{}", page.body);
    }
    let status = status::read(&config, &FakeClock::new(), &Counted::default()).unwrap();
    for row in status.dumps.rows() {
        let html = format!("<tr><th>{}</th><td>{}</td></tr>", row.dump, row.counts());
        assert!(page.body.contains(&html), "{html}\n{}", page.body);
    }
}

#[test]
fn shows_the_scores_in_use() {
    let (addr, config) = start_with_dumps("scores", None);
    let page = fetch(addr, &get_with("/status", &[]));
    assert!(
        page.body.contains(
            "<h2>Scores</h2><p>The library's recommendation list.</p></div>\n\
             <div class=\"card-actions\"></div>\n</div>\n<dl>\n<dt>List</dt><dd>none yet</dd>"
        ),
        "{}",
        page.body
    );
    let clock = FakeClock::new();
    features::import::run(&config, &clock, 100, &mut |_| {}).unwrap();
    let profile = features::profile::parse(
        br#"{"albums": [{"key": "1", "artist": "Someone Else", "title": "Album 2001",
            "track_count": 1, "durations": [60], "catalog_numbers": [], "barcodes": [],
            "discogs_release_id": 2001, "plays": 3, "loved": 0, "last_played": null,
            "skips": 0}]}"#,
    )
    .unwrap();
    features::profile::keep(
        &profile,
        &config.data_dir,
        std::time::SystemTime::UNIX_EPOCH,
    )
    .unwrap();
    // The same album played twice more, a day later.
    let played = String::from_utf8(serde_json::to_vec(&profile).unwrap())
        .unwrap()
        .replace("\"plays\":3", "\"plays\":5");
    features::profile::keep(
        &features::profile::parse(played.as_bytes()).unwrap(),
        &config.data_dir,
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_hours(24),
    )
    .unwrap();
    let Ok(features::rescore::Summary::Built(computed)) =
        features::rescore::run(&config, &clock, &mut |_| {})
    else {
        panic!("not built");
    };
    let page = fetch(addr, &get_with("/status", &[]));
    for line in [
        format!(
            "<dt>List</dt><dd>the set of 20000101 and 1 seeds, computed under a minute ago: \
             {} candidates</dd>",
            computed.candidates
        ),
        "<dt>Rebuilding</dt><dd>no</dd>".to_string(),
        "<dt>History of plays</dt><dd>1 day, 1 album</dd>".to_string(),
    ] {
        assert!(page.body.contains(&line), "{line}\n{}", page.body);
    }
}

#[test]
fn a_dumps_folder_that_cant_be_read_is_shown_escaped() {
    let (addr, _) = start_with_dumps("dumps-missing", Some("<b>nas</b> & 'x'"));
    let page = fetch(addr, &get_with("/status", &[]));
    assert_eq!(page.status, 200, "{page:?}");
    assert!(
        page.body
            .contains("&lt;b&gt;nas&lt;/b&gt; &amp; &#39;x&#39;"),
        "{}",
        page.body
    );
    assert!(!page.body.contains("<b>nas"), "{}", page.body);
    assert!(
        page.body.contains("<dt>Catalog</dt><dd>none yet</dd>"),
        "{}",
        page.body
    );
}

#[test]
fn a_catalog_that_cant_be_read_is_shown_and_the_page_still_answers() {
    let (addr, config) = start("unreadable-catalog");
    fixture(&config);
    std::fs::write(config.data_dir.join("catalog.sqlite"), vec![0xA5; 8192]).unwrap();
    let page = fetch(addr, &get_with("/status", &[]));
    assert_eq!(page.status, 200, "{page:?}");
    assert!(
        page.body
            .contains("<section class=\"card\" id=\"community-sync\">"),
        "{}",
        page.body
    );
    assert!(
        page.body
            .contains("<dt>Catalog</dt><dd>can&#39;t be read: "),
        "{}",
        page.body
    );
}

#[test]
fn shows_each_tier_what_is_next_and_what_was_fetched_last() {
    let (addr, config) = start("queue");
    let mut db = Community::open(&config.data_dir).unwrap();
    db.queue_releases(&[30], Tier::Ratings).unwrap();
    db.queue_releases(&[20], Tier::Asked).unwrap();
    db.queue_releases(&[1, 2], Tier::Library).unwrap();
    let reply = r#"{"artists_sort": "<Band>", "title": "Album"}"#;
    db.record(1, VALUES, reply, START - 60).unwrap();
    let page = fetch(addr, &get_with("/status", &[])).body;
    for row in [
        "<tr><th>library</th><td>1</td></tr>",
        "<tr><th>asked lists</th><td>1</td></tr>",
        "<tr><th>sweep: artists</th><td>0</td></tr>",
        "<tr><th>ratings</th><td>1</td></tr>",
    ] {
        assert!(page.contains(row), "{row}\n{page}");
    }
    let next = |id: u64| {
        page.find(&format!(
            "<li><span><a href=\"https://www.discogs.com/release/{id}\" {NEW_TAB}>"
        ))
        .unwrap_or_else(|| panic!("release {id} isn't next\n{page}"))
    };
    assert!(next(2) < next(20) && next(20) < next(30), "{page}");
    // A link to Discogs leaves the service, so it opens in a new tab.
    let fetched = format!(
        "<a href=\"https://www.discogs.com/release/1\" {NEW_TAB}>release 1</a>: &lt;Band&gt; \
         – Album</span><span class=\"meta\">rated 3.50 by 4, 10 own it, library, "
    );
    assert!(page.contains(&fetched), "{page}");
}
