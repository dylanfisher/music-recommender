//! The recommendations pages' Download button (ADR 0047): a form on each album's row that
//! POSTs to the page it is on, taken only from the service's own pages as the backup forms
//! are (ADR 0040), and answered with a 303 back to that page. A press fetches the album's
//! release from the Discogs API (`features::snapshot`) and queues the job as
//! `POST /v1/downloads/create` does. A row whose album has a job that isn't terminal shows
//! the job's state instead; a press that made no job leaves a note on its row, which the page
//! shows after the 303. No button while the downloads are off.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::time::{Duration, SystemTime};

use config::Config;
use features::candidate::Candidate;
use features::clock::{Clock, unix_seconds};
use features::download::{Downloads, State};
use features::feedback::Kind;
use features::list::List;
use features::rescore::Listed;
use features::snapshot::{self, Client, Hold};

use crate::downloads;
use crate::form;
use crate::page::{self, Badge, Tab, escape};
use crate::recommendations_page::View;
use crate::reply::{LOCATION, Reply};
use crate::request::{NOT_SAME_ORIGIN, Request};

/// The form's one field: the album pressed, `<kind>/<id>` as the Discogs links name it.
const FIELD: &str = "album";

/// How long a note on a press that made no job stays on its row.
const NOTE_KEPT: Duration = Duration::from_hours(1);

/// The most notes kept: about a page of albums. The oldest goes first.
const MAX_NOTES: usize = 100;

/// The most characters of a note shown, the last of them an ellipsis: an error can carry
/// text from Discogs's reply, which mustn't grow the pages.
const NOTE_CHARS: usize = 200;

/// An album, as its candidate's kind and id.
type Album = (Kind, u64);

/// The notes on the albums whose press made no job, each with when it was left.
type Notes = HashMap<Album, (SystemTime, String)>;

/// The note on a press that came while another was being queued.
const BUSY: &str = "another download is being queued; press again";

/// What the presses share across the server's threads: the Discogs client, the lock that
/// lets one press at a time queue, with Discogs's hold on the presses, and the notes.
#[derive(Clone)]
pub(crate) struct Presses {
    client: Arc<Client>,
    /// Held by the press being queued, from the pacing's read of the sends to the job's
    /// write, so two presses never pace from the same sends and at most one of the server's
    /// connections waits on Discogs. It keeps when Discogs lets the next press ask again.
    queuing: Arc<Mutex<Hold>>,
    /// The album being queued, so a second press of it while it is leaves no note.
    pressed: Arc<Mutex<Option<Album>>>,
    notes: Arc<Mutex<Notes>>,
}

impl Presses {
    pub(crate) fn new(client: Arc<Client>) -> Self {
        Self {
            client,
            queuing: Arc::default(),
            pressed: Arc::default(),
            notes: Arc::default(),
        }
    }

    /// Leaves `text`, cut to `NOTE_CHARS`, on `album`'s row at `now`, in place of an older
    /// note. Past `MAX_NOTES`, the note left longest ago is evicted, shown or not; a note past
    /// `NOTE_KEPT` stays held until then but isn't shown, so the cap alone bounds memory.
    fn note(&self, album: Album, now: SystemTime, text: String) {
        let text = if text.chars().count() > NOTE_CHARS {
            text.chars().take(NOTE_CHARS - 1).chain(['…']).collect()
        } else {
            text
        };
        let mut notes = self.notes.lock().unwrap_or_else(PoisonError::into_inner);
        notes.insert(album, (now, text));
        if notes.len() > MAX_NOTES
            && let Some(oldest) = notes.iter().min_by_key(|(_, (at, _))| *at).map(|(&k, _)| k)
        {
            notes.remove(&oldest);
        }
    }

    /// Takes `album`'s note away: its press made a job.
    fn clear(&self, album: Album) {
        self.notes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&album);
    }

    /// The notes still shown at `now`, of the albums in `albums`.
    fn shown_of<'a>(
        &self,
        albums: impl IntoIterator<Item = &'a Album>,
        now: SystemTime,
    ) -> HashMap<Album, String> {
        let notes = self.notes.lock().unwrap_or_else(PoisonError::into_inner);
        albums
            .into_iter()
            .filter_map(|album| {
                let (at, text) = notes.get(album)?;
                shown(*at, now).then(|| (*album, text.clone()))
            })
            .collect()
    }
}

