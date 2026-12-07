//! `GET /status/recommendations` and its sections' pages: the library's recommendations for
//! the owner's browser (ADRs 0044 and 0046), open without a sign-in as the status page is
//! (ADR 0031), in the look `page` gives every page (ADR 0041). The overview shows the head of
//! each section and a page below it shows one section whole. They read the stored list
//! through `features::list`, as `POST /v1/recommendations` does, and a GET changes nothing;
//! each album's Download button, and the POST it sends to its page, are `download_button`'s.

use std::collections::HashMap;
use std::time::SystemTime;

use config::Config;
use features::clock::Clock;
use features::community::{self, Stored, Values};
use features::list::{Filter, List, ListError, Of};
use features::reason;
use features::rediscover::RECENT_DAYS;
use features::rescore::Listed;
use features::score::Connection;
use features::sort::{self, Sort};
use features::today;

use crate::download_button::{Presses, Rows};
use crate::page::{self, Tab, escape};
use crate::reply::Reply;

/// The overview's path. Each section's page is below it, at `PATH/<segment>`.
pub(crate) const PATH: &str = "/status/recommendations";

/// How many of each section's albums the overview shows.
const HEAD: usize = 5;

/// How many of the list's albums the Recommended page shows, from the top of the day's pool.
const SHOWN: usize = 100;
const _: () = assert!(SHOWN <= today::POOL);

/// How many of the list's missing albums, by the library's artists, the Missing page shows.
const MISSING: usize = 25;

/// How many of the lately list's albums the Lately page shows.
const LATELY: usize = 25;

/// A section of the recommendations: a card of the overview and a page of its own. The
/// sub-tabs, the paths a GET reaches, the routes and the overview all take the sections from
/// `ALL`, so a new section is a variant, its place in `ALL` and its arms here.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    Lately,
    Today,
    Recommended,
    Missing,
}

impl Section {
    /// The sections in the order the sub-tabs and the overview show them.
    const ALL: [Self; 4] = [Self::Lately, Self::Today, Self::Recommended, Self::Missing];

    /// The last part of its page's path, and its card's id.
    fn segment(self) -> &'static str {
        match self {
            Self::Lately => "lately",
            Self::Today => "today",
            Self::Recommended => "recommended",
            Self::Missing => "missing",
        }
    }

    /// Its name, in the sub-tabs and as its card's title.
    fn title(self) -> &'static str {
        match self {
            Self::Lately => "Lately",
            Self::Today => "Today",
            Self::Recommended => "Recommended",
            Self::Missing => "Missing",
        }
    }

    /// What its card says it holds, for the day `date`.
    fn description(self, date: &str) -> String {
        match self {
            Self::Lately => format!(
                "The first {LATELY} albums of the list scored from what you played in the last \
                 {RECENT_DAYS} days, the most played and the latest counting most: at most 3 \
                 of an artist and of a label, and none you marked."
            ),
            Self::Today => format!(
                "Up to {} albums drawn for {date} (UTC) from the first {} of the list, the \
                 higher places more often, one an artist and two a label. Another draw \
                 tomorrow.",
                today::DRAWN,
                today::POOL
            ),
            Self::Recommended => format!(
                "The first {SHOWN} albums of the library's list, best first: at most 3 of an \
                 artist and of a label, and none you marked."
            ),
            Self::Missing => format!(
                "The first {MISSING} albums of the list by artists the library has, which it \
                 doesn't have."
            ),
        }
    }

    /// What its card on the overview says it shows, its head, for the day `date`. The whole
    /// description is its page's.
    fn head_description(self, date: &str) -> String {
        match self {
            Self::Lately => format!(
                "Albums like what you played in the last {RECENT_DAYS} days: the first {HEAD}."
            ),
            Self::Today => format!("The albums drawn for {date} (UTC): its {HEAD} highest places."),
            Self::Recommended => {
                format!("The library's list, best first: its first {HEAD} albums.")
            }
            Self::Missing => format!(
                "The list's albums by artists the library has, which it doesn't have: the \
                 first {HEAD}."
            ),
        }
    }

    /// Its first `limit` albums, of the library's `list` or as `lately` holds them, the day's
    /// draw for the time `now`. Each section reads only what it shows, but Today, which
    /// draws from the whole pool.
    fn albums(
        self,
        list: &List,
        lately: Option<&Lately>,
        now: SystemTime,
        limit: usize,
    ) -> Result<Vec<Listed>, String> {
        Ok(match self {
            Self::Lately => lately.map_or_else(Vec::new, |lately| lately.albums().to_vec()),
            Self::Today => {
                let pool = read(list, false, today::POOL)?;
                today::draw(&pool, now)
                    .into_iter()
                    .take(limit)
                    .cloned()
                    .collect()
            }
            Self::Recommended => read(list, false, limit)?,
            Self::Missing => read(list, true, limit)?,
        })
    }

    /// The line its card shows when it has no albums to show; the lately list's says why.
    fn none(self, lately: Option<&Lately>) -> String {
        match (self, lately) {
            (Self::Lately, Some(lately)) => lately.none(),
            _ => "No albums.".to_string(),
        }
    }

    /// The words of its rows' reasons: the lately list's name what was played.
    fn words(self) -> fn(&Connection) -> String {
        match self {
            Self::Lately => reason::lately_words,
            Self::Today | Self::Recommended | Self::Missing => reason::words,
        }
    }

    /// How many albums its page shows; [`View::shows`] says how many a page shows of it.
    fn whole(self) -> usize {
        match self {
            Self::Lately => LATELY,
            Self::Today => today::DRAWN,
            Self::Recommended => SHOWN,
            Self::Missing => MISSING,
        }
    }

    fn path(self) -> String {
        format!("{PATH}/{}", self.segment())
    }
}

