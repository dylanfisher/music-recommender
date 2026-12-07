//! A download job built here rather than by the player (ADR 0047): the album's release fetched
//! from the Discogs API through the sync's pacing, and its reply turned into the snapshot
//! `create` takes, by the player's rules (downloads.md, The release snapshot). The rules are
//! a copy of music-player's `Core/Discogs`: `ApiRelease.fetched` reads the reply as the dump
//! parser reads a release, `ReleaseTracklist.flattenings` gives the one or two tracklists,
//! `ReleaseSnapshot.positions` fills in the positions the release lacks, and
//! `ReleaseSnapshot.init` names the release. A change to one of them there is a change here.

use std::collections::HashSet;
use std::fmt;
use std::time::{Duration, SystemTime};

use catalog::community::Community;
use catalog::discogs::{Catalog, CatalogError, Reading};
use catalog::error::DatabaseError;
use config::Config;
use primitives::date;
use primitives::duration;
use primitives::fold::without_number_suffix;
// The client, for the API, which reaches the Discogs API through here.
pub use sources::discogs::api::Client;
use sources::discogs::api::{Credit, Outcome, Reply, Row, Tracklist};
use sources::discogs::pacing::{FIRST_BACKOFF, MAX_BACKOFF, RATE_LIMITED_WAIT};

use crate::candidate::Candidate;
use crate::clock::Clock;
use crate::download::{MAX_TRACKS, NewJob, Policy, Release, Source, Track};
use crate::sync::{self, REQUESTS_SPAN};

/// The policy a job queued from the recommendations takes: the owner's library is FLAC.
const POLICY: Policy = Policy::Flac;

/// Limits on a reply, which is input from the network, as the player's `ApiLimits`: the rows
/// of the whole tracklist, sub-tracks included; how deep sub-tracks nest; and the characters
/// of one text.
const MAX_ROWS: usize = 2_000;
const MAX_DEPTH: usize = 3;
const MAX_CHARS: usize = 2_000;

/// Why a release can't be queued from the API's reply, in the player's words
/// (`ReleaseSnapshot.Problem`), each naming the release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unfit {
    /// No artist or no title, which the search needs.
    Unnamed(u64),
    /// A tracklist with a track that has no position, or two with the same one, so the
    /// service couldn't say which file is which track.
    Positions(u64),
    /// A tracklist of no tracks or more than `MAX_TRACKS`.
    TrackCount(u64, usize),
    /// A reply past a limit, or for another release. Holds what was wrong.
    Malformed(u64, String),
}

impl fmt::Display for Unfit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unnamed(id) => write!(f, "release {id} has no artist or no title"),
            Self::Positions(id) => write!(
                f,
                "release {id} has tracks without a position, or two with the same one"
            ),
            Self::TrackCount(id, count) => write!(
                f,
                "release {id} has {count} tracks; a download takes 1 to {MAX_TRACKS}"
            ),
            Self::Malformed(id, problem) => {
                write!(
                    f,
                    "Discogs's reply for release {id} can't be used: {problem}"
                )
            }
        }
    }
}

/// Why no job was made for an album.
#[derive(Debug)]
pub enum Problem {
    /// There is no catalog to find a master's main release in.
    NoCatalog,
    /// The catalog has no master with this id, so no main release.
    NoMaster(u64),
    /// The catalog failed.
    Catalog(CatalogError),
    /// The community database, where the sends are paced from, failed.
    Database(DatabaseError),
    /// Discogs didn't send the release. Holds why, in words.
    Fetch(String),
    /// The release's reply doesn't make a snapshot.
    Unfit(Unfit),
    /// Discogs asked for a pause, and no press asks again before this time.
    Held(Duration),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCatalog => f.write_str("no catalog yet, to find the master's main release in"),
            Self::NoMaster(id) => write!(f, "the catalog has no master {id}, so no main release"),
            Self::Catalog(error) => error.fmt(f),
            Self::Database(error) => error.fmt(f),
            Self::Fetch(why) => f.write_str(why),
            Self::Unfit(unfit) => unfit.fmt(f),
            Self::Held(left) => write!(
                f,
                "Discogs asked for a pause; press again in {} s",
                seconds_up(*left)
            ),
        }
    }
}

impl std::error::Error for Problem {}

