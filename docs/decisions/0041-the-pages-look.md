# 0041. The pages take shadcn/ui's look, in hand-written CSS

- **Date:** 2026-12-05
- **Status:** accepted; amends [0021](0021-status-page-get-and-basic-sign-in.md) (the page's
  markup and its "little inline CSS"); amended by [0044](0044-the-recommendations-page.md) (a
  third tab, Recommendations) and [0046](0046-the-recommendations-sub-pages.md) (a second row
  of tabs, and the Discogs links open in a new tab) and
  [0047](0047-a-download-from-the-recommendations-pages.md) (a Download button, a job's badge
  or a note at the right of each album's row)

## Context

The status page was plain HTML: headings, definition lists and tables with five lines of CSS
([ADR 0021](0021-status-page-get-and-basic-sign-in.md)). Phase 13 added a second page, the
backup settings ([ADR 0040](0040-status-page-forms.md)). The owner asked (2026-12-05) to
"recreate the status page, and any other public facing pages in recommender, using shadcn
components https://ui.shadcn.com/docs/components (we don't need react, but i want the
consistent component look and minimal aesthetic)".

shadcn/ui is React components styled with Tailwind. The service writes its HTML by hand from
Rust, has no JavaScript on its pages and no build step for assets, and the pages must open on
the oldest Mac's browser with nothing fetched from outside the LAN.

## Decision

- **The look, not the library.** One stylesheet, `crates/api/src/page.css`, written by hand to
  shadcn's neutral theme: its colors for background, foreground, card, muted, border, input,
  primary and destructive, its 0.625rem radius, 14 px text, and its components' shapes: card,
  badge, table, tabs, alert, label, input, checkbox and button. The colors are written as hex,
  not shadcn's `oklch()`, and without `color-mix()`: the Safari of macOS 12, the oldest Mac's,
  reads neither.
- **Inline, with nothing fetched.** The stylesheet is compiled into the binary with
  `include_str!` and written into each page's `<style>`. No font is loaded: the type is the
  system's sans-serif. No JavaScript, as before.
- **Light and dark** follow the browser's setting, `prefers-color-scheme`. There is no switch.
- **One shell.** `api::page` writes the document for every page: the title, the name, the
  tabs (Status, Backups) with the current one marked, and the body. It also holds the pieces
  the pages share: `card`, `badge`, `alert`, `item` and `escape`. Only the status page
  reloads itself.
- **The status page.** Each part of the service is a card with a line saying what it is.
  Whether the sync is paused or running, and when the backups run, are badges in the card's
  header instead of rows. The sync's last error is an alert when there is one, and a row
  saying "none" otherwise. Counts are tables with the numbers right-aligned; the requests
  next up and fetched last are rows with their details at the right. Every fact the page
  showed before can still be read from it, three of them from a badge in place of a row: the
  sync shows "Paused" only while paused and "Running" or "Not running", and the backups'
  mode is its card's badge.
- **The settings page.** The form's fields are labeled inputs with a line of help under
  each, a refusal is an alert above the card, and a refused form is its own page with the
  alert and the tabs to go back by.

## Alternatives considered

- **shadcn's own components** — rejected: they need React and Tailwind's build, and the
  owner said React isn't needed.
- **Tailwind's stylesheet from a CDN, with shadcn's class names** — rejected: the page would
  fetch from outside the LAN and break without it, and the class lists would be copied into
  every element written from Rust.
- **The stylesheet at its own URL**, so the browser caches it — rejected: a third GET path
  and a cache to invalidate, to save about 7 KB on a page that is read on the LAN.
- **Loading the Geist font**, which shadcn's site uses — rejected: a font file to serve or
  fetch; the system font reads the same at this size.
- **A dark-mode switch** — rejected: it needs JavaScript or a cookie, and the browser's
  setting already says which the owner wants.

## Consequences

- A new section is a call to `page::card`; a new page is a `Tab` and a call to
  `page::document`.
- The tests that read the page match the new markup. They still assert on the rows and
  items a fact is written in, so a restyle that keeps `<dt>`/`<dd>` and `<tr>` leaves them
  alone.
- The look is a copy made by eye. When shadcn changes its theme, the pages keep this one
  until someone edits `page.css`.
