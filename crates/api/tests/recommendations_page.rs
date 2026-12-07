//! `GET /status/recommendations` and its sections' pages over real `TcpStream`s on
//! `127.0.0.1`, against the sources crate's fixture set imported and scored as `profile load`
//! scores it: the stored list's albums, each linked to Discogs, in the order
//! `POST /v1/recommendations` gives them; the overview's heads of the sections and the
//! sub-tabs; the escaping; the states with no list; and which requests take the pages' paths.
//! The budget is measured on ADR 0022's generated set.

#[path = "support/client.rs"]
mod client;
#[path = "../../features/tests/support/clock.rs"]
mod clock;
#[path = "../../features/tests/support/generated.rs"]
mod generated;
#[path = "../../sources/tests/support/stub.rs"]
mod stub;
#[path = "../../config/tests/support/setup.rs"]
mod support;

use std::fs;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use client::{NEW_TAB, Page, bearer, fetch, get_with, post, post_with, send};
use clock::{FakeClock, START};
use config::Config;
use features::clock::Clock as _;
use features::download::{Downloads, NewJob, Policy, Release, Source, Track};
use features::import;
use features::list::{Filter, List, Of, SeedSlots};
use features::profile::{self, Album, Profile};
use features::rescore::{self, Requests};
use features::sort::Sort;
use features::status::{Community, Tier, Values};
use features::today;
use serde_json::json;
use stub::Stub;

const PATH: &str = "/status/recommendations";
const LATELY: &str = "/status/recommendations/lately";
const TODAY: &str = "/status/recommendations/today";
const RECOMMENDED: &str = "/status/recommendations/recommended";
const MISSING: &str = "/status/recommendations/missing";

/// The overview and each section's page, in the sub-tabs' order, with their names there.
const PAGES: [(&str, &str); 5] = [
    (PATH, "Overview"),
    (LATELY, "Lately"),
    (TODAY, "Today"),
    (RECOMMENDED, "Recommended"),
    (MISSING, "Missing"),
];

/// How many of each section's albums the overview shows.
const HEAD: usize = 5;
const HTML: &str = "text/html; charset=utf-8";

/// A title holding every character the page has to escape.
const HOSTILE: &str = r#"<script>alert(1)</script> "double" 'single' & more"#;

/// A config for `test` with the fixture set in its dumps folder, and its file's path. With
/// `title`, release 2003's title is rewritten to it in a copy of the releases dump, and the
/// set's CHECKSUM to match.
fn config_file(test: &str, title: Option<&str>) -> PathBuf {
    let dir = support::fresh_dir("recommendations-page", test);
    let (path, _) = support::write_config(&dir);
    let dumps = dir.join("discogs");
    fs::create_dir_all(&dumps).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sources/tests/fixtures/dumps");
    for entry in fs::read_dir(fixtures).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), dumps.join(entry.file_name())).unwrap();
    }
    if let Some(title) = title {
        retitle(&dumps, title);
    }
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(format!("[dumps]\ndir = \"{}\"\n", dumps.display()).as_bytes())
        .unwrap();
    path
}

/// Rewrites release 2003's title in the releases dump in `dumps` to `title`, through the
/// system's `gzip` and `shasum`, as the generated set is written: the tests have neither.
fn retitle(dumps: &Path, title: &str) {
    let name = "discogs_20000101_releases.xml.gz";
    let file = dumps.join(name);
    let xml = Command::new("gzip").arg("-dc").arg(&file).output().unwrap();
    assert!(xml.status.success());
    let xml = String::from_utf8(xml.stdout).unwrap();
    let escaped = title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;");
    let old = "<title>Produced Album</title>";
    assert_eq!(xml.matches(old).count(), 1);
    let xml = xml.replace(old, &format!("<title>{escaped}</title>"));
    let mut gzip = Command::new("gzip")
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(fs::File::create(&file).unwrap())
        .spawn()
        .unwrap();
    gzip.stdin
        .take()
        .unwrap()
        .write_all(xml.as_bytes())
        .unwrap();
    assert!(gzip.wait().unwrap().success());
    let sum = Command::new("shasum")
        .args(["-a", "256"])
        .arg(&file)
        .output()
        .unwrap();
    let sum = String::from_utf8(sum.stdout).unwrap();
    let checksum = dumps.join("discogs_20000101_CHECKSUM.txt");
    let lines: String = fs::read_to_string(&checksum)
        .unwrap()
        .lines()
        .map(|line| {
            if line.ends_with(name) {
                format!("{}  {name}\n", &sum[..64])
            } else {
                format!("{line}\n")
            }
        })
        .collect();
    fs::write(checksum, lines).unwrap();
}

/// A library album of one track by `artist`, titled `title`, tagged with `release_id`.
fn album(artist: &str, title: &str, release_id: u64) -> Album {
    Album {
        artist: artist.to_string(),
        title: title.to_string(),
        track_count: 1,
        durations: vec![180],
        catalog_numbers: Vec::new(),
        barcodes: Vec::new(),
        discogs_release_id: Some(release_id),
        plays: 3,
        loved: 0,
        rating: None,
        key: format!("{release_id}"),
        last_played: None,
        skips: 0,
    }
}

/// Cora Seed's 2001 and Ann Example's 1003, the seeds of the features tests, each last played
/// days before the clock's start, so they are the lately list's seeds too.
fn seeds() -> Profile {
    let played = |days: i64, album: Album| Album {
        last_played: Some(START - days * 86_400),
        ..album
    };
    Profile {
        albums: vec![
            played(3, album("Cora Seed", "Seed Album", 2001)),
            played(10, album("Ann Example", "Untitled", 1003)),
        ],
    }
}

/// How far a test's setup goes.
#[derive(PartialEq, PartialOrd)]
enum Setup {
    /// A config and nothing else.
    Nothing,
    /// The fixture set imported.
    Catalog,
    /// And the seeds kept as the profile.
    Profile,
    /// And the whole library's list scored.
    Scored,
}

/// A server for `test` set up as far as `setup`, its clock, and its config.
fn server(test: &str, setup: &Setup, title: Option<&str>) -> (SocketAddr, Arc<FakeClock>, Config) {
    let path = config_file(test, title);
    let config = config::load(&path).unwrap();
    if *setup >= Setup::Catalog {
        import::run(&config, &FakeClock::new(), import::BATCH, &mut |_| {}).unwrap();
    }
    if *setup >= Setup::Profile {
        profile::keep(
            &seeds(),
            &config.data_dir,
            std::time::SystemTime::UNIX_EPOCH,
        )
        .unwrap();
    }
    if *setup >= Setup::Scored {
        rescore::run(&config, &FakeClock::new(), &mut |_| {}).unwrap();
    }
    let clock = Arc::new(FakeClock::new());
    let addr = client::serve_slots(
        config,
        api::LIMITS,
        clock.clone(),
        Requests::default(),
        SeedSlots::new(api::SEED_REQUESTS),
    );
    (addr, clock, config::load(&path).unwrap())
}