impl From<CatalogError> for Problem {
    fn from(error: CatalogError) -> Self {
        Self::Catalog(error)
    }
}

impl From<DatabaseError> for Problem {
    fn from(error: DatabaseError) -> Self {
        Self::Database(error)
    }
}

/// The release a download of `candidate` fetches: a release itself, a master its main
/// release. `None` for a master the catalog has no row for.
///
/// # Errors
///
/// When the catalog read fails.
pub(crate) fn release_of(
    catalog: &Catalog,
    candidate: Candidate,
) -> Result<Option<u64>, CatalogError> {
    match candidate {
        Candidate::Release(id) => Ok(Some(id)),
        Candidate::Master(id) => catalog.main_release(id),
    }
}

/// The release a download of `candidate` fetches: a release itself, a master its main
/// release from the catalog.
///
/// # Errors
///
/// When there is no catalog for a master, it has no such master, or the catalog fails.
pub fn release(config: &Config, candidate: Candidate) -> Result<u64, Problem> {
    match candidate {
        Candidate::Release(id) => Ok(id),
        Candidate::Master(id) => {
            let Reading::Open(catalog) = Catalog::open_read_only(&config.data_dir)? else {
                return Err(Problem::NoCatalog);
            };
            release_of(&catalog, candidate)?.ok_or(Problem::NoMaster(id))
        }
    }
}

/// When the presses may ask Discogs again: Discogs's last 429 holds them until then (ADR
/// 0047). A window spent by the sync's requests is the pacer's to wait out, as each press
/// does before it sends. A press is the owner's request, so the sync's pause doesn't hold
/// it.
#[derive(Debug, Default)]
pub struct Hold {
    until: Option<SystemTime>,
}

impl Hold {
    /// Holds the presses after `reply`, received at `now`, when it is a 429: for its
    /// `Retry-After`, or the pacer's wait without one, and at least the pacer's first backoff
    /// and at most its longest, as the pacer bounds its own wait after a 429.
    fn after<T>(&mut self, reply: &Reply<T>, now: SystemTime) {
        self.until = match reply.outcome {
            Outcome::RateLimited(retry_after) => Some(
                now + retry_after
                    .unwrap_or(RATE_LIMITED_WAIT)
                    .clamp(FIRST_BACKOFF, MAX_BACKOFF),
            ),
            _ => None,
        };
    }

    /// How long the presses are still held at `now`, if they are.
    fn left(&self, now: SystemTime) -> Option<Duration> {
        let left = self.until?.duration_since(now).ok()?;
        (!left.is_zero()).then_some(left)
    }
}

/// `duration` in whole seconds, rounded up, for a note that says when to press again.
fn seconds_up(duration: Duration) -> u64 {
    duration.as_secs() + u64::from(duration.subsec_nanos() > 0)
}

/// The job for release `release_id`, from the recommendations, with [`POLICY`]: the release
/// fetched with `client` once the pacing and `hold` allow, waiting on `clock`, and made a
/// snapshot. The reply's limits set `hold` for the next press.
///
/// # Errors
///
/// While `hold` holds, when a database fails, Discogs doesn't send the release, or its
/// reply doesn't make a snapshot.
pub fn job(
    config: &Config,
    client: &Client,
    clock: &dyn Clock,
    release_id: u64,
    hold: &mut Hold,
) -> Result<NewJob, Problem> {
    if let Some(left) = hold.left(clock.now()) {
        return Err(Problem::Held(left));
    }
    let reply = fetch(config, client, clock, release_id)?;
    hold.after(&reply, clock.now());
    let not_sent = match reply.outcome {
        Outcome::Found { values, .. } => return job_of(release_id, &values),
        Outcome::NotFound => format!("Discogs has no release {release_id}"),
        Outcome::Refused(status) => {
            format!("Discogs refused the token (HTTP {status}); check discogs_token in the config")
        }
        Outcome::RateLimited(_) => format!(
            "Discogs is limiting requests; try again in {} s",
            seconds_up(hold.left(clock.now()).unwrap_or_default())
        ),
        Outcome::Trouble(why) => format!("Discogs couldn't send release {release_id}: {why}"),
        Outcome::ReleaseProblem(why) => {
            format!("Discogs's reply for release {release_id} can't be read: {why}")
        }
    };
    Err(Problem::Fetch(not_sent))
}

