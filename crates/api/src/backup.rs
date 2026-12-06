//! The backups' settings page and the status page's two forms (ADR 0040): `GET
//! /status/backup` shows the `[backup]` table in a form, `POST /status/backup` saves it to
//! the config file, and `POST /status/backup/run` asks for a backup now. The POSTs come
//! from a browser's form, without the bearer, and are taken only from a page of this server
//! (`Request::same_origin`). They are the owner's, not the player's.

use std::path::{Path, PathBuf};

use config::{Backup, Config, DEFAULT_BACKUP_KEEP};
use features::backup::Requests;

use crate::form;
use crate::page::{self, Tab, escape};
use crate::reply::Reply;
use crate::request::Request;
use crate::status;

/// The settings page's path, and its form's.
pub(crate) const PATH: &str = "/status/backup";

/// The "Back up now" button's path.
pub(crate) const RUN_PATH: &str = "/status/backup/run";

/// The largest body the forms read, in bytes: a folder's path and two short fields.
pub(crate) const MAX_BODY: usize = 4 * 1024;

/// The most sets the form takes: at a few GB each, 100 sets fill a large share of a NAS,
/// and a bigger number is more likely a slip than a plan. The config file itself takes
/// any whole number from 1.
const MAX_KEEP: u32 = 100;

/// What the page says above a refused save.
const NOT_SAVED: &str = "Not saved";

/// What the page says above the error reading the config file.
const CANT_READ: &str = "The config can't be read";

/// Whether `path` is one of the forms' POST paths.
pub(crate) fn is_form(path: &str) -> bool {
    path == PATH || path == RUN_PATH
}

/// Answers `GET /status/backup` with the form, holding the table as it is in the file.
pub(crate) fn page(config: &Config) -> Reply {
    match config::backup(&config.path) {
        Ok(table) => settings(200, &Fields::from(table.as_ref()), &[]),
        Err(error) => settings(500, &Fields::from(None), &[(CANT_READ, &error.to_string())]),
    }
}

/// Answers a POST to one of the forms: refused with a 403 unless it comes from a page of
/// this server, then saved or run.
pub(crate) fn answer(request: &Request, config: &Config, backups: &Requests) -> Reply {
    if !request.same_origin() {
        return message(
            403,
            "This form is taken only from the service's own status page, opened at the Mac's \
             IP address, localhost, a .local name or a name without a dot: the request's \
             Host header isn't one of those, or its Origin header doesn't name that host.",
        );
    }
    if request.path == RUN_PATH {
        return run(config, backups);
    }
    let submitted = match form::parse(&request.body) {
        Ok(fields) => fields,
        Err(problem) => return unread(config, &problem),
    };
    let fields = match Fields::read(&submitted) {
        Ok(fields) => fields,
        Err(problem) => return unread(config, &problem),
    };
    match fields
        .check()
        .and_then(|backup| config::save_backup(&config.path, &backup).map_err(|e| e.to_string()))
    {
        Ok(()) => {
            backups.reread();
            see_other(PATH)
        }
        Err(problem) => settings(400, &fields, &[(NOT_SAVED, &problem)]),
    }
}

/// A form refused before its fields could be read: the settings page with the table as it
/// is in the file, or the error reading it beside `problem`.
fn unread(config: &Config, problem: &str) -> Reply {
    match config::backup(&config.path) {
        Ok(saved) => settings(400, &Fields::from(saved.as_ref()), &[(NOT_SAVED, problem)]),
        Err(error) => settings(
            400,
            &Fields::from(None),
            &[(NOT_SAVED, problem), (CANT_READ, &error.to_string())],
        ),
    }
}

/// `POST /status/backup/run`: asks the backup thread for a backup now.
fn run(config: &Config, backups: &Requests) -> Reply {
    match config::backup(&config.path) {
        Ok(Some(_)) => {
            backups.request();
            see_other(status::PATH)
        }
        Ok(None) => message(
            400,
            "There is no backup folder yet: set the folder on the backup settings page first.",
        ),
        Err(error) => message(500, &format!("The config can't be read: {error}")),
    }
}

/// The form's fields as text, as submitted or as saved.
struct Fields {
    dir: String,
    daily: bool,
    keep: String,
}

impl Fields {
    /// The saved table's values, or the empty form with the default `keep`.
    fn from(backup: Option<&Backup>) -> Self {
        match backup {
            Some(backup) => Self {
                dir: backup.dir.display().to_string(),
                daily: backup.daily,
                keep: backup.keep.to_string(),
            },
            None => Self {
                dir: String::new(),
                daily: false,
                keep: DEFAULT_BACKUP_KEEP.to_string(),
            },
        }
    }

