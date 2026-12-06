//! The backups on the status page and its settings page and forms (ADRs 0039 and 0040), over
//! real `TcpStream`s on `127.0.0.1`: the section and its button, the settings form, a save
//! that changes the config file, a refusal that shows the form again, the run button, the
//! `Origin` check, the bearer kept everywhere else, the methods, the escaping and the form's
//! decoding.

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

use client::{Page, fetch, get_with, post, post_with, send};
use clock::FakeClock;
use config::Config;
use features::backup::Requests;

/// The headers a browser sends with the status page's form, served at `Host: test`.
const FORM: [&str; 2] = [
    "Origin: http://test",
    "Content-Type: application/x-www-form-urlencoded",
];

/// A server for a config written for `test`, with `[backup]` holding `table` after its
/// `dir` when there is one; the config, the folder `nas` created beside the data directory,
/// and the requests the forms make.
struct Server {
    addr: SocketAddr,
    config: Config,
    nas: PathBuf,
    requests: Requests,
}

fn start(test: &str, table: Option<&str>) -> Server {
    let dir = support::fresh_dir("api-backup", test);
    let (path, _) = support::write_config(&dir);
    let nas = dir.join("nas");
    fs::create_dir(&nas).unwrap();
    if let Some(keys) = table {
        let config_text = fs::read_to_string(&path).unwrap()
            + &format!("[backup]\ndir = \"{}\"\n{keys}", nas.display());
        fs::write(&path, config_text).unwrap();
    }
    let requests = Requests::default();
    let addr = client::serve_backups(
        config::load(&path).unwrap(),
        Arc::new(FakeClock::new()),
        requests.clone(),
    );
    Server {
        addr,
        config: config::load(&path).unwrap(),
        nas,
        requests,
    }
}

impl Server {
    fn get(&self, path: &str) -> Page {
        fetch(self.addr, &get_with(path, &[]))
    }

    /// The settings form posted with `body` from the service's own page.
    fn save(&self, body: &str) -> Page {
        fetch(self.addr, &post_with("/status/backup", &FORM, body))
    }

    fn config_text(&self) -> String {
        fs::read_to_string(&self.config.path).unwrap()
    }
}

/// `path` as a form's value, each byte escaped that the form encoding escapes.
fn encoded(path: &Path) -> String {
    path.display()
        .to_string()
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                char::from(b).to_string()
            }
            b' ' => "+".to_string(),
            other => format!("%{other:02X}"),
        })
        .collect()
}

#[test]
fn the_status_page_shows_the_backups_a_link_to_the_settings_and_the_button() {
    let server = start("section", Some("daily = true\nkeep = 3\n"));
    fs::create_dir(server.nas.join("backup-2027-01-15T050000Z")).unwrap();
    fs::write(
        server
            .nas
            .join("backup-2027-01-15T050000Z/community.sqlite.gz"),
        vec![0; 1500],
    )
    .unwrap();
    let page = server.get("/status");
    assert_eq!(page.status, 200, "{page:?}");
    let body = &page.body;
    assert!(
        body.contains("<section class=\"card\" id=\"backups\">")
            && body.contains("<h2>Backups</h2>"),
        "{body}"
    );
    assert!(
        body.contains("<span class=\"badge badge-on\">Daily</span>"),
        "{body}"
    );
    assert!(
        body.contains(&format!("<dt>Folder</dt><dd>{}</dd>", server.nas.display())),
        "{body}"
    );
    assert!(body.contains("<dt>Sets kept</dt><dd>3</dd>"), "{body}");
    assert!(
        body.contains("<dt>Newest set</dt><dd>3 h 0 min ago, 1.50 KB; 1 set</dd>"),
        "{body}"
    );
    assert!(body.contains("<dt>Running</dt><dd>no</dd>"), "{body}");
    assert!(
        body.contains("<dt>Last failure</dt><dd>none</dd>"),
        "{body}"
    );
    assert!(
        body.contains("<a class=\"button button-outline button-sm\" href=\"/status/backup\">"),
        "{body}"
    );
    assert!(
        body.contains(
            "<form method=\"post\" action=\"/status/backup/run\">\
             <button class=\"button button-sm\" type=\"submit\">Back up now</button></form>"
        ),
        "{body}"
    );
    // Off without the table, and the button is still there to say why.
    let server = start("section-off", None);
    let body = server.get("/status").body;
    assert!(
        body.contains("<dt>Backups</dt><dd>off: the config has no [backup] table</dd>"),
        "{body}"
    );
    assert!(!body.contains("<dt>Folder</dt>"), "{body}");
}