/// Whether a note left at `at` is still shown at `now`.
fn shown(at: SystemTime, now: SystemTime) -> bool {
    now.duration_since(at).unwrap_or_default() < NOTE_KEPT
}

/// Answers a POST of the button's form to the page `view`: refused with a 403 unless it
/// comes from a page of this server, and with a 400 while the downloads are off or for a
/// form that isn't the button's; otherwise the press, one at a time, and a 303 back to the
/// page.
pub(crate) fn press(
    view: View,
    request: &Request,
    config: &Config,
    clock: &dyn Clock,
    presses: &Presses,
) -> Reply {
    if !request.same_origin() {
        return refused(403, NOT_SAME_ORIGIN);
    }
    if config.downloads.is_none() {
        return refused(
            400,
            &format!("The downloads are off: {}.", downloads::OFF_REASON),
        );
    }
    let candidate = match album(&request.body) {
        Ok(candidate) => candidate,
        Err(problem) => return refused(400, &problem),
    };
    let key = candidate.kind_id();
    // A press while another is queued is answered at once, holding no connection while it
    // would wait.
    let queuing = match presses.queuing.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    };
    let being_queued = || {
        presses
            .pressed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    };
    let outcome = queuing.map(|mut hold| {
        *being_queued() = Some(key);
        let outcome = queued(config, clock, presses, candidate, &mut hold);
        *being_queued() = None;
        outcome
    });
    match outcome {
        Some(Ok(())) => presses.clear(key),
        Some(Err(why)) => presses.note(key, clock.now(), why),
        // The album already being queued: its own press will leave the row as it should.
        None if *being_queued() == Some(key) => {}
        None => presses.note(key, clock.now(), BUSY.to_string()),
    }
    let location = view.path();
    let html = format!("<p><a href=\"{}\">Continue</a></p>\n", escape(&location));
    Reply::html(
        303,
        vec![(LOCATION, location.into())],
        page::document(Tab::Recommendations, &html),
    )
}

/// Makes `candidate`'s job and queues it, unless its release has a job under way or `hold`
/// holds, or says why not in words for its row.
fn queued(
    config: &Config,
    clock: &dyn Clock,
    presses: &Presses,
    candidate: Candidate,
    hold: &mut Hold,
) -> Result<(), String> {
    let release = snapshot::release(config, candidate).map_err(|problem| problem.to_string())?;
    // A job under way for the release, from a second press or a page loaded before it, is
    // shown as its badge, and Discogs isn't asked.
    let id = i64::try_from(release).map_err(|error| error.to_string())?;
    if Downloads::active(&config.data_dir, &[id])
        .map_err(|error| error.to_string())?
        .contains_key(&id)
    {
        return Ok(());
    }
    let job = snapshot::job(config, &presses.client, clock, release, hold)
        .map_err(|problem| problem.to_string())?;
    // The store's `create`, as `POST /v1/downloads/create` makes a job: the job has no
    // upgrade, so the route's one check of its own, a lossy upgrade, can't refuse it.
    let mut store = Downloads::open(&config.data_dir).map_err(|error| error.to_string())?;
    match store.create(&job, unix_seconds(clock.now())) {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(refused)) => Err(refused.to_string()),
        Err(error) => Err(format!("the downloads database failed: {error}")),
    }
}