    /// The fields of a decoded form: `dir`, `keep`, and `daily` only when its box is
    /// checked. Any other field, or one twice, is refused.
    fn read(submitted: &[(String, String)]) -> Result<Self, String> {
        let mut fields = Self {
            dir: String::new(),
            daily: false,
            keep: String::new(),
        };
        let mut seen: Vec<&str> = Vec::new();
        for (name, value) in submitted {
            if seen.contains(&name.as_str()) {
                return Err(format!("the form sent `{name}` twice"));
            }
            seen.push(name);
            match name.as_str() {
                "dir" => fields.dir.clone_from(value),
                "keep" => fields.keep.clone_from(value),
                "daily" if value == "on" => fields.daily = true,
                "daily" => return Err("the daily box sent something other than `on`".to_string()),
                other => return Err(format!("the form sent a field it doesn't have, `{other}`")),
            }
        }
        Ok(fields)
    }

    /// The table the fields make, or what is wrong with them.
    fn check(&self) -> Result<Backup, String> {
        let dir = PathBuf::from(&self.dir);
        if self.dir.is_empty() {
            return Err("Fill in the folder.".to_string());
        }
        if !dir.is_absolute() {
            return Err(format!(
                "The folder must be an absolute path, starting with /, not {}.",
                self.dir
            ));
        }
        if !Path::new(&dir).is_dir() {
            return Err(format!(
                "{} isn't a folder that exists now; is the NAS mounted? The service never \
                 creates the backup folder.",
                self.dir
            ));
        }
        let keep = self
            .keep
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| self.keep.parse::<u32>().ok())
            .flatten()
            .filter(|keep| (1..=MAX_KEEP).contains(keep))
            .ok_or_else(|| format!("Sets to keep must be a whole number from 1 to {MAX_KEEP}."))?;
        Ok(Backup {
            dir,
            daily: self.daily,
            keep,
        })
    }
}

/// The settings page with `fields` in its form and `problems`, each a title and its text,
/// in alerts above it.
fn settings(code: u16, fields: &Fields, problems: &[(&str, &str)]) -> Reply {
    let note: String = problems
        .iter()
        .map(|(title, text)| page::alert(title, text))
        .collect();
    let checked = if fields.daily { " checked" } else { "" };
    let form = format!(
        "<form method=\"post\" action=\"{PATH}\" class=\"fields\">\n\
         <div class=\"field\">\n<label for=\"dir\">Folder</label>\n\
         <input class=\"input\" type=\"text\" id=\"dir\" name=\"dir\" value=\"{}\">\n\
         <p>An absolute path to a folder that exists on the service's Mac, usually on the \
         NAS. Each backup writes a folder <code>backup-&lt;time&gt;</code> in it; nothing \
         else in it is touched.</p>\n</div>\n\
         <div class=\"check\">\n\
         <input class=\"checkbox\" type=\"checkbox\" id=\"daily\" name=\"daily\" \
         value=\"on\"{checked}>\n\
         <div><label for=\"daily\">Back up daily</label>\
         <p class=\"muted\">When the newest set is over 24 hours old. Without it, a backup \
         runs only when asked for.</p></div>\n</div>\n\
         <div class=\"field\">\n<label for=\"keep\">Sets to keep</label>\n\
         <input class=\"input input-short\" type=\"number\" id=\"keep\" name=\"keep\" \
         value=\"{}\" min=\"1\" max=\"{MAX_KEEP}\">\n\
         <p>The oldest sets past this many are deleted after each backup.</p>\n</div>\n\
         <div class=\"card-footer\"><button class=\"button\" type=\"submit\">Save</button>\
         <a class=\"button button-outline\" href=\"{}\">Back to the status</a></div>\n\
         </form>\n",
        escape(&fields.dir),
        escape(&fields.keep),
        status::PATH
    );
    let card = page::card(
        "backup-settings",
        "Backup settings",
        "Saved in the service's config file. A change takes effect at once.",
        "",
        &form,
    );
    Reply::html(code, vec![], page::document(Tab::Backups, &(note + &card)))
}

/// A page refusing a form with `text`, with `code`. The tabs lead back to the pages.
fn message(code: u16, text: &str) -> Reply {
    let html = page::alert("Not done", text);
    Reply::html(code, vec![], page::document(Tab::Backups, &html))
}

/// A `303 See Other` to `location`, so the browser GETs the page after the POST and a reload
/// doesn't post the form again.
fn see_other(location: &'static str) -> Reply {
    let html = format!("<p><a href=\"{location}\">Continue</a></p>\n");
    Reply::html(
        303,
        vec![("Location", location)],
        page::document(Tab::Backups, &html),
    )
}