#[test]
fn the_settings_page_shows_the_table_in_a_form_that_doesnt_reload() {
    let server = start("settings", Some("daily = true\nkeep = 5\n"));
    let page = server.get("/status/backup");
    assert_eq!(page.status, 200, "{page:?}");
    assert_eq!(
        page.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(page.header("cache-control"), Some("no-store"));
    let body = &page.body;
    assert!(!body.contains("http-equiv=\"refresh\""), "{body}");
    assert!(
        body.contains("<form method=\"post\" action=\"/status/backup\" class=\"fields\">"),
        "{body}"
    );
    assert!(
        body.contains(&format!("name=\"dir\" value=\"{}\"", server.nas.display())),
        "{body}"
    );
    assert!(
        body.contains("name=\"daily\" value=\"on\" checked>"),
        "{body}"
    );
    assert!(body.contains("name=\"keep\" value=\"5\""), "{body}");
    assert!(body.contains("<a href=\"/status\">"), "{body}");
    assert!(!body.contains("Not saved"), "{body}");
    assert!(!body.contains(support::PLAYER_TOKEN), "{body}");
    // Without the table: an empty folder, daily off and the default sets to keep.
    let body = start("settings-empty", None).get("/status/backup").body;
    assert!(body.contains("name=\"dir\" value=\"\""), "{body}");
    assert!(body.contains("name=\"daily\" value=\"on\">"), "{body}");
    assert!(body.contains("name=\"keep\" value=\"2\""), "{body}");
}

#[test]
fn a_save_changes_the_config_file_and_redirects_to_the_settings() {
    let server = start("save", None);
    let before = server.config_text();
    let page = server.save(&format!("dir={}&daily=on&keep=3", encoded(&server.nas)));
    assert_eq!(page.status, 303, "{page:?}");
    assert_eq!(page.header("location"), Some("/status/backup"));
    let saved = config::backup(&server.config.path).unwrap().unwrap();
    assert_eq!(saved.dir, server.nas);
    assert!(saved.daily);
    assert_eq!(saved.keep, 3);
    assert!(server.config_text().starts_with(&before));
    // The page reads the file again, with no restart.
    let body = server.get("/status/backup").body;
    assert!(body.contains("name=\"keep\" value=\"3\""), "{body}");
    // An unchecked box is absent from the form: daily goes off.
    let page = server.save(&format!("dir={}&keep=3", encoded(&server.nas)));
    assert_eq!(page.status, 303, "{page:?}");
    assert!(!config::backup(&server.config.path).unwrap().unwrap().daily);
    // Saving asks for no backup.
    assert!(!server.requests.pending());
}

#[test]
fn a_refused_save_shows_the_form_again_with_what_was_sent() {
    let server = start("refused", Some("keep = 4\n"));
    let before = server.config_text();
    let missing = server.nas.join("not-mounted");
    let nas = encoded(&server.nas);
    for (body, says, dir) in [
        (
            "dir=backups&keep=2".to_string(),
            "must be an absolute path",
            "backups".to_string(),
        ),
        (
            format!("dir={}&keep=2", encoded(&missing)),
            "isn&#39;t a folder that exists now",
            missing.display().to_string(),
        ),
        (
            "dir=&keep=2".to_string(),
            "Fill in the folder",
            String::new(),
        ),
        (
            format!("dir={nas}&keep=0"),
            "from 1 to 100",
            server.nas.display().to_string(),
        ),
        (
            format!("dir={nas}&keep=101"),
            "from 1 to 100",
            server.nas.display().to_string(),
        ),
        (
            format!("dir={nas}&keep=%2B3"),
            "from 1 to 100",
            server.nas.display().to_string(),
        ),
    ] {
        let page = server.save(&body);
        assert_eq!(page.status, 400, "{body}: {page:?}");
        assert!(page.body.contains("<strong>Not saved</strong>"), "{body}");
        assert!(page.body.contains(says), "{body}: {}", page.body);
        assert!(
            page.body.contains(&format!("name=\"dir\" value=\"{dir}\"")),
            "{body}: {}",
            page.body
        );
        assert!(!page.body.contains("http-equiv=\"refresh\""), "{body}");
        assert_eq!(server.config_text(), before, "{body}");
    }
    assert!(!missing.exists());
    // A field the form doesn't have, or one twice, is refused too.
    for body in [
        format!("dir={nas}&keep=2&x=1"),
        format!("dir={nas}&dir={nas}&keep=2"),
        format!("dir={nas}&keep=2&daily=yes"),
    ] {
        let page = server.save(&body);
        assert_eq!(page.status, 400, "{body}: {page:?}");
        assert_eq!(server.config_text(), before, "{body}");
    }
}

#[test]
fn a_refused_form_shows_a_config_that_can_t_be_read() {
    let server = start("refused-unreadable", Some("keep = 4\n"));
    let broken = format!("{}unknown_key = 1\n", server.config_text());
    fs::write(&server.config.path, &broken).unwrap();
    for body in ["dir=%zz&keep=2", "dir=%2F&keep=2&x=1"] {
        let page = server.save(body);
        assert_eq!(page.status, 400, "{body}: {page:?}");
        assert!(page.body.contains("<strong>Not saved</strong>"), "{body}");
        assert!(
            page.body
                .contains("<strong>The config can&#39;t be read</strong>"),
            "{body}: {}",
            page.body
        );
        assert!(page.body.contains("unknown key"), "{body}: {}", page.body);
        assert_eq!(server.config_text(), broken, "{body}");
    }
}

#[test]
fn a_folder_name_with_markup_in_it_is_escaped_everywhere() {
    let server = start("escaped", None);
    let odd = server.nas.join("a<b\"c&d");
    fs::create_dir(&odd).unwrap();
    let page = server.save(&format!("dir={}&keep=2", encoded(&odd)));
    assert_eq!(page.status, 303, "{page:?}");
    let escaped = format!("{}/a&lt;b&quot;c&amp;d", server.nas.display());
    let body = server.get("/status/backup").body;
    assert!(body.contains(&format!("value=\"{escaped}\"")), "{body}");
    assert!(!body.contains("a<b"), "{body}");
    let body = server.get("/status").body;
    assert!(body.contains(&format!("<dd>{escaped}</dd>")), "{body}");
    assert!(!body.contains("a<b"), "{body}");
    // In a refusal too.
    let page = server.save(&format!("dir={}x&keep=2", encoded(&odd)));
    assert_eq!(page.status, 400);
    assert!(!page.body.contains("a<b"), "{}", page.body);
    assert!(page.body.contains(&format!("{escaped}x")), "{}", page.body);
}

#[test]
fn the_form_s_pluses_and_escapes_are_decoded_and_bad_ones_refused() {
    let server = start("decoding", None);
    let spaced = server.nas.join("my backups");
    fs::create_dir(&spaced).unwrap();
    // `+` is a space and `%2F` a slash.
    let body = format!(
        "dir={}%2Fmy+backups&keep=2",
        encoded(&server.nas).replace("%2F", "/")
    );
    let page = server.save(&body);
    assert_eq!(page.status, 303, "{page:?}");
    assert_eq!(
        config::backup(&server.config.path).unwrap().unwrap().dir,
        spaced
    );
    let before = server.config_text();
    for (body, says) in [
        ("dir=%2&keep=2", "two hex digits"),
        ("dir=%zz&keep=2", "two hex digits"),
        ("dir=%FF&keep=2", "UTF-8"),
    ] {
        let page = server.save(body);
        assert_eq!(page.status, 400, "{body}: {page:?}");
        assert!(page.body.contains(says), "{body}: {}", page.body);
        assert_eq!(server.config_text(), before, "{body}");
    }
}

#[test]
fn the_run_button_asks_for_a_backup_and_needs_the_folder_first() {
    let server = start("run", Some(""));
    let page = fetch(server.addr, &post_with("/status/backup/run", &FORM, ""));
    assert_eq!(page.status, 303, "{page:?}");
    assert_eq!(page.header("location"), Some("/status"));
    assert!(server.requests.pending());
    let server = start("run-no-table", None);
    let page = fetch(server.addr, &post_with("/status/backup/run", &FORM, ""));
    assert_eq!(page.status, 400, "{page:?}");
    assert_eq!(
        page.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    assert!(page.body.contains("set the folder"), "{}", page.body);
    assert!(!server.requests.pending());
}

#[test]
fn the_forms_are_taken_only_from_the_service_s_own_page() {
    let server = start("origin", Some(""));
    let before = server.config_text();
    let body = format!("dir={}&daily=on&keep=9", encoded(&server.nas));
    let refused = [
        None,
        Some("Origin: null"),
        Some("Origin: http://other"),
        Some("Origin: http://test:8080"),
        Some("Origin: https://test"),
        Some("Origin: http://test.evil"),
        Some("Origin: http://tes"),
    ];
    for origin in refused {
        for path in ["/status/backup", "/status/backup/run"] {
            let headers: Vec<&str> = origin.into_iter().collect();
            let page = fetch(server.addr, &post_with(path, &headers, &body));
            assert_eq!(page.status, 403, "{origin:?} {path}: {page:?}");
            assert_eq!(
                page.header("content-type"),
                Some("text/html; charset=utf-8")
            );
            assert!(page.body.contains("Origin"), "{}", page.body);
        }
    }
    // Two Origin headers are refused, even if one is right.
    let page = fetch(
        server.addr,
        &post_with(
            "/status/backup/run",
            &["Origin: http://test", "Origin: http://other"],
            "",
        ),
    );
    assert_eq!(page.status, 403, "{page:?}");
    assert_eq!(server.config_text(), before);
    assert!(!server.requests.pending());
    // The scheme and the host compare without regard to case, and a port that matches the
    // Host header's is the same origin.
    let page = fetch(
        server.addr,
        &post_with("/status/backup/run", &["Origin: HTTP://TEST"], ""),
    );
    assert_eq!(page.status, 303, "{page:?}");
    let raw = format!(
        "POST /status/backup HTTP/1.1\r\nHost: test:7878\r\nOrigin: http://test:7878\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    assert_eq!(fetch(server.addr, raw.as_bytes()).status, 303);
    assert_eq!(
        config::backup(&server.config.path).unwrap().unwrap().keep,
        9
    );
}

/// A POST of the run form with `host` as its `Host` and `http://<host>` as its `Origin`.
fn run_from(host: &str) -> Vec<u8> {
    format!(
        "POST /status/backup/run HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\n\
         Content-Length: 0\r\n\r\n"
    )
    .into_bytes()
}

#[test]
fn the_forms_are_taken_only_at_a_host_a_public_name_can_t_be() {
    let server = start("host", Some(""));
    for host in [
        "192.168.1.20",
        "192.168.1.20:7878",
        "[fe80::1]",
        "[::1]:7878",
        "localhost",
        "LOCALHOST:7878",
        "mbp2021.local",
        "MBP2021.Local:7878",
        "mbp2021",
        "mbp2021:7878",
    ] {
        let page = fetch(server.addr, &run_from(host));
        assert_eq!(page.status, 303, "{host}: {page:?}");
    }
    // A page on a name the attacker points at this Mac's address controls both headers, so
    // they match; the name itself is refused, on both forms.
    let before = server.config_text();
    let body = format!("dir={}&keep=9", encoded(&server.nas));
    for host in [
        "evil.example:7878",
        "evil.example",
        "local.evil.example",
        "evil.example.local.com",
        "192.168.1.20.evil.example",
        "[fe80::1",
        "fe80::1",
        "evil.example:x",
    ] {
        for path in ["/status/backup", "/status/backup/run"] {
            let raw = format!(
                "POST {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let page = fetch(server.addr, raw.as_bytes());
            assert_eq!(page.status, 403, "{host} {path}: {page:?}");
        }
    }
    assert_eq!(server.config_text(), before);
}

#[test]
fn every_other_post_keeps_the_bearer_first() {
    let server = start("bearer", Some(""));
    for path in [
        "/status/backup/",
        "/status/backup/run/x",
        "/v1/ping",
        "/status",
    ] {
        let reply = send(server.addr, &post_with(path, &FORM, "{}"));
        assert_eq!(reply.status, 401, "{path}: {reply:?}");
        assert_eq!(reply.code(), "unauthorized");
    }
    // A form path with the bearer is still a form: without its Origin, refused.
    let page = fetch(server.addr, &post("/status/backup/run", ""));
    assert_eq!(page.status, 403, "{page:?}");
}

#[test]
fn each_path_says_which_methods_it_takes() {
    let server = start("methods", Some(""));
    for (method, path, allow) in [
        ("PUT", "/status/backup", "GET, POST"),
        ("HEAD", "/status/backup", "GET, POST"),
        ("GET", "/status/backup/run", "POST"),
        ("GET", "/status/backup?x=1", "POST"),
        ("GET", "/status/backup/", "POST"),
        ("DELETE", "/status", "GET"),
    ] {
        let raw = format!("{method} {path} HTTP/1.1\r\nHost: test\r\n\r\n");
        let reply = send(server.addr, raw.as_bytes());
        assert_eq!(reply.status, 405, "{method} {path}: {reply:?}");
        assert_eq!(reply.header("allow"), Some(allow), "{method} {path}");
        assert_eq!(reply.code(), "method_not_allowed");
    }
}

#[test]
fn a_form_body_over_a_few_kb_is_refused_unread() {
    let server = start("too-large", Some(""));
    let body = format!("dir={}&keep=2", "a".repeat(5000));
    let reply = send(server.addr, &post_with("/status/backup", &FORM, &body));
    assert_eq!(reply.status, 400, "{reply:?}");
    assert_eq!(reply.code(), "too_large");
}