/// The first `limit` albums of `list`, of its missing albums when `missing`.
fn read(list: &List, missing: bool, limit: usize) -> Result<Vec<Listed>, String> {
    list.albums(&Filter::default(), missing, Sort::Score, 0, limit)
        .map(|page| page.items)
        .map_err(|error| error.to_string())
}

/// The lately list as its card shows it (ADR 0045). Its failure stays on its card, so the
/// overview's other cards still show.
enum Lately {
    /// Its first albums, of a list scored from albums played.
    Scored(Vec<Listed>),
    /// Scored from no album: none was played in the last `RECENT_DAYS` days.
    NothingPlayed,
    /// No list kept, or one the next rebuild replaces.
    NotScored,
    /// The list couldn't be read, for this reason.
    Failed(String),
}

impl Lately {
    /// The first `limit` albums of the lately list opened from the library's `list`.
    fn read(list: &List, limit: usize) -> Self {
        let lately = match list.lately() {
            Ok(Some(lately)) => lately,
            Ok(None) => return Self::NotScored,
            Err(error) => return Self::Failed(error.to_string()),
        };
        match lately.computed().played {
            Some(0) => Self::NothingPlayed,
            Some(_) => read(&lately, false, limit).map_or_else(Self::Failed, Self::Scored),
            None => Self::Failed(
                "the lately list doesn't say how many albums it was scored from".to_string(),
            ),
        }
    }

    fn albums(&self) -> &[Listed] {
        match self {
            Self::Scored(albums) => albums,
            Self::NothingPlayed | Self::NotScored | Self::Failed(_) => &[],
        }
    }

    /// The line its card shows when it has no albums.
    fn none(&self) -> String {
        match self {
            Self::Scored(_) => "No albums.".to_string(),
            Self::NothingPlayed => format!("Nothing was played in the last {RECENT_DAYS} days."),
            Self::NotScored => "Not scored yet: the list of what was played lately is scored \
                                with the next rebuild."
                .to_string(),
            Self::Failed(error) => format!("The lately list couldn't be read: {error}"),
        }
    }
}

/// One of the recommendations' pages: the overview, or a section's.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    Overview,
    Section(Section),
}

impl View {
    /// The pages in the sub-tabs' order.
    fn all() -> impl Iterator<Item = Self> {
        std::iter::once(Self::Overview).chain(Section::ALL.map(Self::Section))
    }

