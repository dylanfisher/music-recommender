//! `GET /status/recommendations`: the library's recommendations for the owner's browser
//! (ADR 0044), open without a sign-in as the status page is (ADR 0031), in the look `page`
//! gives every page (ADR 0041). It reads the stored list through `features::list`, as
//! `POST /v1/recommendations` does, and changes nothing.

use std::collections::HashMap;

use config::Config;
use features::candidate::Candidate;
use features::clock::Clock;
use features::community::{self, Values};
use features::list::{Filter, List, ListError, Of};
use features::reason;
use features::rescore::Listed;
use features::sort::{self, Sort};
use features::today;

use crate::page::{self, Tab, escape};
use crate::reply::Reply;

/// The page's path.
pub(crate) const PATH: &str = "/status/recommendations";

/// How many of the list's albums the page shows, from the top of the day's pool.
const SHOWN: usize = 100;
const _: () = assert!(SHOWN <= today::POOL);

/// How many of the list's missing albums, by the library's artists, the page shows.
const MISSING: usize = 25;

/// Answers `GET /status/recommendations` with the page: the list's albums, or why there is
/// no list, with a 200; a list that can't be read is a 500 with the error.
pub(crate) fn answer(config: &Config, clock: &dyn Clock) -> Reply {
    let (code, body) = match sections(config, clock) {
        Ok(body) => (200, body),
        Err(error) => (
            500,
            page::alert("The recommendations couldn't be read", &error),
        ),
    };
    Reply::html(code, vec![], page::document(Tab::Recommendations, &body))
}

/// The page's cards, or the error that stopped the read.
fn sections(config: &Config, clock: &dyn Clock) -> Result<String, String> {
    let list = match List::open(config, clock, &Of::Library, &mut |line| println!("{line}")) {
        Ok(list) => list,
        Err(error) => return state(&error).ok_or_else(|| error.to_string()),
    };
    // The list shown is the top of the pool the day's albums are drawn from.
    let pool = list
        .albums(&Filter::default(), false, Sort::Score, 0, today::POOL)
        .map_err(|error| error.to_string())?
        .items;
    let shown = &pool[..pool.len().min(SHOWN)];
    // One reading of the clock, so the date shown is the draw's across midnight.
    let now = clock.now();
    let date = today::date(now);
    let drawn = today::draw(&pool, now);
    let lacking = list
        .albums(&Filter::default(), true, Sort::Score, 0, MISSING)
        .map_err(|error| error.to_string())?
        .items;
    let values = values(
        config,
        shown.iter().chain(drawn.iter().copied()).chain(&lacking),
    )?;
    let today_card = albums(
        "today",
        "Today",
        &format!(
            "Up to {} albums drawn for {date} (UTC) from the first {} of the list, the higher \
             places more often, one an artist and two a label. Another draw tomorrow.",
            today::DRAWN,
            today::POOL
        ),
        drawn.iter().copied(),
        &values,
    );
    let list_card = albums(
        "list",
        "Recommended",
        &format!(
            "The first {SHOWN} albums of the library's list, best first: at most 3 of an \
             artist and of a label, and none you marked."
        ),
        shown,
        &values,
    );
    let missing_card = albums(
        "missing",
        "Missing",
        &format!(
            "The first {MISSING} albums of the list by artists the library has, which it \
             doesn't have."
        ),
        &lacking,
        &values,
    );
    Ok(today_card + &list_card + &missing_card)
}

/// The card for a list that isn't there to show, in the words `POST /v1/recommendations`
/// refuses with; `None` for an error reading it.
fn state(error: &ListError) -> Option<String> {
    let title = match error {
        ListError::NoCatalog | ListError::OtherCatalog => "No catalog",
        ListError::NoProfile => "No profile",
        ListError::NoList => "Not scored yet",
        ListError::Stale { rebuilding: true } => "Being scored",
        ListError::Stale { rebuilding: false } => "Out of date",
        _ => return None,
    };
    Some(page::card(
        "state",
        title,
        &escape(&error.to_string()),
        "",
        "",
    ))
}

/// The community values the sync has for the representatives of `albums`, by release id:
/// those fetched, and those of an earlier fetch of a release that failed since.
fn values<'a>(
    config: &Config,
    albums: impl Iterator<Item = &'a Listed>,
) -> Result<HashMap<u64, Values>, String> {
    let ids: Vec<u64> = albums.filter_map(|album| album.representative).collect();
    let stored = community::stored(config, &ids).map_err(|error| error.to_string())?;
    Ok(ids
        .into_iter()
        .zip(stored)
        .filter_map(|(id, stored)| sort::values(&stored).map(|values| (id, values)))
        .collect())
}

/// A card `id` titled `title` holding `albums` as rows, each with its values from `values`.
fn albums<'a>(
    id: &str,
    title: &str,
    description: &str,
    albums: impl IntoIterator<Item = &'a Listed>,
    values: &HashMap<u64, Values>,
) -> String {
    let rows: String = albums
        .into_iter()
        .map(|album| row(album, album.representative.and_then(|id| values.get(&id))))
        .collect();
    let body = if rows.is_empty() {
        "<p class=\"muted\">No albums.</p>\n".to_string()
    } else {
        format!("<ol class=\"rows albums\">\n{rows}</ol>\n")
    };
    page::card(id, title, description, "", &body)
}

/// One album as a row: its rank in the list, its title linked to its Discogs page and its
/// year; its artists; its label and styles; each reason's words; and at the right its
/// rating with its votes, have and want, when the sync has fetched them.
fn row(album: &Listed, values: Option<&Values>) -> String {
    let (kind, id) = match album.scored.candidate {
        Candidate::Master(id) => ("master", id),
        Candidate::Release(id) => ("release", id),
    };
    let year = album.year.map_or_else(String::new, |year| {
        format!(" <span class=\"muted\">{year}</span>")
    });
    let artists: Vec<String> = album
        .artists
        .iter()
        .map(|artist| reason::name(artist, "artist"))
        .collect();
    let styles: Vec<String> = album
        .styles
        .iter()
        .map(|style| reason::name(style, "style"))
        .collect();
    let about: Vec<String> = album
        .label
        .iter()
        .map(|label| reason::name(label, "label"))
        .chain((!styles.is_empty()).then(|| styles.join(", ")))
        .collect();
    let about = if about.is_empty() {
        String::new()
    } else {
        format!(
            "<span class=\"muted\">{}</span>",
            escape(&about.join(" · "))
        )
    };
    let reasons: String = album
        .scored
        .reasons
        .iter()
        .map(|reason| {
            [
                "<span class=\"reason\">",
                &escape(&reason::words(&reason.connection)),
                "</span>",
            ]
            .concat()
        })
        .collect();
    let community = values.map_or_else(String::new, |values| {
        let rating = if values.rating_count == 0 {
            "not rated".to_string()
        } else {
            format!(
                "rated {:.2} by {}",
                values.rating_average, values.rating_count
            )
        };
        format!(
            "<span class=\"meta\">{rating}<br>{} have · {} want</span>",
            values.have, values.want
        )
    });
    format!(
        "<li><div class=\"album\"><span><span class=\"muted\">{}.</span> {}{year}</span>\
         <span>{}</span>{about}{reasons}</div>{community}</li>\n",
        album.rank,
        page::discogs_link(kind, id, &album.title),
        escape(&artists.join(", ")),
    )
}