/// The job for release `release_id` from its reply `tracklist`.
fn job_of(release_id: u64, tracklist: &Tracklist) -> Result<NewJob, Problem> {
    let (release, tracklists) = snapshot(release_id, tracklist).map_err(Problem::Unfit)?;
    Ok(NewJob {
        release,
        tracklists,
        format_policy: POLICY,
        source: Source::Recommendation,
        upgrade: None,
    })
}

/// Sends the one request for `release_id` once the sync's pacing allows it (ADRs 0004 and
/// 0020): a pacer seeded with the sends the community database holds, the sync's included,
/// and the send recorded there before the request goes out, as the sync records its own.
fn fetch(
    config: &Config,
    client: &Client,
    clock: &dyn Clock,
    release_id: u64,
) -> Result<Reply<Tracklist>, Problem> {
    let mut db = Community::open(&config.data_dir)?;
    let now = clock.now();
    let wait = sync::seeded_pacer(&db, now)?.wait(now);
    if !wait.is_zero() {
        clock.sleep(wait);
    }
    db.record_send(clock.now(), REQUESTS_SPAN)?;
    Ok(client.tracklist(release_id))
}

/// A row of the tracklist as the player's catalog holds it (`CatalogTrack`): text trimmed,
/// an empty position or duration as none, and its kind by its shape.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CatalogTrack {
    kind: Kind,
    position: Option<String>,
    title: String,
    seconds: Option<u32>,
    sub_tracks: Vec<CatalogTrack>,
}

/// A row's kind, as the player reads it from both the dumps and the API (`CatalogTrack.kind`):
/// the API's `type_` isn't read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Track,
    /// A title over the tracks that follow, such as a side's: no position and no duration.
    Heading,
    /// A title over its sub-tracks, such as a suite's movements.
    Index,
}

/// The release and the one or two tracklists of release `release_id`'s reply, as the player
/// would send them for the same release from its catalog.
///
/// # Errors
///
/// When the reply is for another release or past a limit, it has no artist or no title, or
/// a tracklist is empty, too long, or lacks a position or repeats one.
pub fn snapshot(release_id: u64, reply: &Tracklist) -> Result<(Release, Vec<Vec<Track>>), Unfit> {
    if reply.id != release_id {
        return Err(Unfit::Malformed(
            release_id,
            format!("it came back as release {}", reply.id),
        ));
    }
    let malformed = |problem: String| Unfit::Malformed(release_id, problem);
    let mut rows = 0;
    let tracks = converted(&reply.rows, 1, &mut rows).map_err(malformed)?;
    let title = trimmed(&reply.title).map_err(malformed)?;
    let artist = artist(&reply.artists).map_err(malformed)?;
    if artist.is_empty() || title.is_empty() {
        return Err(Unfit::Unnamed(release_id));
    }
    let released = reply
        .released
        .as_deref()
        .map(non_empty)
        .transpose()
        .map_err(malformed)?
        .flatten();
    let mut tracklists = Vec::new();
    for flattening in flattenings(&tracks) {
        if !(1..=MAX_TRACKS).contains(&flattening.len()) {
            return Err(Unfit::TrackCount(release_id, flattening.len()));
        }
        let positions = positions(&flattening).ok_or(Unfit::Positions(release_id))?;
        tracklists.push(
            flattening
                .iter()
                .zip(positions)
                .map(|(track, position)| Track {
                    position,
                    title: track.title.clone(),
                    seconds: seconds(track),
                })
                .collect(),
        );
    }
    let release = Release {
        release_id: i64::try_from(release_id)
            .map_err(|_| malformed("its id is out of range".to_string()))?,
        artist,
        title,
        // The player keeps any number above 0 in the first four characters; the dumps' parser
        // keeps four digits that aren't all zero, which differs only for a sign or a space.
        year: released.as_deref().and_then(date::year).map(i32::from),
    };
    Ok((release, tracklists))
}