    /// The page at `path`, matched whole, if there is one.
    pub(crate) fn at(path: &str) -> Option<Self> {
        match place(path) {
            Place::Page(view) => Some(view),
            Place::Missing | Place::Outside => None,
        }
    }

    /// Its path, where a GET reads it and its Download buttons post.
    pub(crate) fn path(self) -> String {
        match self {
            Self::Overview => PATH.to_string(),
            Self::Section(section) => section.path(),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Section(section) => section.title(),
        }
    }

    /// The sections on it: all of them on the overview, its own on a section's page.
    fn sections(self) -> impl Iterator<Item = Section> {
        Section::ALL
            .into_iter()
            .filter(move |&section| self == Self::Overview || self == Self::Section(section))
    }

    /// How many of `section`'s albums it shows: the first `HEAD` on the overview, the whole
    /// section on its page.
    fn shows(self, section: Section) -> usize {
        match self {
            Self::Overview => HEAD,
            Self::Section(_) => section.whole(),
        }
    }

    /// Its name in the page's title, before the tab's: none for the overview, which is the
    /// tab's own page.
    fn title(self) -> Option<&'static str> {
        match self {
            Self::Overview => None,
            Self::Section(_) => Some(self.name()),
        }
    }
}

/// The pages' paths, the overview's first.
pub(crate) fn paths() -> impl Iterator<Item = String> {
    View::all().map(View::path)
}

/// What a path is to the recommendations' pages.
pub(crate) enum Place {
    /// One of them.
    Page(View),
    /// Below the overview's path but none of them, where a GET is a 404.
    Missing,
    /// Not theirs.
    Outside,
}

/// What `path` is to the recommendations' pages, matched whole and without allocating, since
/// every request asks.
pub(crate) fn place(path: &str) -> Place {
    let Some(rest) = path.strip_prefix(PATH) else {
        return Place::Outside;
    };
    if rest.is_empty() {
        return Place::Page(View::Overview);
    }
    let Some(segment) = rest.strip_prefix('/') else {
        return Place::Outside;
    };
    Section::ALL
        .into_iter()
        .find(|section| section.segment() == segment)
        .map_or(Place::Missing, |section| {
            Place::Page(View::Section(section))
        })
}

/// Answers a GET of `view` with its page: the albums, or why there is no list, with a 200;
/// a list that can't be read is a 500 with the error. The sub-tabs are on each, and each
/// album's download, with the notes `presses` left, while the downloads are on.
pub(crate) fn answer(view: View, config: &Config, clock: &dyn Clock, presses: &Presses) -> Reply {
    let (code, cards) = match cards(view, config, clock, presses) {
        Ok(cards) => (200, cards),
        Err(error) => (
            500,
            page::alert("The recommendations couldn't be read", &error),
        ),
    };
    let tabs = page::sub_tabs(
        &format!("{} sections", Tab::Recommendations.name()),
        View::all().map(|other| (other.path(), other.name(), other == view)),
    );
    Reply::html(
        code,
        vec![],
        page::document_of(Tab::Recommendations, view.title(), &(tabs + &cards)),
    )
}

