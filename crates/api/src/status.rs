//! `GET /status`: the owner's status page, HTML for a browser on the LAN, open without a
//! sign-in (ADR 0031). It shows `features::status`, the numbers
//! `sync status` prints, one card for each part of the service, the scores and the backups
//! included, in the look `page` gives every page (ADR 0041).

use config::Config;
use features::clock::Clock;
use features::status::{self, Counted, RequestKind, Status, Tier};

use crate::backup;
use crate::page::{self, Badge, Tab, escape, item};
use crate::reply::Reply;

/// The page's path.
pub(crate) const PATH: &str = "/status";

/// Answers `GET /status` with the page, the sync's counts from `counted` while they are
/// recent.
pub(crate) fn answer(config: &Config, clock: &dyn Clock, counted: &Counted) -> Reply {
    let (code, body) = match status::read(config, clock, counted) {
        Ok(status) => (200, sections(&status)),
        Err(error) => (
            500,
            page::alert("The status couldn't be read", &error.to_string()),
        ),
    };
    Reply::html(code, vec![], page::document(Tab::Status, &body))
}

/// One card for each part of the service, written as HTML.
fn sections(status: &Status) -> String {
    community_sync(status) + &dumps(status) + &scores(status) + &backups(status)
}

/// A definition list of `items`, each already a `<dt>`/`<dd>` pair.
fn list(items: &str) -> String {
    ["<dl>\n", items, "</dl>\n"].concat()
}

/// A part of a card under a rule, with `heading` over `body` when it has one.
fn part(heading: &str, body: &str) -> String {
    let heading = if heading.is_empty() {
        String::new()
    } else {
        format!("<h3>{heading}</h3>\n")
    };
    format!("<div class=\"card-part\">\n{heading}{body}</div>\n")
}

/// A table of `rows` under `head`, a header row or nothing, in a box that scrolls sideways
/// on a narrow screen.
fn table(head: &str, rows: &str) -> String {
    let head = if head.is_empty() {
        String::new()
    } else {
        format!("<thead>{head}</thead>\n")
    };
    format!("<div class=\"table\"><table>\n{head}<tbody>\n{rows}</tbody>\n</table></div>\n")
}

/// The backups' card (ADR 0039): when they run, the folder and how many sets are kept,
/// the newest set, whether one runs and the last failure; a link to the settings page and
/// the "Back up now" button (ADR 0040).
fn backups(status: &Status) -> String {
    let state = &status.backup;
    let mut items = String::new();
    let look = match &state.settings {
        Err(error) => {
            items += &item(
                Tab::Backups.name(),
                &format!("the config can't be read: {}", escape(error)),
            );
            Badge::Failed
        }
        Ok(None) => {
            items += &item(Tab::Backups.name(), "off: the config has no [backup] table");
            Badge::Quiet
        }
        Ok(Some(settings)) => {
            items += &item("Folder", &escape(&settings.dir.display().to_string()));
            items += &item("Sets kept", &settings.keep.to_string());
            if settings.daily {
                Badge::On
            } else {
                Badge::Quiet
            }
        }
    };
    if let Some(newest) = status.backup_newest_words() {
        items += &item("Newest set", &escape(&newest));
    }
    items += &item("Running", &escape(&state.running_words()));
    items += &item("Last failure", &escape(&status.backup_failure_words()));
    let actions = [
        &page::badge(look, state.mode_words()),
        "<a class=\"button button-outline button-sm\" href=\"",
        backup::PATH,
        "\">Settings</a><form method=\"post\" action=\"",
        backup::RUN_PATH,
        "\"><button class=\"button button-sm\" type=\"submit\">Back up now</button></form>",
    ]
    .concat();
    page::card(
        "backups",
        Tab::Backups.name(),
        "Gzipped copies of the databases that can't be rebuilt.",
        &actions,
        &list(&items),
    )
}

/// The scores' card: the list in use, whether a rebuild runs, and the history of plays the
/// lately list is scored from.
fn scores(status: &Status) -> String {
    let items = item("List", &escape(&status.scores_words()))
        + &item("Rebuilding", &escape(&status.scores.running_words()))
        + &item("History of plays", &escape(&status.scores.history_words()));
    page::card(
        "scores",
        "Scores",
        "The library's recommendation list.",
        "",
        &list(&items),
    )
}

/// The community sync's card.
fn community_sync(status: &Status) -> String {
    let sync = &status.sync;
    let p = &sync.progress;
    let mut actions = String::new();
    if p.paused {
        actions += &page::badge(Badge::Quiet, "Paused");
    }
    actions += &if sync.running {
        page::badge(Badge::On, "Running")
    } else {
        page::badge(Badge::Quiet, "Not running")
    };
    let mut html = String::new();
    let mut items = String::new();
    if sync.other_shape {
        items += &item("Database", &escape(status::OTHER_SHAPE));
    }
    if let Some(since) = p.yielding_since {
        items += &item(
            "Yielding to another client",
            &format!("for {}", status.ago(since)),
        );
    }
    items += &item(
        "Discogs requests in the last hour",
        &sync.requests.to_string(),
    );
    match &p.last_error {
        Some((at, message)) => {
            html += &page::alert(&format!("Last error, {} ago", status.ago(*at)), message);
        }
        None => items += &item("Last error", "none"),
    }
    items += &item("Time left", &sync.time_left());
    html += &list(&items);
    let rows = [
        ("Library", p.library),
        ("Candidates", p.candidates),
        ("Lists", p.lists),
    ]
    .map(|(name, counts)| {
        format!(
            "<tr><th>{name}</th><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
            counts.queued, counts.with_values, counts.failed, counts.gone, counts.due
        )
    })
    .concat();
    html += &part(
        "",
        &table(
            "<tr><th></th><th>Queued</th><th>With values</th><th>Failed</th>\
             <th>Gone</th><th>Due for refresh</th></tr>",
            &rows,
        ),
    );
    html += &queue(status);
    if !p.failures.is_empty() {
        let mut rows = String::from("<ul class=\"rows\">\n");
        for (release_id, error) in &p.failures {
            rows += &[
                "<li><span>release ",
                &release_id.to_string(),
                "</span><span class=\"meta\">",
                &escape(error),
                "</span></li>\n",
            ]
            .concat();
        }
        rows += "</ul>\n";
        html += &part("Failed releases, newest first", &rows);
    }
    page::card(
        "community-sync",
        "Community sync",
        "Ratings, owners and wants fetched from the Discogs API.",
        &actions,
        &html,
    )
}