/// The rows as the player's catalog holds them, refused past `MAX_DEPTH` or `MAX_ROWS`
/// (`ApiRelease.converted`). `rows` counts every row read so far.
fn converted(tracks: &[Row], depth: usize, rows: &mut usize) -> Result<Vec<CatalogTrack>, String> {
    if depth > MAX_DEPTH && !tracks.is_empty() {
        return Err(format!("sub-tracks nest deeper than {MAX_DEPTH}"));
    }
    let mut read = Vec::with_capacity(tracks.len());
    for track in tracks {
        *rows += 1;
        if *rows > MAX_ROWS {
            return Err(format!("the tracklist has over {MAX_ROWS} rows"));
        }
        let sub_tracks = converted(&track.sub_tracks, depth + 1, rows)?;
        let position = track
            .position
            .as_deref()
            .map(non_empty)
            .transpose()?
            .flatten();
        let seconds = track
            .duration
            .as_deref()
            .map(trimmed)
            .transpose()?
            .and_then(|text| duration::seconds(&text));
        let kind = if !sub_tracks.is_empty() {
            Kind::Index
        } else if position.is_none() && seconds.is_none() {
            Kind::Heading
        } else {
            Kind::Track
        };
        read.push(CatalogTrack {
            kind,
            position,
            title: trimmed(&track.title)?,
            seconds,
            sub_tracks,
        });
    }
    Ok(read)
}

/// The ways the tracklist can be an album's files (`ReleaseTracklist.flattenings`, the
/// player's ADR 0131). Headings are dropped, as no file holds one, unless no row has a
/// position: then nothing tells a track from a heading, and every row is a track. An index
/// track is its sub-tracks, one file per part; when the release has one, the list with each
/// index track as a single file is a second way, after the first.
fn flattenings(rows: &[CatalogTrack]) -> Vec<Vec<CatalogTrack>> {
    let positioned = rows.iter().any(|row| {
        row.position.is_some() || row.sub_tracks.iter().any(|sub| sub.position.is_some())
    });
    let mut parts = Vec::new();
    let mut wholes = Vec::new();
    for row in rows {
        match row.kind {
            Kind::Heading if positioned => {}
            Kind::Heading | Kind::Track => {
                parts.push(row.clone());
                wholes.push(row.clone());
            }
            Kind::Index => {
                parts.extend(
                    row.sub_tracks
                        .iter()
                        .filter(|sub| !positioned || sub.kind != Kind::Heading)
                        .cloned(),
                );
                wholes.push(row.clone());
            }
        }
    }
    if parts == wholes {
        vec![parts]
    } else {
        vec![parts, wholes]
    }
}

/// Each track's position as the snapshot sends it (`ReleaseSnapshot.positions`): its own; for
/// an index track without one, its parts' joined with `+`; and for a list where no track
/// has one, its place from 1. `None` when one is still missing or two are the same.
fn positions(tracks: &[CatalogTrack]) -> Option<Vec<String>> {
    let none = tracks.iter().all(|track| {
        track.position.is_none() && track.sub_tracks.iter().all(|sub| sub.position.is_none())
    });
    let positions: Vec<Option<String>> = if none {
        (1..=tracks.len())
            .map(|place| Some(place.to_string()))
            .collect()
    } else {
        tracks
            .iter()
            .map(|track| {
                if let Some(position) = &track.position {
                    return Some(position.clone());
                }
                let parts: Option<Vec<&str>> = track
                    .sub_tracks
                    .iter()
                    .map(|sub| sub.position.as_deref())
                    .collect();
                match parts {
                    Some(parts) if track.kind == Kind::Index && !parts.is_empty() => {
                        Some(parts.join("+"))
                    }
                    _ => None,
                }
            })
            .collect()
    };
    let found: Vec<String> = positions.into_iter().collect::<Option<_>>()?;
    let mut seen = HashSet::new();
    found
        .iter()
        .all(|position| seen.insert(position.as_str()))
        .then_some(found)
}

/// A row's length (`ReleaseTracklist.seconds`): its own, or for an index track without one,
/// its sub-tracks' together when each has one.
fn seconds(track: &CatalogTrack) -> Option<u32> {
    if track.seconds.is_some() || track.kind != Kind::Index || track.sub_tracks.is_empty() {
        return track.seconds;
    }
    track
        .sub_tracks
        .iter()
        .try_fold(0u32, |total, part| total.checked_add(part.seconds?))
}