/// The page at `path`, which must be a 200.
fn page(addr: SocketAddr, path: &str) -> String {
    let page = fetch(addr, &get_with(path, &[]));
    assert_eq!(page.status, 200, "{path}: {page:?}");
    assert_eq!(page.header("content-type"), Some(HTML));
    assert_eq!(page.header("cache-control"), Some("no-store"));
    page.body
}

/// The card `id` of `page`, from its start to its end.
fn card<'a>(page: &'a str, id: &str) -> &'a str {
    let start = page
        .find(&format!("<section class=\"card\" id=\"{id}\">"))
        .unwrap_or_else(|| panic!("no card {id}\n{page}"));
    let end = start + page[start..].find("</section>").unwrap();
    &page[start..end]
}

/// The cards of `page`, by id, in order.
fn cards(page: &str) -> Vec<&str> {
    page.split("<section class=\"card\" id=\"")
        .skip(1)
        .map(|rest| rest.split_once('"').unwrap().0)
        .collect()
}

/// The links of `page`'s sub-tabs, in order, as (path, name, marked as the page open).
fn sub_tabs(page: &str) -> Vec<(String, String, bool)> {
    let start = page
        .find("<nav class=\"subtabs\"")
        .unwrap_or_else(|| panic!("no sub-tabs\n{page}"));
    let nav = &page[start..start + page[start..].find("</nav>").unwrap()];
    nav.split("<a href=\"")
        .skip(1)
        .map(|rest| {
            let (path, rest) = rest.split_once('"').unwrap();
            let (attributes, rest) = rest.split_once('>').unwrap();
            let (name, _) = rest.split_once("</a>").unwrap();
            // The pages' own navigation stays in the tab.
            assert!(!attributes.contains("target"), "{nav}");
            let current = match attributes {
                "" => false,
                " aria-current=\"page\"" => true,
                other => panic!("{other}\n{nav}"),
            };
            (path.to_string(), name.to_string(), current)
        })
        .collect()
}

/// The Discogs links in `html`, in order, as (kind, id).
fn links(html: &str) -> Vec<(String, u64)> {
    html.split("<a href=\"https://www.discogs.com/")
        .skip(1)
        .map(|rest| {
            let (path, _) = rest.split_once('"').unwrap();
            let (kind, id) = path.split_once('/').unwrap();
            (kind.to_string(), id.parse().unwrap())
        })
        .collect()
}