/// The page's cards, or the error that stopped the read: each section's head on the
/// overview, with a link to its page; on a section's page, all it shows.
fn cards(
    view: View,
    config: &Config,
    clock: &dyn Clock,
    presses: &Presses,
) -> Result<String, String> {
    let list = match List::open(config, clock, &Of::Library, &mut |line| println!("{line}")) {
        Ok(list) => list,
        Err(error) => return state(&error).ok_or_else(|| error.to_string()),
    };
    // One reading of the clock, so the date shown is the draw's across midnight.
    let now = clock.now();
    let date = today::date(now);
    // The lately list is read only for a page that shows it, one album past what it shows.
    let lately = view
        .sections()
        .any(|section| section == Section::Lately)
        .then(|| Lately::read(&list, view.shows(Section::Lately) + 1));
    // Each section on the page, read one album past what the page shows of it, which says
    // whether there is more to see on the section's own page.
    let sections = view
        .sections()
        .map(|section| {
            Ok((
                section,
                section.albums(&list, lately.as_ref(), now, view.shows(section) + 1)?,
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let stored = community::stored_by_id(
        &config.data_dir,
        sections
            .iter()
            .flat_map(|(_, albums)| albums)
            .filter_map(|album| album.representative),
    )
    .map_err(|error| error.to_string())?;
    // The downloads failing to read leave the albums without buttons, and one line says why.
    let (downloads, unread) = match Rows::read(
        config,
        clock,
        presses,
        &list,
        view.path(),
        sections
            .iter()
            .flat_map(|(section, albums)| albums.iter().take(view.shows(*section))),
    ) {
        Ok(rows) => (rows, String::new()),
        Err(error) => (None, page::alert("The downloads couldn't be read", &error)),
    };
    let cards: String = sections
        .iter()
        .map(|(section, read)| {
            let section = *section;
            let shows = view.shows(section);
            let whole = view == View::Section(section);
            let description = if whole {
                section.description(&date)
            } else {
                section.head_description(&date)
            };
            let see_all = if read.len() > shows && !whole {
                format!(
                    "<a class=\"button button-outline button-sm\" href=\"{}\">See all</a>",
                    section.path()
                )
            } else {
                String::new()
            };
            albums(
                section.segment(),
                section.title(),
                &description,
                &see_all,
                read.iter().take(shows),
                &stored,
                section.words(),
                &section.none(lately.as_ref()),
                downloads.as_ref(),
            )
        })
        .collect();
    Ok(unread + &cards)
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

/// A card `id` titled `title`, with `actions` at the right of its header, holding `albums`
/// as rows, each with the community values of its representative in `stored` and its
/// reasons in `words` and its download from `downloads`; with no albums, the line `none`.
#[expect(
    clippy::too_many_arguments,
    reason = "a section's card differs from another's in each"
)]
fn albums<'a>(
    id: &str,
    title: &str,
    description: &str,
    actions: &str,
    albums: impl IntoIterator<Item = &'a Listed>,
    stored: &HashMap<u64, Stored>,
    words: fn(&Connection) -> String,
    none: &str,
    downloads: Option<&Rows>,
) -> String {
    let rows: String = albums
        .into_iter()
        .map(|album| {
            let values = album
                .representative
                .and_then(|id| stored.get(&id))
                .and_then(sort::values);
            let download = downloads.map_or_else(String::new, |rows| rows.of(album));
            row(album, values.as_ref(), words, &download)
        })
        .collect();
    let body = if rows.is_empty() {
        format!("<p class=\"muted\">{}</p>\n", escape(none))
    } else {
        format!("<ol class=\"rows albums\">\n{rows}</ol>\n")
    };
    page::card(id, title, description, actions, &body)
}

/// One album as a row: its rank in the list, its title linked to its Discogs page and its
/// year; its artists; its label and styles; each reason's words; and at the right its
/// rating with its votes, have and want, when the sync has fetched them, and `download`.
fn row(
    album: &Listed,
    values: Option<&Values>,
    words: fn(&Connection) -> String,
    download: &str,
) -> String {
    // The feedback's names for a candidate's kind are Discogs's paths for its page.
    let (kind, id) = album.scored.candidate.kind_id();
    let year = album.year.map_or_else(String::new, |year| {
        format!(" <span class=\"muted\">{year}</span>")
    });
    let artists: Vec<String> = album
        .artists
        .iter()
        .map(|artist| reason::name(artist, "artist"))
        .collect();
    let about: Vec<String> = album
        .label
        .iter()
        .map(|label| reason::name(label, "label"))
        .chain((!album.styles.is_empty()).then(|| {
            let styles: Vec<String> = album
                .styles
                .iter()
                .map(|style| reason::name(style, "style"))
                .collect();
            styles.join(", ")
        }))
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
                &escape(&words(&reason.connection)),
                "</span>",
            ]
            .concat()
        })
        .collect();
    let community = match values {
        None => String::new(),
        Some(values) => {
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
        }
    };
    format!(
        "<li><div class=\"album\"><span><span class=\"muted\">{}.</span> {}{year}</span>\
         <span>{}</span>{about}{reasons}</div>{community}{download}</li>\n",
        album.rank,
        page::discogs_link(kind.name(), id, &album.title),
        escape(&artists.join(", ")),
    )
}