/// The release's artists as one text, as the player sends them (`ReleaseSnapshot.init`): each
/// canonical name without Discogs's `(2)`, with Discogs's join word between two, or a comma
/// where there is none: "Alice Coltrane Featuring Pharoah Sanders", "Benedek , Tom Noble".
fn artist(artists: &[Credit]) -> Result<String, String> {
    let mut text = String::new();
    for (index, credit) in artists.iter().enumerate() {
        text.push_str(without_number_suffix(&trimmed(&credit.name)?));
        if index + 1 < artists.len() {
            let join = credit.join.as_deref().map(non_empty).transpose()?.flatten();
            text.push(' ');
            text.push_str(join.as_deref().unwrap_or(","));
            text.push(' ');
        }
    }
    Ok(text)
}

/// `text` trimmed as the dump parser trims it, refused past `MAX_CHARS` characters.
fn trimmed(text: &str) -> Result<String, String> {
    if text.chars().count() > MAX_CHARS {
        return Err(format!("a text is over {MAX_CHARS} characters"));
    }
    Ok(text.trim().to_string())
}

/// `text` trimmed, or `None` when that leaves it empty.
fn non_empty(text: &str) -> Result<Option<String>, String> {
    let text = trimmed(text)?;
    Ok((!text.is_empty()).then_some(text))
}

#[cfg(test)]
mod tests {
    use sources::discogs::api::{Credit, Row, Tracklist};

    use super::{MAX_DEPTH, MAX_TRACKS, Unfit, snapshot};
    use crate::download::{Release, Track};

    /// A row as the reply has it; `""` for an empty position or duration.
    fn row(position: &str, title: &str, duration: &str) -> Row {
        Row {
            position: Some(position.to_string()),
            title: title.to_string(),
            duration: Some(duration.to_string()),
            sub_tracks: Vec::new(),
        }
    }

    fn index(position: &str, title: &str, parts: Vec<Row>) -> Row {
        Row {
            sub_tracks: parts,
            ..row(position, title, "")
        }
    }

    fn credit(name: &str, join: &str) -> Credit {
        Credit {
            name: name.to_string(),
            join: Some(join.to_string()),
        }
    }

    /// Release 7 by one artist with `rows`.
    fn reply(rows: Vec<Row>) -> Tracklist {
        Tracklist {
            id: 7,
            title: "Made-Up Album".to_string(),
            artists: vec![credit("Made-Up Artist", "")],
            released: Some("1999-05-00".to_string()),
            rows,
        }
    }

    fn track(position: &str, title: &str, seconds: Option<u32>) -> Track {
        Track {
            position: position.to_string(),
            title: title.to_string(),
            seconds,
        }
    }

    /// The tracklists of `rows`, or why they were refused.
    fn tracklists(rows: Vec<Row>) -> Result<Vec<Vec<Track>>, Unfit> {
        snapshot(7, &reply(rows)).map(|(_, tracklists)| tracklists)
    }

    #[test]
    fn an_index_track_is_its_parts_first_and_one_track_second_without_headings() {
        let rows = vec![
            row("", "Side A", ""),
            row(" A1 ", " Opening ", " 3:30 "),
            index(
                "",
                "Suite",
                vec![
                    row("A2a", "Part One", "2:00"),
                    row("A2b", "Part Two", "2:30"),
                ],
            ),
            row("", "Side B", ""),
            row("B1", "Closing", ""),
        ];
        assert_eq!(
            tracklists(rows),
            Ok(vec![
                vec![
                    track("A1", "Opening", Some(210)),
                    track("A2a", "Part One", Some(120)),
                    track("A2b", "Part Two", Some(150)),
                    track("B1", "Closing", None),
                ],
                // Its position is its parts' joined, its length theirs together.
                vec![
                    track("A1", "Opening", Some(210)),
                    track("A2a+A2b", "Suite", Some(270)),
                    track("B1", "Closing", None),
                ],
            ])
        );
    }

    #[test]
    fn an_index_track_keeps_its_own_position_and_length() {
        let rows = vec![
            index(
                "1",
                "Suite",
                vec![row("1a", "Part One", "2:00"), row("1b", "Part Two", "")],
            ),
            row("2", "Coda", "1:00"),
        ];
        let lists = tracklists(rows).unwrap();
        assert_eq!(
            lists[1],
            [track("1", "Suite", None), track("2", "Coda", Some(60))]
        );
        // A part without a length leaves the whole without one, unless it has its own.
        let timed = Row {
            duration: Some("9:00".to_string()),
            ..index("1", "Suite", vec![row("1a", "Part", "")])
        };
        assert_eq!(
            tracklists(vec![timed]).unwrap()[1],
            [track("1", "Suite", Some(540))]
        );
    }

