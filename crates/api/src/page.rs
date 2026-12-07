//! The pages' shell and components (ADR 0041): one document, one stylesheet and the few
//! pieces every page is written from. The look is shadcn/ui's, in hand-written CSS inline
//! in each page, with no JavaScript and nothing fetched (ADR 0021).

use crate::{backup, recommendations_page, status};

/// The stylesheet, inline in every page.
const CSS: &str = include_str!("page.css");

/// How often the status page reloads itself, in seconds.
const REFRESH_SECONDS: u32 = 30;

/// The service's name, the heading of every page and the end of its title.
const NAME: &str = "music-recommender";

/// One of the pages in the navigation, or a page outside it (a refusal).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    Status,
    Backups,
    Recommendations,
}

impl Tab {
    /// The tabs in the order they show.
    const ALL: [Self; 3] = [Self::Status, Self::Backups, Self::Recommendations];

    /// The tab's name, in the navigation and the page's title. The backups' card on the
    /// status page is titled with its tab's name too.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Status => "Status",
            Self::Backups => "Backups",
            Self::Recommendations => "Recommendations",
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::Status => status::PATH,
            Self::Backups => backup::PATH,
            Self::Recommendations => recommendations_page::PATH,
        }
    }
}

/// A whole page around `body`, with `tab` marked as the current one. The status page
/// reloads every `REFRESH_SECONDS`; a page with a form to fill in doesn't, since a reload
/// would wipe what was typed.
pub(crate) fn document(tab: Tab, body: &str) -> String {
    document_of(tab, None, body)
}

/// [`document`] for one of `tab`'s own pages, `page` with `Some` its name, which comes first
/// in the title so two of the tab's pages open in a browser can be told apart.
pub(crate) fn document_of(tab: Tab, page: Option<&str>, body: &str) -> String {
    let reload = tab == Tab::Status;
    let refresh = if reload {
        format!("<meta http-equiv=\"refresh\" content=\"{REFRESH_SECONDS}\">\n")
    } else {
        String::new()
    };
    let tabs: String = Tab::ALL
        .map(|other| tab_link(other.path(), other.name(), other == tab))
        .concat();
    let footer = if reload {
        format!("<footer>Reloads every {REFRESH_SECONDS} seconds.</footer>\n")
    } else {
        String::new()
    };
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         {refresh}\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{}{} · {NAME}</title>\n<style>\n{CSS}</style>\n</head>\n<body>\n<main>\n\
         <header>\n<h1>{NAME}</h1>\n<nav class=\"tabs\" aria-label=\"Pages\">{tabs}</nav>\n</header>\n\
         {body}{footer}</main>\n</body>\n</html>\n",
        page.map_or_else(String::new, |page| format!("{page} · ")),
        tab.name()
    )
}

/// A link of a row of tabs to `path`, named `name`, marked when it is the page open. It
/// stays in the tab, as the pages' own links do.
fn tab_link(path: &str, name: &str, current: bool) -> String {
    let current = if current {
        " aria-current=\"page\""
    } else {
        ""
    };
    format!("<a href=\"{path}\"{current}>{name}</a>")
}

/// A second row of tabs, under the pages' tabs, for the pages of one tab: `tabs` are each
/// one's path, its name and whether it is the page open. `label` names the row for a screen
/// reader. It wraps on a narrow screen.
pub(crate) fn sub_tabs<'a>(
    label: &str,
    tabs: impl IntoIterator<Item = (String, &'a str, bool)>,
) -> String {
    let links: String = tabs
        .into_iter()
        .map(|(path, name, current)| tab_link(&path, name, current))
        .collect();
    format!("<nav class=\"subtabs\" aria-label=\"{label}\">{links}</nav>\n")
}

/// A card: a section with `title`, a line under it saying what the section is, `actions`
/// at the right of its header (badges and buttons, already HTML), and `body`.
pub(crate) fn card(id: &str, title: &str, description: &str, actions: &str, body: &str) -> String {
    format!(
        "<section class=\"card\" id=\"{id}\">\n<div class=\"card-header\">\n\
         <div><h2>{title}</h2><p>{description}</p></div>\n\
         <div class=\"card-actions\">{actions}</div>\n</div>\n{body}</section>\n"
    )
}

/// A badge's look.
#[derive(Clone, Copy)]
pub(crate) enum Badge {
    /// Something running or turned on: an outline with a green dot.
    On,
    /// A state at rest.
    Quiet,
    /// A failure.
    Failed,
}

/// A badge saying `text` with its first letter a capital, escaped.
pub(crate) fn badge(look: Badge, text: &str) -> String {
    let mut letters = text.chars();
    let text: String = letters
        .next()
        .into_iter()
        .flat_map(char::to_uppercase)
        .chain(letters)
        .collect();
    let class = match look {
        Badge::On => "badge badge-on",
        Badge::Quiet => "badge badge-secondary",
        Badge::Failed => "badge badge-destructive",
    };
    format!("<span class=\"{class}\">{}</span>", escape(&text))
}

/// An alert for a failure: `title`, and `text` under it. Both are escaped.
pub(crate) fn alert(title: &str, text: &str) -> String {
    format!(
        "<div class=\"alert alert-destructive\"><strong>{}</strong><p>{}</p></div>\n",
        escape(title),
        escape(text)
    )
}

/// A link to Discogs's page for `id` of `kind` (`release`, `master`, `artist`), showing
/// `text`, escaped. It opens in a new tab, so the page it leaves stays open; `noopener`
/// keeps Discogs's page from reaching back to this one through `window.opener`.
pub(crate) fn discogs_link(kind: &str, id: u64, text: &str) -> String {
    format!(
        "<a href=\"https://www.discogs.com/{kind}/{id}\" target=\"_blank\" rel=\"noopener\">{}</a>",
        escape(text)
    )
}

/// One `<dt>`/`<dd>` pair of a definition list. `value` is HTML.
pub(crate) fn item(name: &str, value: &str) -> String {
    format!("<dt>{name}</dt><dd>{value}</dd>\n")
}

/// `text` with the characters HTML gives a meaning to written as references, so text
/// from outside (Discogs, the database, an error) shows as text in an element or an
/// attribute.
pub(crate) fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::{Tab, document, escape};

    #[test]
    fn escapes_the_characters_html_reads() {
        assert_eq!(
            escape(r#"<a href="x" title='y'>&amp;</a>"#),
            "&lt;a href=&quot;x&quot; title=&#39;y&#39;&gt;&amp;amp;&lt;/a&gt;"
        );
        assert_eq!(escape("plain text, café"), "plain text, café");
    }

    #[test]
    fn only_the_status_page_reloads_and_each_marks_its_own_tab() {
        let status = document(Tab::Status, "");
        assert!(status.contains("http-equiv=\"refresh\""), "{status}");
        assert!(
            status.contains("<a href=\"/status\" aria-current=\"page\">Status</a>"),
            "{status}"
        );
        let backups = document(Tab::Backups, "");
        assert!(!backups.contains("http-equiv"), "{backups}");
        assert!(
            backups.contains("<a href=\"/status/backup\" aria-current=\"page\">Backups</a>"),
            "{backups}"
        );
        // Nothing is fetched and nothing runs: the stylesheet is inline.
        for page in [status, backups] {
            assert!(!page.contains("<script"), "{page}");
            assert!(!page.contains("<link"), "{page}");
            assert!(!page.contains("url("), "{page}");
            // Functions the oldest Mac's Safari (macOS 12) doesn't read.
            assert!(!page.contains("color-mix("), "{page}");
            assert!(!page.contains("oklch("), "{page}");
        }
    }
}
