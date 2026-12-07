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
#[path = "../../config/tests/support/setup.rs"]
mod support;

use std::fs;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use client::{NEW_TAB, bearer, fetch, get_with, post, post_with, send};
use clock::{FakeClock, START};
use config::Config;
use features::clock::Clock as _;
use features::import;
use features::list::{Filter, List, Of, SeedSlots};
use features::profile::{self, Album, Profile};
use features::rescore::{self, Requests};
use features::sort::Sort;
use features::status::{Community, Tier, Values};
use features::today;
use serde_json::json;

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
        // Nothing to fill in and nothing that changes, so no page reloads itself.
        assert!(!body.contains("http-equiv"), "{body}");
        assert!(!body.contains("<form"), "{body}");
        assert!(!body.contains(support::PLAYER_TOKEN), "{body}");
    }
}

#[test]
fn every_other_request_to_its_path_is_refused_as_the_status_page_s_are() {
    let (addr, _, _) = server("others", &Setup::Nothing, None);
    // A POST is a POST like any other: the bearer first, then no route.
    let reply = send(addr, &post_with(PATH, &[], "{}"));
    assert_eq!(reply.status, 401, "{reply:?}");
    assert_eq!(send(addr, &post(PATH, "{}")).status, 404);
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
            assert_eq!(reply.header("allow"), Some("GET"), "{method} {path}");
        }
        let with_body = get_with(path, &["Content-Length: 2"]);
        let reply = send(addr, &[with_body, b"{}".to_vec()].concat());
        assert_eq!(reply.status, 400, "{path}: {reply:?}");
        assert_eq!(reply.code(), "bad_request");
    }
    // A POST to a section's page is a POST like any other too.
    assert_eq!(send(addr, &post(TODAY, "{}")).status, 404);
}

/// Each page's time and size on 1M generated releases scored from 4,000 seeds, as the
/// lists' budget has it, 200 of them played lately for the lately list. Run with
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
        }
        times.sort_unstable();
        println!(
            "{path}, 20 times: median {:?}, slowest {:?}, {bytes} bytes",
            times[times.len() / 2],
            times[times.len() - 1]
        );
    }
}