/// The kinds and ids of the library list's albums by `POST /v1/recommendations`, with
/// `missing` and at most `limit`.
fn listed(addr: SocketAddr, missing: bool, limit: usize) -> Vec<(String, u64)> {
    let body = json!({"list": "library", "show": "albums", "missing": missing, "limit": limit});
    let reply = send(addr, &post("/v1/recommendations", &body.to_string()));
    assert_eq!(reply.body["ok"], true, "{reply:?}");
    reply.body["albums"]
        .as_array()
        .unwrap()
        .iter()
        .map(|album| {
            (
                album["kind"].as_str().unwrap().to_string(),
                album["id"].as_u64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn the_recommended_page_shows_the_list_s_albums_in_its_order_each_linked_to_discogs() {
    let (addr, _, config) = server("list", &Setup::Scored, None);
    let mut db = Community::open(&config.data_dir).unwrap();
    db.queue_releases(&[2003], Tier::Ratings).unwrap();
    let values = Values {
        rating_average: 4.25,
        rating_count: 87,
        have: 1203,
        want: 340,
        num_for_sale: Some(12),
        lowest_price: None,
    };
    db.record(2003, values, "{}", 1_794_060_000).unwrap();
    drop(db);
    let body = page(addr, RECOMMENDED);
    assert_eq!(cards(&body), ["recommended"], "{body}");
    let list = card(&body, "recommended");
    let expected = listed(addr, false, 100);
    // More than the overview's head, so the page shows more than the overview does.
    assert!(expected.len() > HEAD, "{expected:?}");
    assert_eq!(links(list), expected, "{list}");
    // A master links to its master page, a release without one to its release page, each
    // in a new tab.
    for html in [
        format!("<a href=\"https://www.discogs.com/master/100\" {NEW_TAB}>First Album</a>"),
        format!("<a href=\"https://www.discogs.com/release/2003\" {NEW_TAB}>Produced Album</a>"),
    ] {
        assert!(list.contains(&html), "{html}\n{list}");
    }
    // Gus Other's 2003: its rank, artists, year, label, styles, values and reasons.
    let gus = list
        .split("<li>")
        .find(|row| row.contains("/release/2003\""))
        .unwrap();
    for text in [
        "Gus Other",
        "2001",
        "Seed Records",
        "Made-Up Common",
        "rated 4.25 by 87",
        "1203 have",
        "340 want",
        "Producer: Dee Producer, Producer on 1 album you have",
    ] {
        assert!(gus.contains(text), "{text}\n{gus}");
    }
    // An album without values shows none.
    let band = list
        .split("<li>")
        .find(|row| row.contains("/master/100\""))
        .unwrap();
    assert!(!band.contains("rated"), "{band}");
    assert!(band.contains("The Made-Up Band"), "{band}");
}

/// The kinds and ids of the albums the features tier draws for the day `clock` is on.
fn drawn(config: &Config, clock: &FakeClock) -> Vec<(String, u64)> {
    let list = List::open(config, clock, &Of::Library, &mut |_| {}).unwrap();
    let pool = list
        .albums(&Filter::default(), false, Sort::Score, 0, today::POOL)
        .unwrap();
    today::draw(&pool.items, clock.now())
        .into_iter()
        .map(|album| {
            let (kind, id) = album.scored.candidate.kind_id();
            (kind.name().to_string(), id)
        })
        .collect()
}

/// The kinds and ids of the lately list's first 25 albums, as its page shows them.
fn lately(config: &Config) -> Vec<(String, u64)> {
    let library = List::open(config, &FakeClock::new(), &Of::Library, &mut |_| {}).unwrap();
    let list = library.lately().unwrap().unwrap();
    assert_ne!(list.computed().played, Some(0));
    list.albums(&Filter::default(), false, Sort::Score, 0, 25)
        .unwrap()
        .items
        .into_iter()
        .map(|album| {
            let (kind, id) = album.scored.candidate.kind_id();
            (kind.name().to_string(), id)
        })
        .collect()
}

#[test]
fn the_lately_page_shows_the_lately_list_naming_what_was_played() {
    let (addr, _, config) = server("lately", &Setup::Scored, None);
    let body = page(addr, LATELY);
    assert_eq!(cards(&body), ["lately"], "{body}");
    let card = card(&body, "lately");
    let expected = lately(&config);
    assert!(expected.len() > HEAD, "{expected:?}");
    assert_eq!(links(card), expected, "{card}");
    assert!(card.contains("The first 25 albums"), "{card}");
    // Each reason names what was played, not what the library has.
    assert!(card.contains("played lately"), "{card}");
    assert!(!card.contains("you have"), "{card}");
    assert!(card.contains(NEW_TAB), "{card}");
    // The library's own sections keep their words.
    let recommended = page(addr, RECOMMENDED);
    assert!(recommended.contains("you have"), "{recommended}");
    assert!(!recommended.contains("played lately"), "{recommended}");
}

#[test]
fn nothing_played_lately_is_one_line_on_the_overview_and_the_page() {
    let path = config_file("lately-nothing", None);
    let config = config::load(&path).unwrap();
    import::run(&config, &FakeClock::new(), import::BATCH, &mut |_| {}).unwrap();
    let mut never = seeds();
    for album in &mut never.albums {
        album.last_played = None;
    }
    profile::keep(&never, &config.data_dir, std::time::SystemTime::UNIX_EPOCH).unwrap();
    rescore::run(&config, &FakeClock::new(), &mut |_| {}).unwrap();
    let addr = client::serve_slots(
        config,
        api::LIMITS,
        Arc::new(FakeClock::new()),
        Requests::default(),
        SeedSlots::new(api::SEED_REQUESTS),
    );
    for path in [PATH, LATELY] {
        let body = page(addr, path);
        let card = card(&body, "lately");
        assert!(
            card.contains("<p class=\"muted\">Nothing was played in the last 30 days.</p>"),
            "{path}\n{card}"
        );
        assert!(!card.contains("<ol"), "{path}\n{card}");
        assert!(!card.contains("See all"), "{path}\n{card}");
    }
}

#[test]
fn a_lately_list_not_scored_yet_is_said_on_its_card() {
    let (addr, _, config) = server("lately-unscored", &Setup::Scored, None);
    fs::remove_file(config.data_dir.join("lately.sqlite")).unwrap();
    for path in [PATH, LATELY] {
        let body = page(addr, path);
        let card = card(&body, "lately");
        assert!(card.contains("Not scored yet"), "{path}\n{card}");
        assert!(!card.contains("<ol"), "{path}\n{card}");
    }
    // The other sections are as before.
    assert!(card(&page(addr, PATH), "recommended").contains("<ol"));
}

#[test]
fn a_damaged_lately_list_reads_as_not_scored_and_one_that_fails_stays_on_its_card() {
    use std::os::unix::fs::PermissionsExt;
    let (addr, _, config) = server("lately-damaged", &Setup::Scored, None);
    let file = config.data_dir.join("lately.sqlite");
    let kept = fs::read(&file).unwrap();
    fs::write(
        &file,
        b"this is not a SQLite database, and is longer than a header",
    )
    .unwrap();
    let body = page(addr, PATH);
    assert!(card(&body, "lately").contains("Not scored yet"), "{body}");
    // A file that can't be opened for reading fails without being damaged: the error is on
    // the lately card, and the overview's other cards show.
    fs::write(&file, kept).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    let overview = page(addr, PATH);
    let own = page(addr, LATELY);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    for (path, body) in [(PATH, &overview), (LATELY, &own)] {
        let lately = card(body, "lately");
        assert!(
            lately.contains("The lately list couldn&#39;t be read: "),
            "{path}\n{lately}"
        );
        assert!(lately.contains("lately.sqlite"), "{path}\n{lately}");
        assert!(!lately.contains("<ol"), "{path}\n{lately}");
    }
    assert_eq!(
        cards(&overview),
        ["lately", "today", "recommended", "missing"],
        "{overview}"
    );
    assert!(card(&overview, "recommended").contains("<ol"), "{overview}");
}

#[test]
fn the_today_page_shows_the_albums_drawn_for_the_utc_date() {
    let (addr, clock, config) = server("today", &Setup::Scored, None);
    let body = page(addr, TODAY);
    assert_eq!(cards(&body), ["today"], "{body}");
    let today = card(&body, "today");
    assert!(today.contains("2027-01-15"), "{today}");
    let expected = drawn(&config, &clock);
    assert_ne!(expected.len(), 0);
    assert_eq!(links(today), expected, "{today}");
    // The same all day; the next day's is drawn for its date.
    assert_eq!(links(card(&page(addr, TODAY), "today")), expected);
    clock.sleep(Duration::from_hours(24));
    let body = page(addr, TODAY);
    let tomorrow = card(&body, "today");
    assert!(tomorrow.contains("2027-01-16"), "{tomorrow}");
    assert_eq!(links(tomorrow), drawn(&config, &clock), "{tomorrow}");
}

#[test]
fn the_missing_page_shows_the_missing_albums_of_the_library_s_artists() {
    let (addr, _, _) = server("missing", &Setup::Scored, None);
    let body = page(addr, MISSING);
    assert_eq!(cards(&body), ["missing"], "{body}");
    let missing = card(&body, "missing");
    // Cora Seed's other albums, in the route's order with `missing`.
    let expected = listed(addr, true, 25);
    assert_eq!(
        expected,
        [("release".to_string(), 2002), ("release".to_string(), 2011)]
    );
    assert_eq!(links(missing), expected, "{missing}");
    assert!(missing.contains("Cora Seed"), "{missing}");
}

#[test]
fn escapes_text_from_the_catalog() {
    let (addr, _, _) = server("escaped", &Setup::Scored, Some(HOSTILE));
    let body = page(addr, RECOMMENDED);
    let escaped = "&lt;script&gt;alert(1)&lt;/script&gt; &quot;double&quot; &#39;single&#39; \
                   &amp; more";
    assert!(
        body.contains(&format!(
            "<a href=\"https://www.discogs.com/release/2003\" {NEW_TAB}>{escaped}</a>"
        )),
        "{body}"
    );
    assert!(!body.contains("<script>"), "{body}");
    assert!(!body.contains("'single'"), "{body}");
}

#[test]
fn says_why_there_is_no_list_and_changes_nothing() {
    let cases = [
        (Setup::Nothing, "No catalog", "no catalog yet"),
        (Setup::Catalog, "No profile", "no profile kept yet"),
        (
            Setup::Profile,
            "Not scored yet",
            "no list of the whole library yet",
        ),
    ];
    for (n, (setup, title, words)) in cases.into_iter().enumerate() {
        let (addr, _, config) = server(&format!("state-{n}"), &setup, None);
        let before = support::files(&config.data_dir);
        for (path, _) in PAGES {
            let body = page(addr, path);
            assert_eq!(cards(&body), ["state"], "{path}\n{body}");
            assert!(
                body.contains(&format!("<h2>{title}</h2>")),
                "{path}: {title}\n{body}"
            );
            assert!(body.contains(words), "{path}: {words}\n{body}");
            // The sub-tabs still lead to the other pages.
            assert_eq!(sub_tabs(&body).len(), PAGES.len(), "{body}");
        }
        assert_eq!(support::files(&config.data_dir), before, "{title}");
    }
    // A profile changed since the list was scored, with no rebuild running.
    let (addr, _, config) = server("out-of-date", &Setup::Scored, None);
    let mut changed = seeds();
    changed.albums[0].plays += 1;
    profile::keep(
        &changed,
        &config.data_dir,
        std::time::SystemTime::UNIX_EPOCH,
    )
    .unwrap();
    let before = support::files(&config.data_dir);
    for (path, _) in PAGES {
        let body = page(addr, path);
        assert!(body.contains("<h2>Out of date</h2>"), "{path}\n{body}");
        assert!(body.contains("no rebuild is running"), "{path}\n{body}");
    }
    assert_eq!(support::files(&config.data_dir), before);
}

#[test]
fn a_list_that_can_t_be_read_is_a_500_on_every_page() {
    let (addr, _, config) = server("unreadable", &Setup::Scored, None);
    // The community values are read for the albums shown on every page.
    fs::write(config.data_dir.join("community.sqlite"), "not a database").unwrap();
    for (path, _) in PAGES {
        let page = fetch(addr, &get_with(path, &[]));
        assert_eq!(page.status, 500, "{path}: {page:?}");
        assert_eq!(page.header("content-type"), Some(HTML));
        assert!(
            page.body
                .contains("The recommendations couldn&#39;t be read"),
            "{path}\n{}",
            page.body
        );
        assert_eq!(sub_tabs(&page.body).len(), PAGES.len(), "{}", page.body);
    }
}

#[test]
fn viewing_the_pages_writes_nothing() {
    let (addr, _, config) = server("read-only", &Setup::Scored, None);
    let before = support::files(&config.data_dir);
    for (path, _) in PAGES {
        page(addr, path);
    }
    assert_eq!(support::files(&config.data_dir), before);
}

#[test]
fn the_overview_shows_each_section_s_first_albums_and_a_link_to_its_page() {
    let (addr, clock, config) = server("overview", &Setup::Scored, None);
    let body = page(addr, PATH);
    assert_eq!(
        cards(&body),
        ["lately", "today", "recommended", "missing"],
        "{body}"
    );
    let heads = [
        ("lately", LATELY, lately(&config)),
        ("today", TODAY, drawn(&config, &clock)),
        ("recommended", RECOMMENDED, listed(addr, false, 100)),
        ("missing", MISSING, listed(addr, true, 25)),
    ];
    for (id, path, all) in heads {
        let card = card(&body, id);
        let head = &all[..all.len().min(HEAD)];
        assert_ne!(head.len(), 0, "{id}");
        assert_eq!(links(card), head, "{card}");
        // The link to the whole section, in the same tab, only when it holds more than the
        // head: the fixture's list does, its day's draw and its missing albums don't.
        let see_all = format!("<a class=\"button button-outline button-sm\" href=\"{path}\">");
        assert_eq!(card.contains(&see_all), all.len() > HEAD, "{id}\n{card}");
    }
    assert!(listed(addr, false, 100).len() > HEAD);
    assert!(drawn(&config, &clock).len() <= HEAD);
    // Each card says what it shows, the head of its section; its page says the rest.
    for (id, words, not) in [
        ("lately", "the first 5", "The first 25 albums"),
        ("today", "its 5 highest places", "Up to 12 albums"),
        ("recommended", "its first 5 albums", "The first 100 albums"),
        ("missing", "the first 5", "The first 25 albums"),
    ] {
        let card = card(&body, id);
        assert!(card.contains(words), "{words}\n{card}");
        assert!(!card.contains(not), "{not}\n{card}");
    }
}

#[test]
fn each_page_marks_its_own_sub_tab_under_the_recommendations_tab() {
    let (addr, _, _) = server("sub-tabs", &Setup::Scored, None);
    for (open, name) in PAGES {
        let body = page(addr, open);
        assert!(body.starts_with("<!doctype html>"), "{body}");
        // The pages' tabs mark Recommendations on every one of its pages.
        assert!(
            body.contains(
                "<a href=\"/status/recommendations\" aria-current=\"page\">Recommendations</a>"
            ),
            "{open}\n{body}"
        );
        // Each section's page has its own title; the overview keeps the tab's.
        let title = if open == PATH {
            "<title>Recommendations · music-recommender</title>".to_string()
        } else {
            format!("<title>{name} · Recommendations · music-recommender</title>")
        };
        assert!(body.contains(&title), "{title}\n{body}");
        let expected: Vec<(String, String, bool)> = PAGES
            .iter()
            .map(|&(path, name)| (path.to_string(), name.to_string(), path == open))
            .collect();
        assert_eq!(sub_tabs(&body), expected, "{open}");
        // Below the pages' tabs, above the cards.
        // Each row named apart for a screen reader.
        let nav = body
            .find("<nav class=\"subtabs\" aria-label=\"Recommendations sections\">")
            .unwrap_or_else(|| panic!("{body}"));
        let tabs = body
            .find("<nav class=\"tabs\" aria-label=\"Pages\">")
            .unwrap_or_else(|| panic!("{body}"));
        assert!(tabs < nav, "{body}");
        assert!(nav < body.find("<section").unwrap(), "{body}");
        // No page reloads itself, and with the downloads off no album has a button.
        assert!(!body.contains("http-equiv"), "{body}");
        assert!(!body.contains("<form"), "{body}");
        assert!(!body.contains(support::PLAYER_TOKEN), "{body}");
    }
}

#[test]
fn every_other_request_to_its_path_is_refused_as_the_status_page_s_are() {
    let (addr, _, _) = server("others", &Setup::Nothing, None);
    // A POST is the Download button's form, refused from anywhere but the pages, with or
    // without the bearer.
    for path in [PATH, TODAY] {
        for raw in [post_with(path, &[], "{}"), post(path, "{}")] {
            let page = fetch(addr, &raw);
            assert_eq!(page.status, 403, "{path}: {page:?}");
            assert_eq!(page.header("content-type"), Some(HTML));
        }
    }
    // The paths are matched whole: a GET of another path below the overview's is a page
    // that isn't there, and any other GET the 405 every unknown path's GET is.
    for path in [
        "/status/recommendations/",
        "/status/recommendations/x",
        "/status/recommendations/today/",
        "/status/recommendations/today?x",
        "/status/recommendations/Today",
    ] {
        let reply = send(addr, &get_with(path, &[]));
        assert_eq!(reply.status, 404, "{path}: {reply:?}");
        assert_eq!(reply.code(), "not_found");
    }
    for path in ["/status/recommendations?x", "/status/recommendationsx"] {
        let reply = send(addr, &get_with(path, &[&bearer()]));
        assert_eq!(reply.status, 405, "{path}: {reply:?}");
        assert_eq!(reply.code(), "method_not_allowed");
        assert_eq!(reply.header("allow"), Some("POST"), "{path}");
    }
    for (path, _) in PAGES {
        for method in ["HEAD", "PUT", "DELETE"] {
            let raw = format!("{method} {path} HTTP/1.1\r\nHost: test\r\n\r\n");
            let reply = send(addr, raw.as_bytes());
            assert_eq!(reply.status, 405, "{method} {path}: {reply:?}");
            assert_eq!(reply.header("allow"), Some("GET, POST"), "{method} {path}");
        }
        let with_body = get_with(path, &["Content-Length: 2"]);
        let reply = send(addr, &[with_body, b"{}".to_vec()].concat());
        assert_eq!(reply.status, 400, "{path}: {reply:?}");
        assert_eq!(reply.code(), "bad_request");
    }
    // A POST below the overview that isn't a page is a POST like any other.
    assert_eq!(
        send(addr, &post("/status/recommendations/x", "{}")).status,
        404
    );
}

/// The headers a browser sends with a page's form, served at `Host: test`.
const FORM: [&str; 2] = [
    "Origin: http://test",
    "Content-Type: application/x-www-form-urlencoded",
];

/// A made-up release with headings and an index track, in the API's shape.
const INDEX_TRACK_JSON: &str =
    include_str!("../../sources/tests/fixtures/discogs-api/release-index-track.json");

/// A stub Discogs API that answers each release request with `INDEX_TRACK_JSON` under the id
/// asked for; with `failing`, Gus Other's 2003 isn't there and the First Album's main
/// release, 1001, repeats a position.
fn discogs(failing: bool) -> Stub {
    Stub::start(move |request| match request.release_id() {
        2003 if failing => stub::reply(404, &[], "{}"),
        1001 if failing => stub::reply(
            200,
            &[],
            r#"{"id": 1001, "title": "T", "artists": [{"name": "A", "join": ""}],
                "tracklist": [{"position": "1", "title": "x", "duration": ""},
                              {"position": "1", "title": "y", "duration": ""}]}"#,
        ),
        id => stub::reply(
            200,
            &[],
            &INDEX_TRACK_JSON.replacen("\"id\": 5151", &format!("\"id\": {id}"), 1),
        ),
    })
}

/// Turns the downloads on in the config file at `path`: its `[slskd]` and `[staging]`
/// tables, with folders beside it that the pages never touch.
fn downloads_on(path: &Path) {
    let dir = path.parent().unwrap();
    let tables = format!(
        "[slskd]\nurl = \"http://127.0.0.1:9\"\napi_key = \"made-up-slskd-key\"\n\
         downloads_dir = \"{}\"\n[staging]\ndir = \"{}\"\n",
        dir.join("slskd").display(),
        dir.join("staging").display()
    );
    fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(tables.as_bytes())
        .unwrap();
}

/// A server for `test` with the list scored and the downloads on, its Discogs client sending
/// to `discogs`; its clock and its config.
fn downloads_server(test: &str, discogs: &Stub) -> (SocketAddr, Arc<FakeClock>, Config) {
    let path = config_file(test, None);
    downloads_on(&path);
    let config = config::load(&path).unwrap();
    import::run(&config, &FakeClock::new(), import::BATCH, &mut |_| {}).unwrap();
    profile::keep(
        &seeds(),
        &config.data_dir,
        std::time::SystemTime::UNIX_EPOCH,
    )
    .unwrap();
    rescore::run(&config, &FakeClock::new(), &mut |_| {}).unwrap();
    let clock = Arc::new(FakeClock::new());
    let addr = client::serve_discogs(config, clock.clone(), &discogs.url);
    (addr, clock, config::load(&path).unwrap())
}

/// Presses the Download button of `album` (`master/100`) on the page at `path`.
fn press(addr: SocketAddr, path: &str, album: &str) -> Page {
    let body = format!("album={}", album.replace('/', "%2F"));
    fetch(addr, &post_with(path, &FORM, &body))
}

/// The row of `page` whose album links to `album` (`master/100`).
fn row<'a>(page: &'a str, album: &str) -> &'a str {
    let link = format!("https://www.discogs.com/{album}\"");
    page.split("<li>")
        .find(|row| row.contains(&link))
        .unwrap_or_else(|| panic!("no row for {album}\n{page}"))
}

/// The button in a row for `album` on the page at `path`.
fn button(path: &str, album: &str) -> String {
    format!(
        "<form method=\"post\" action=\"{path}\"><button class=\"button button-outline \
         button-sm\" name=\"album\" value=\"{album}\">Download</button></form>"
    )
}

#[test]
fn with_the_downloads_on_every_album_has_a_button_that_posts_to_its_page() {
    let discogs = discogs(false);
    let (addr, _, config) = downloads_server("buttons", &discogs);
    let before = support::files(&config.data_dir);
    for (path, _) in PAGES {
        let body = page(addr, path);
        let rows: Vec<&str> = body.split("<li>").skip(1).collect();
        assert!(!rows.is_empty(), "{path}");
        for row in rows {
            let (kind, id) = &links(row)[0];
            let album = format!("{kind}/{id}");
            assert!(
                row.contains(&button(path, &album)),
                "{path}: {album}\n{row}"
            );
        }
    }
    // Showing the buttons asks Discogs nothing, and looking up the jobs writes nothing: there
    // is no downloads database yet.
    assert!(discogs.received().is_empty());
    assert_eq!(support::files(&config.data_dir), before);
}

/// The jobs in the store, as `POST /v1/downloads/list` sends them.
fn jobs(addr: SocketAddr) -> Vec<serde_json::Value> {
    let reply = send(
        addr,
        &post("/v1/downloads/list", r#"{"epoch": null, "after": 0}"#),
    );
    assert_eq!(reply.body["ok"], true, "{reply:?}");
    reply.body["jobs"].as_array().unwrap().clone()
}

#[test]
fn a_press_queues_the_album_s_release_and_its_row_shows_the_job_in_place_of_the_button() {
    let discogs = discogs(false);
    let (addr, _, config) = downloads_server("press", &discogs);
    // Gus Other's 2003 from the overview, a release on its own.
    let pressed = press(addr, PATH, "release/2003");
    assert_eq!(pressed.status, 303, "{pressed:?}");
    assert_eq!(pressed.header("location"), Some(PATH));
    assert_eq!(discogs.next_request().path, "/releases/2003");
    let job = Downloads::open(&config.data_dir)
        .unwrap()
        .job(1, 0)
        .unwrap()
        .unwrap();
    assert_eq!(
        (job.source, job.format_policy, job.release.release_id),
        (Source::Recommendation, Policy::Flac, 2003)
    );
    let tracklists = Downloads::open(&config.data_dir)
        .unwrap()
        .tracklists(1)
        .unwrap();
    let positions: Vec<Vec<&str>> = tracklists
        .iter()
        .map(|list| list.iter().map(|track| track.position.as_str()).collect())
        .collect();
    assert_eq!(
        positions,
        [vec!["A1", "A2a", "A2b", "B1"], vec!["A1", "A2a+A2b", "B1"]]
    );
    // On every page that shows it, its row has the job's state and no button.
    for path in [PATH, RECOMMENDED] {
        let body = page(addr, path);
        let gus = row(&body, "release/2003");
        assert!(gus.contains(">Queued</span>"), "{path}\n{gus}");
        assert!(!gus.contains("<form"), "{path}\n{gus}");
    }
    // The First Album, a master, from the Recommended page: its main release, 1001.
    let pressed = press(addr, RECOMMENDED, "master/100");
    assert_eq!(pressed.header("location"), Some(RECOMMENDED));
    assert_eq!(discogs.next_request().path, "/releases/1001");
    let band = page(addr, RECOMMENDED);
    assert!(
        row(&band, "master/100").contains(">Queued</span>"),
        "{band}"
    );
    // Pressed again, from a page loaded before, it asks Discogs nothing and leaves no note.
    assert_eq!(press(addr, RECOMMENDED, "master/100").status, 303);
    assert!(discogs.received().is_empty());
    let band = page(addr, RECOMMENDED);
    assert!(!row(&band, "master/100").contains("note"), "{band}");
    // The jobs are the player's shape: the same fields as one it creates, and the source
    // the contract names.
    let snapshot = json!({"release_id": 4242, "artist": "A", "title": "T", "year": null,
        "tracklists": [[{"position": "1", "title": "x", "seconds": null}]]});
    let created = send(
        addr,
        &post(
            "/v1/downloads/create",
            &json!({"snapshot": snapshot, "source": "manual"}).to_string(),
        ),
    );
    assert_eq!(created.body["ok"], true, "{created:?}");
    let jobs = jobs(addr);
    let fields = |job: &serde_json::Value| {
        let mut keys: Vec<String> = job.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    };
    assert_eq!(jobs.len(), 3);
    assert_eq!(fields(&jobs[0]), fields(&jobs[2]));
    assert_eq!(jobs[0]["source"], "recommendation");
    assert_eq!(jobs[0]["format_policy"], "flac");
    assert_eq!(jobs[1]["release"]["release_id"], 1001);
    assert_eq!(
        jobs[0]["release"],
        json!({"release_id": 2003, "artist": "Made-Up Artist & Other Made-Up Artist",
               "title": "Made-Up Suite Album", "year": 1999})
    );
}

#[test]
fn a_press_on_the_lately_page_queues_its_album_and_comes_back_to_it() {
    let discogs = discogs(false);
    let (addr, _, config) = downloads_server("lately-press", &discogs);
    let (kind, id) = lately(&config).remove(0);
    let album = format!("{kind}/{id}");
    let body = page(addr, LATELY);
    assert!(
        row(&body, &album).contains(&button(LATELY, &album)),
        "{body}"
    );
    let pressed = press(addr, LATELY, &album);
    assert_eq!(pressed.status, 303, "{pressed:?}");
    assert_eq!(pressed.header("location"), Some(LATELY));
    assert_eq!(jobs(addr).len(), 1);
    // The overview's Lately card shows the job too.
    for path in [LATELY, PATH] {
        let body = page(addr, path);
        let card = card(&body, "lately");
        assert!(
            row(card, &album).contains(">Queued</span>"),
            "{path}\n{card}"
        );
    }
}

#[test]
fn a_press_that_makes_no_job_shows_its_reason_on_the_row_after_the_303() {
    let discogs = discogs(true);
    let (addr, clock, config) = downloads_server("reasons", &discogs);
    // Discogs doesn't have the release, and the master's main release doesn't fit: each row
    // says so beside its button, on every page that shows it, and nothing is queued.
    for (album, path, words) in [
        ("release/2003", PATH, "Discogs has no release 2003"),
        (
            "master/100",
            RECOMMENDED,
            "release 1001 has tracks without a position, or two with the same one",
        ),
    ] {
        let pressed = press(addr, path, album);
        assert_eq!(pressed.status, 303, "{album}: {pressed:?}");
        assert_eq!(pressed.header("location"), Some(path));
        for shown in [PATH, RECOMMENDED] {
            let body = page(addr, shown);
            let row = row(&body, album);
            assert!(
                row.contains(&format!("<span class=\"note\">{words}</span>")),
                "{shown}: {album}\n{row}"
            );
            assert!(
                row.contains(&button(shown, album)),
                "{shown}: {album}\n{row}"
            );
        }
    }
    assert_eq!(jobs(addr), Vec::<serde_json::Value>::new());
    assert_eq!(discogs.received().len(), 2);
    // A job the player made for Cora Seed's 2002: its row shows the job, and a press that
    // comes anyway, from a page loaded before it, asks Discogs nothing and leaves no note.
    let job = NewJob {
        release: Release {
            release_id: 2002,
            artist: "Cora Seed".to_string(),
            title: "Second Album".to_string(),
            year: None,
        },
        tracklists: vec![vec![Track {
            position: "1".to_string(),
            title: "Only".to_string(),
            seconds: None,
        }]],
        format_policy: Policy::Flac,
        source: Source::Manual,
        upgrade: None,
    };
    let id = Downloads::open(&config.data_dir)
        .unwrap()
        .create(&job, 0)
        .unwrap()
        .unwrap()
        .id;
    assert_eq!(press(addr, MISSING, "release/2002").status, 303);
    assert!(discogs.received().is_empty());
    let body = page(addr, MISSING);
    let cora = row(&body, "release/2002");
    assert!(cora.contains(">Queued</span>"), "{cora}");
    assert!(!cora.contains("note"), "job {id}: {cora}");
    // A note shows for an hour; then the row is as it was.
    clock.sleep(Duration::from_hours(1));
    let body = page(addr, PATH);
    assert!(!row(&body, "release/2003").contains("note"), "{body}");
    assert!(row(&body, "release/2003").contains(&button(PATH, "release/2003")));
}

#[test]
fn a_press_while_another_is_being_queued_is_answered_at_once_with_a_note_on_its_row() {
    // Discogs holds its reply for 2003 until the test lets it go.
    let (arrived, arrivals) = mpsc::channel();
    let (open, gate) = mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let discogs = Stub::start(move |request| {
        let id = request.release_id();
        if id == 2003 {
            arrived.send(()).unwrap();
            gate.lock().unwrap().recv().unwrap();
        }
        stub::reply(
            200,
            &[],
            &INDEX_TRACK_JSON.replacen("\"id\": 5151", &format!("\"id\": {id}"), 1),
        )
    });
    let (addr, _, _) = downloads_server("one-press", &discogs);
    let first = thread::spawn(move || press(addr, RECOMMENDED, "release/2003"));
    arrivals.recv_timeout(Duration::from_secs(10)).unwrap();
    // While 2003 is being queued, another press is a 303 at once, asks Discogs nothing, and
    // says on its row to press again.
    let second = press(addr, RECOMMENDED, "master/100");
    assert_eq!(second.status, 303, "{second:?}");
    let body = page(addr, RECOMMENDED);
    let master = row(&body, "master/100");
    assert!(
        master
            .contains("<span class=\"note\">another download is being queued; press again</span>"),
        "{master}"
    );
    assert!(
        master.contains(&button(RECOMMENDED, "master/100")),
        "{master}"
    );
    // A second press of the album being queued leaves no note: its own press will show it.
    assert_eq!(press(addr, RECOMMENDED, "release/2003").status, 303);
    open.send(()).unwrap();
    assert_eq!(first.join().unwrap().status, 303);
    let body = page(addr, RECOMMENDED);
    let gus = row(&body, "release/2003");
    assert!(gus.contains(">Queued</span>"), "{gus}");
    assert!(!gus.contains("note"), "{gus}");
    let asked: Vec<String> = discogs.received().into_iter().map(|r| r.path).collect();
    assert_eq!(asked, ["/releases/2003"]);
    assert_eq!(jobs(addr).len(), 1);
    // Pressed again, it queues, and its note is gone.
    assert_eq!(press(addr, RECOMMENDED, "master/100").status, 303);
    assert_eq!(jobs(addr).len(), 2);
    let body = page(addr, RECOMMENDED);
    assert!(!row(&body, "master/100").contains("note"), "{body}");
}

#[test]
fn after_a_429_the_presses_wait_without_asking_discogs_and_say_until_when() {
    let discogs = Stub::start(|request| match request.release_id() {
        2003 => stub::reply(429, &[("Retry-After", "20")], "{}"),
        id => stub::reply(
            200,
            &[],
            &INDEX_TRACK_JSON.replacen("\"id\": 5151", &format!("\"id\": {id}"), 1),
        ),
    });
    let (addr, clock, _) = downloads_server("held", &discogs);
    assert_eq!(press(addr, RECOMMENDED, "release/2003").status, 303);
    assert_eq!(discogs.received().len(), 1);
    // The next press, of another album, within the 20 s, asks Discogs nothing.
    clock.sleep(Duration::from_secs(10));
    assert_eq!(press(addr, RECOMMENDED, "master/100").status, 303);
    assert!(discogs.received().is_empty());
    let body = page(addr, RECOMMENDED);
    let master = row(&body, "master/100");
    assert!(
        master.contains("Discogs asked for a pause; press again in 10 s"),
        "{master}"
    );
    assert_eq!(jobs(addr), Vec::<serde_json::Value>::new());
    // Once they are up, it queues.
    clock.sleep(Duration::from_secs(10));
    assert_eq!(press(addr, RECOMMENDED, "master/100").status, 303);
    assert_eq!(jobs(addr).len(), 1);
}

#[test]
fn a_master_without_a_main_release_keeps_its_button_and_shows_why_on_its_row() {
    let discogs = discogs(false);
    let (addr, _, config) = downloads_server("no-master", &discogs);
    // The catalog loses master 100 after the list was scored.
    let deleted = Command::new("sqlite3")
        .arg(config.data_dir.join("catalog.sqlite"))
        .arg("DELETE FROM master WHERE id = 100")
        .status()
        .unwrap();
    assert!(deleted.success());
    assert_eq!(press(addr, RECOMMENDED, "master/100").status, 303);
    assert!(discogs.received().is_empty());
    let body = page(addr, RECOMMENDED);
    let master = row(&body, "master/100");
    assert!(
        master.contains(
            "<span class=\"note\">the catalog has no master 100, so no main release</span>"
        ),
        "{master}"
    );
    assert!(
        master.contains(&button(RECOMMENDED, "master/100")),
        "{master}"
    );
}

#[test]
fn a_job_made_after_a_press_s_note_shows_its_badge_and_not_the_note() {
    let discogs = discogs(true);
    let (addr, _, config) = downloads_server("badge-wins", &discogs);
    assert_eq!(press(addr, RECOMMENDED, "release/2003").status, 303);
    let body = page(addr, RECOMMENDED);
    assert!(row(&body, "release/2003").contains("note"), "{body}");
    // The player queues 2003 within the note's hour.
    let job = NewJob {
        release: Release {
            release_id: 2003,
            artist: "Made-Up Artist".to_string(),
            title: "Made-Up Album".to_string(),
            year: None,
        },
        tracklists: vec![vec![Track {
            position: "1".to_string(),
            title: "Only".to_string(),
            seconds: None,
        }]],
        format_policy: Policy::Flac,
        source: Source::Manual,
        upgrade: None,
    };
    Downloads::open(&config.data_dir)
        .unwrap()
        .create(&job, 0)
        .unwrap()
        .unwrap();
    let body = page(addr, RECOMMENDED);
    let gus = row(&body, "release/2003");
    assert!(gus.contains(">Queued</span>"), "{gus}");
    assert!(!gus.contains("note"), "{gus}");
}

#[test]
fn a_long_reason_is_cut_short_on_its_row() {
    // A reply the client can't read, whose error quotes 5,000 characters of it.
    let discogs =
        Stub::start(|_| stub::reply(200, &[], &format!("{{\"id\": \"{}\"}}", "x".repeat(5_000))));
    let (addr, _, _) = downloads_server("long-note", &discogs);
    assert_eq!(press(addr, RECOMMENDED, "release/2003").status, 303);
    let body = page(addr, RECOMMENDED);
    let note = row(&body, "release/2003")
        .split("<span class=\"note\">")
        .nth(1)
        .and_then(|rest| rest.split("</span>").next())
        .unwrap_or_else(|| panic!("no note\n{body}"));
    assert!(
        note.starts_with("Discogs&#39;s reply for release 2003"),
        "{note}"
    );
    assert!(note.ends_with('…'), "{note}");
    // 200 characters, some of them escaped.
    assert!(note.len() < 300, "{note}");
}

#[test]
fn downloads_that_can_t_be_read_leave_the_pages_without_buttons_and_say_so() {
    let discogs = discogs(false);
    let (addr, _, config) = downloads_server("unread", &discogs);
    // A folder where the downloads database would be.
    fs::create_dir(config.data_dir.join("downloads.sqlite")).unwrap();
    for (path, _) in PAGES {
        let reply = fetch(addr, &get_with(path, &[]));
        assert_eq!(reply.status, 200, "{path}: {reply:?}");
        let body = reply.body;
        assert_eq!(
            body.matches("The downloads couldn&#39;t be read").count(),
            1,
            "{path}\n{body}"
        );
        assert!(!body.contains(">Download</button>"), "{path}\n{body}");
    }
    let body = page(addr, RECOMMENDED);
    assert!(row(&body, "master/100").contains("Band"), "{body}");
}

#[test]
fn the_button_s_form_is_refused_from_elsewhere_with_another_field_and_with_the_downloads_off() {
    let discogs = discogs(false);
    let (addr, _, _) = downloads_server("refused", &discogs);
    let body = "album=release%2F2003";
    // Another site's page, or no page at all.
    for origin in [None, Some("Origin: http://other"), Some("Origin: null")] {
        let headers: Vec<&str> = origin.into_iter().collect();
        let page = fetch(addr, &post_with(PATH, &headers, body));
        assert_eq!(page.status, 403, "{origin:?}: {page:?}");
        assert!(page.body.contains("own pages"), "{}", page.body);
    }
    // A form that isn't the button's.
    for form in [
        "",
        "album=release%2F2003&album=release%2F2003",
        "other=1",
        "album=2003",
        "album=artist%2F2003",
        "album=release%2F0",
        "album=release%2F%2B3",
        "album=release%2Fx",
    ] {
        let page = fetch(addr, &post_with(TODAY, &FORM, form));
        assert_eq!(page.status, 400, "{form}: {page:?}");
        assert!(page.body.contains("Not queued"), "{form}: {}", page.body);
    }
    assert!(discogs.received().is_empty());
    assert_eq!(jobs(addr), Vec::<serde_json::Value>::new());
    // With the downloads off, a press is refused and says why.
    let (off, _, _) = server("refused-off", &Setup::Scored, None);
    let page = fetch(off, &post_with(PATH, &FORM, body));
    assert_eq!(page.status, 400, "{page:?}");
    assert!(page.body.contains("downloads are off"), "{}", page.body);
    assert!(discogs.received().is_empty());
}

/// Each page's time and size on 1M generated releases scored from 4,000 seeds, as the
/// lists' budget has it, 200 of them played lately for the lately list, with the downloads
/// on: each row's Download button and the lookup of its album's job. Run with
/// `cargo test --release -p api --test recommendations_page -- --ignored budget --nocapture`.
#[test]
#[ignore = "a benchmark: generates and imports 1M releases"]
fn budget_of_the_page_on_1m_generated_releases() {
    use std::time::Instant;
    const RELEASES: u64 = 1_000_000;
    const SEEDS: u64 = 4000;
    let dir = support::fresh_dir("recommendations-page", "budget");
    let (path, _) = support::write_config(&dir);
    let dumps = dir.join("discogs");
    fs::create_dir_all(&dumps).unwrap();
    generated::write_set(&dumps, RELEASES);
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(format!("[dumps]\ndir = \"{}\"\n", dumps.display()).as_bytes())
        .unwrap();
    downloads_on(&path);
    let config = config::load(&path).unwrap();
    import::run(&config, &FakeClock::new(), import::BATCH, &mut |_| {}).unwrap();
    // The generator's release `id` is by artist `id % (RELEASES / 2) + 1`.
    let albums: Vec<Album> = (0..SEEDS)
        .map(|n| {
            let id = n * (RELEASES / SEEDS) + 1;
            Album {
                plays: n % 7 * 20,
                // Every 20th album, 200 of them, played in the last 30 days, for the lately
                // list.
                last_played: (n % 20 == 0).then(|| START - (n / 20 % 30).cast_signed() * 86_400),
                ..album(
                    &format!("Artist {}", id % (RELEASES / 2) + 1),
                    &format!("Generated Release Number {id}"),
                    id,
                )
            }
        })
        .collect();
    profile::keep(
        &Profile { albums },
        &config.data_dir,
        std::time::SystemTime::UNIX_EPOCH,
    )
    .unwrap();
    rescore::run(&config, &FakeClock::new(), &mut |_| {}).unwrap();
    let library = List::open(&config, &FakeClock::new(), &Of::Library, &mut |_| {}).unwrap();
    assert_eq!(
        library.lately().unwrap().unwrap().computed().played,
        Some(200)
    );
    let addr = client::serve_slots(
        config,
        api::LIMITS,
        Arc::new(FakeClock::new()),
        Requests::default(),
        SeedSlots::new(api::SEED_REQUESTS),
    );
    for (path, _) in PAGES {
        let mut times = Vec::new();
        let mut bytes = 0;
        for _ in 0..20 {
            let started = Instant::now();
            let body = page(addr, path);
            times.push(started.elapsed());
            bytes = body.len();
            assert!(!body.contains("id=\"state\""), "{body}");
            // Every row has its button; the generated set's Missing page has no rows.
            assert_eq!(
                body.matches(">Download</button>").count(),
                body.matches("<li><div class=\"album\">").count(),
                "{body}"
            );
        }
        times.sort_unstable();
        println!(
            "{path}, 20 times: median {:?}, slowest {:?}, {bytes} bytes",
            times[times.len() / 2],
            times[times.len() - 1]
        );
    }
}