    #[test]
    fn a_list_without_positions_is_numbered_and_its_headings_are_tracks() {
        let rows = vec![
            row("", "Intro", ""),
            row("", "Song", "4:00"),
            row("", "Outro", ""),
        ];
        assert_eq!(
            tracklists(rows),
            Ok(vec![vec![
                track("1", "Intro", None),
                track("2", "Song", Some(240)),
                track("3", "Outro", None),
            ]])
        );
    }

    #[test]
    fn a_release_with_a_track_without_a_position_or_two_alike_is_refused() {
        // A row with a length is a track, and the others have positions.
        let missing = vec![row("1", "One", "1:00"), row("", "Two", "2:00")];
        let twice = vec![row("1", "One", "1:00"), row("1", "Two", "2:00")];
        // A heading among an index track's parts leaves the whole without a position.
        let heading_part = vec![index(
            "",
            "Suite",
            vec![row("", "Movement I", ""), row("1a", "Part", "1:00")],
        )];
        // An index track whose parts have no positions, in a list where others do.
        let unnamed_parts = vec![
            row("1", "One", "1:00"),
            index("", "Suite", vec![row("", "Part", "1:00")]),
        ];
        for rows in [missing, twice, heading_part, unnamed_parts] {
            assert_eq!(
                tracklists(rows.clone()),
                Err(Unfit::Positions(7)),
                "{rows:?}"
            );
        }
    }

    #[test]
    fn a_tracklist_of_none_or_too_many_tracks_is_refused() {
        assert_eq!(tracklists(Vec::new()), Err(Unfit::TrackCount(7, 0)));
        let many: Vec<Row> = (1..=MAX_TRACKS + 1)
            .map(|n| row(&n.to_string(), "Song", "1:00"))
            .collect();
        assert_eq!(tracklists(many), Err(Unfit::TrackCount(7, MAX_TRACKS + 1)));
    }

    #[test]
    fn names_the_release_as_the_player_does() {
        let reply = Tracklist {
            id: 7,
            title: " Made-Up Album ".to_string(),
            artists: vec![
                credit("Made-Up Artist (2)", " Featuring "),
                credit("Second Artist", ""),
                credit(" Third Artist (13) ", ""),
            ],
            released: Some(" 1979-03-00".to_string()),
            rows: vec![row("1", "Song", "1:00")],
        };
        let (release, _) = snapshot(7, &reply).unwrap();
        assert_eq!(
            release,
            Release {
                release_id: 7,
                artist: "Made-Up Artist Featuring Second Artist , Third Artist".to_string(),
                title: "Made-Up Album".to_string(),
                year: Some(1979),
            }
        );
        let year = |released: Option<&str>| {
            let reply = Tracklist {
                released: released.map(str::to_string),
                ..reply.clone()
            };
            snapshot(7, &reply).unwrap().0.year
        };
        assert_eq!(year(Some("2001")), Some(2001));
        for released in [None, Some(""), Some("0"), Some("0000-01-01"), Some("19x9")] {
            assert_eq!(year(released), None, "{released:?}");
        }
    }

    #[test]
    fn a_release_without_an_artist_or_a_title_or_for_another_release_is_refused() {
        let unnamed = Tracklist {
            artists: Vec::new(),
            ..reply(vec![row("1", "Song", "1:00")])
        };
        assert_eq!(snapshot(7, &unnamed), Err(Unfit::Unnamed(7)));
        let untitled = Tracklist {
            title: "  ".to_string(),
            ..reply(vec![row("1", "Song", "1:00")])
        };
        assert_eq!(snapshot(7, &untitled), Err(Unfit::Unnamed(7)));
        let other = reply(vec![row("1", "Song", "1:00")]);
        assert!(matches!(
            snapshot(8, &other),
            Err(Unfit::Malformed(8, problem)) if problem.contains("release 7")
        ));
    }

    #[test]
    fn sub_tracks_nested_too_deep_are_refused() {
        let mut nested = row("1", "Song", "1:00");
        for _ in 0..MAX_DEPTH {
            nested = index("", "Deeper", vec![nested]);
        }
        assert!(matches!(
            tracklists(vec![nested]),
            Err(Unfit::Malformed(7, problem)) if problem.contains("nest")
        ));
    }
}