/// The queue's parts of the sync's card: what is waiting in each tier, the requests the
/// sync sends next, and the ones it fetched last.
fn queue(status: &Status) -> String {
    let queue = &status.sync.queue;
    let mut rows = String::new();
    for (tier, count) in &queue.tiers {
        rows += &[
            "<tr><th>",
            tier.name(),
            "</th><td>",
            &count.to_string(),
            "</td></tr>\n",
        ]
        .concat();
    }
    let mut html = part("Waiting, by tier", &table("", &rows));
    let next = if queue.next.is_empty() {
        "<p class=\"muted\">Nothing never fetched is due; the sync refreshes the oldest \
         values.</p>\n"
            .to_string()
    } else {
        let mut rows = String::from("<ol class=\"rows\">\n");
        for (request, tier, priority) in &queue.next {
            let why = match tier {
                Tier::Library => String::new(),
                // An asked request's priority is when its list was asked for.
                #[expect(clippy::cast_possible_truncation, reason = "a time in seconds")]
                Tier::Asked => format!(", list asked for {} ago", status.ago(*priority as i64)),
                // A discography's is when it was asked for too, to the nanosecond.
                #[expect(clippy::cast_possible_truncation, reason = "a time in seconds")]
                Tier::Discography => format!(
                    ", discography asked for {} ago",
                    status.ago(*priority as i64)
                ),
                _ => format!(", priority {priority:.3}"),
            };
            rows += &[
                "<li><span>",
                &link(*request),
                "</span><span class=\"meta\">",
                tier.name(),
                &why,
                "</span></li>\n",
            ]
            .concat();
        }
        rows + "</ol>\n"
    };
    html += &part("Next up", &next);
    if !queue.recent.is_empty() {
        let mut rows = String::from("<ul class=\"rows\">\n");
        for fetched in &queue.recent {
            let title = fetched
                .title
                .as_ref()
                .map_or_else(String::new, |title| [": ", &escape(title)].concat());
            let values = fetched
                .values
                .map_or_else(String::new, |(average, count, have)| {
                    format!("rated {average:.2} by {count}, {have} own it, ")
                });
            let error = fetched.error.as_ref().map_or_else(String::new, |error| {
                ["failed: ", &escape(error), ", "].concat()
            });
            rows += &[
                "<li><span>",
                &link(fetched.request),
                &title,
                "</span><span class=\"meta\">",
                &values,
                &error,
                fetched.tier.name(),
                ", ",
                &status.ago(fetched.at),
                " ago</span></li>\n",
            ]
            .concat();
        }
        rows += "</ul>\n";
        html += &part("Fetched last", &rows);
    }
    html
}

/// A request as a link to its page on Discogs.
fn link(request: status::Request) -> String {
    let kind = match request.kind {
        RequestKind::Release => "release",
        RequestKind::ArtistReleases => "artist",
        RequestKind::MasterVersions => "master",
    };
    page::discogs_link(kind, request.id, &request.to_string())
}

/// The dumps' and the import's card: the folder and its newest complete set, whether an
/// import runs, the catalog in use, a build in progress, and each dump's records.
fn dumps(status: &Status) -> String {
    let dumps = &status.dumps;
    let mut items = String::new();
    match &dumps.dir {
        None => items += &item("Dumps folder", "off: the config has no [dumps] table"),
        Some(dir) => {
            items += &item("Dumps folder", &escape(&dir.display().to_string()));
            let newest = match &dumps.newest_set {
                Ok(Some(date)) => escape(date),
                Ok(None) => "none".to_string(),
                Err(error) => format!("the folder can't be read: {}", escape(error)),
            };
            items += &item("Newest complete set", &newest);
        }
    }
    items += &item("Fetch or import running", &escape(&dumps.running_words()));
    items += &item("Catalog", &escape(&status.catalog_words()));
    if let Some(build) = status.build_words() {
        items += &item("Build", &escape(&build));
    }
    let mut html = list(&items);
    let rows = dumps.rows();
    if !rows.is_empty() {
        let rows: String = rows
            .iter()
            .map(|row| {
                [
                    "<tr><th>",
                    row.dump,
                    "</th><td>",
                    &row.counts(),
                    "</td></tr>\n",
                ]
                .concat()
            })
            .collect();
        html += &part("", &table("<tr><th>Dump</th><th>Records</th></tr>", &rows));
    }
    page::card(
        "dumps",
        "Dumps and import",
        "The monthly Discogs dumps and the catalog built from them.",
        "",
        &html,
    )
}