/// The album a form names in its one field, `master/<id>` or `release/<id>`.
fn album(body: &[u8]) -> Result<Candidate, String> {
    let fields = form::parse(body)?;
    let [(name, value)] = fields.as_slice() else {
        return Err(format!("The form sends one field, `{FIELD}`."));
    };
    if name != FIELD {
        return Err(format!("The form sent a field it doesn't have, `{name}`."));
    }
    let not_one = || format!("`{FIELD}` is a master or a release and its id, not `{value}`.");
    let (kind, id) = value.split_once('/').ok_or_else(not_one)?;
    let id: u64 = id
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| id.parse().ok())
        .flatten()
        .filter(|&id| id > 0)
        .ok_or_else(not_one)?;
    match Kind::parse(kind).ok_or_else(not_one)? {
        Kind::Master => Ok(Candidate::Master(id)),
        Kind::Release => Ok(Candidate::Release(id)),
    }
}

/// A page refusing a form with `text`, with `code`. The tabs lead back to the pages.
fn refused(code: u16, text: &str) -> Reply {
    Reply::html(
        code,
        vec![],
        page::document(Tab::Recommendations, &page::alert("Not queued", text)),
    )
}

/// What the rows of one page show for their albums' downloads.
pub(crate) struct Rows {
    /// The page's path, which the button posts to.
    path: String,
    /// Each album's job that isn't terminal, and the note on its last press, when shown.
    shown: HashMap<Album, Shown>,
}

/// What one album's row shows besides the button.
#[derive(Default)]
struct Shown {
    state: Option<State>,
    note: Option<String>,
}

impl Rows {
    /// What the rows of `albums`, on the page at `path`, show: `None` while the downloads are
    /// off, when they show nothing. An album's job is its download release's
    /// ([`List::download_release`]): a master's main release's.
    ///
    /// # Errors
    ///
    /// When the catalog or the downloads database can't be read.
    pub(crate) fn read<'a>(
        config: &Config,
        clock: &dyn Clock,
        presses: &Presses,
        list: &List,
        path: String,
        albums: impl IntoIterator<Item = &'a Listed>,
    ) -> Result<Option<Self>, String> {
        if config.downloads.is_none() {
            return Ok(None);
        }
        // Every album's release, `None` for a master the catalog has no main release for,
        // whose row still has the button and shows the note on its press.
        let mut releases = HashMap::new();
        for album in albums {
            let release = list.download_release(album).map_err(|e| e.to_string())?;
            let release = release
                .map(i64::try_from)
                .transpose()
                .map_err(|e| e.to_string())?;
            releases.insert(album.scored.candidate.kind_id(), release);
        }
        let ids: Vec<i64> = releases.values().flatten().copied().collect();
        let active = Downloads::active(&config.data_dir, &ids).map_err(|e| e.to_string())?;
        let mut shown: HashMap<Album, Shown> = presses
            .shown_of(releases.keys(), clock.now())
            .into_iter()
            .map(|(album, note)| {
                (
                    album,
                    Shown {
                        state: None,
                        note: Some(note),
                    },
                )
            })
            .collect();
        for (album, release) in releases {
            if let Some(&state) = release.and_then(|release| active.get(&release)) {
                shown.entry(album).or_default().state = Some(state);
            }
        }
        Ok(Some(Self { path, shown }))
    }

    /// What `album`'s row shows at its right: its job's state, or the button and the note
    /// on its last press, if one is shown.
    pub(crate) fn of(&self, album: &Listed) -> String {
        let key = album.scored.candidate.kind_id();
        let shown = self.shown.get(&key);
        // A job's badge wins over a note: the note was left before the job was made.
        let note = shown
            .filter(|shown| shown.state.is_none())
            .and_then(|shown| shown.note.as_deref())
            .map_or_else(String::new, |text| {
                format!("<span class=\"note\">{}</span>", escape(text))
            });
        let action = match shown.and_then(|shown| shown.state) {
            Some(state) => {
                let look = match state {
                    State::Failed(_) => Badge::Failed,
                    State::NotFound => Badge::Quiet,
                    _ => Badge::On,
                };
                page::badge(look, &state.name().replace('_', " "))
            }
            None => format!(
                "<form method=\"post\" action=\"{}\"><button class=\"button button-outline \
                 button-sm\" name=\"{FIELD}\" value=\"{}/{}\">Download</button></form>",
                self.path,
                key.0.name(),
                key.1
            ),
        };
        format!("<div class=\"download\">{note}{action}</div>")
    }
}
