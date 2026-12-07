# 0046. The recommendations page's sub-pages, and links out in a new tab

- **Date:** 2026-12-06
- **Status:** accepted; amends [0044](0044-the-recommendations-page.md) (the one page becomes
  an overview and a page for each section, and a GET below it that isn't a section is a 404),
  [0041](0041-the-pages-look.md) (a second row of tabs, and the Discogs links open in a new
  tab), and [0021](0021-status-page-get-and-basic-sign-in.md) and
  [0040](0040-status-page-forms.md) (three more GET paths), and
  [0031](0031-status-page-without-sign-in.md) (three more pages read without a sign-in);
  amended by [0045](0045-what-was-played-lately.md) (a fourth section, Lately, listed first)
  and [0047](0047-a-download-from-the-recommendations-pages.md) (each page has a Download
  button on each row, a POST to its path is the button's press, and the paths take
  `GET, POST`)

## Context

Phase 16 put the library's recommendations on one page, `/status/recommendations`
([ADR 0044](0044-the-recommendations-page.md)): the day's 12, the list's first 100 and the
first 25 missing albums, one card each, about 137 rows. The owner (2026-12-06):
"recommendations need a sub navigation so that recomenddations is an overview, and today,
recomended, missing, etc. are sub-tabs/pages otherwise its too long. make all links open in
a new tab." Phase 17 adds a list of what was played lately as another section, listed first.
The pages have no JavaScript and must work in macOS 12's Safari
([ADR 0041](0041-the-pages-look.md)).

## Decision

- **An overview and a page for each section.** `GET /status/recommendations` shows each
  section's first 5 albums (`HEAD`) in its card, under a line saying it shows the section's
  first 5, and a "See all" button to the section's page in the card's header when the
  section holds more than those 5. Each section's
  page shows the section whole, as the one page did, under the description the card had:
  `/status/recommendations/today` the day's up to 12, `/recommended` the list's first 100,
  `/missing` the first 25 missing albums. The rows and Discogs links are as before. The
  Recommended card's id is `recommended` (it was `list`), so a card's id and its page's
  path are the same word.
- **Today's head is the day's highest places.** The draw lists the day's albums in the
  list's order, not the order they were drawn in, so the overview's 5 are the 5 best-ranked
  of the day's draw, and the Today page shows all of them. The 6th to 12th of the day appear
  only on the Today page.
- **Titles.** A section's page is titled with its name first, "Today · Recommendations ·
  music-recommender", so two of them open in a browser can be told apart; the overview keeps
  the tab's title, "Recommendations · music-recommender".
- **A second row of tabs.** Under the pages' tabs, a row of links names Overview and each
  section, in that order, and marks the page open with `aria-current="page"`, as the tabs
  do. The Recommendations tab stays marked on all four pages. It is written by
  `page::sub_tabs`, so another tab with pages of its own can use it. Its look is shadcn's
  "line" tabs: muted names on a bottom border, the open one in the foreground color over a
  2 px line, wrapping onto a second line on a narrow screen. The two rows are named apart
  for a screen reader: the pages' tabs "Pages", the sections' row "Recommendations
  sections".
- **The sections are listed once.** `recommendations_page::Section` is an enum whose arms
  give each section's path segment, title, description, count on its page and how its
  albums are read; `Section::ALL` gives their order. The sub-tabs, the route, the match of a
  request's path (`recommendations_page::place`, which compares the path with each segment
  without building the paths), the 405's message and the overview all walk it. `View` says
  which sections a page holds and how many albums of each it shows (`View::shows`). A new
  section, such as phase 17's lately list, is a variant, its place in `ALL` and its arms.
- **Each page reads what it shows, and one more.** A section's page reads its own albums:
  Today the pool of 300 it draws from, Recommended its 100, Missing the `missing` walk up to
  25. The overview reads the pool for the draw, the list's first 5 and the first 5 missing
  albums. Each read goes one album past what the page shows, which on the overview says
  whether a section has more to see; on a section's page the extra album is a row of the
  stored list read and not shown, the price of deciding how many a page shows in one place.
  The community values are read once a page.
- **The states hold on every page.** No catalog, no profile, no list, a list out of date or
  being scored are the same card on each of the four pages, and a list that can't be read
  is the same 500, each under the sub-tabs, so the owner can still move between them.
- **Paths.** The four paths are matched whole and take only GET, as ADR 0044 had it for the
  one: another method is the 405 with `Allow: GET`, a body the 400, a POST a POST like any
  other. A GET of any other path below `/status/recommendations/` (`/status/recommendations/`,
  `/x`, `/today/`, `/today?x`, `/Today`) is the JSON 404 `not_found` that an unknown route
  gets, before the bearer is asked for: the path is a page that isn't there, not a wrong
  method. `/status/recommendations?x` stays the 405 any other GET is. Only a GET gets the
  404: another method on an unknown path below the overview's (`PUT
  /status/recommendations/x`) is the 405 with `Allow: POST`, as on any path that isn't a
  page, and a POST there is a POST like any other. The 404 is for a link followed in a
  browser, which only sends GETs; the other methods keep the rule every other path has.
- **Links out open in a new tab.** Every link that leaves the service is a link to Discogs,
  written by `page::discogs_link`, on the recommendations pages and in the status page's
  scrape rows. It carries `target="_blank" rel="noopener"`, so following an album leaves the
  page where it was. The pages' own links, the tabs, the sub-tabs, "See all", the backup
  buttons and the forms, stay in the tab.

## Alternatives considered

- **Anchors on one page** (`#today`, `#missing`) — rejected: the page stays as long, which is
  what the owner asked to fix.
- **The overview showing only links, with no albums** — rejected: the owner asked for an
  overview, and 5 albums each say what a section holds before it is opened.
- **A table of sections** (segment, title, a function) instead of an enum — rejected: each
  section reads and describes itself differently, and an enum's `match` makes the compiler
  name every place a new section has to fill in.
- **The overview reusing the pool for Recommended's first 5** — rejected: `List::albums`
  isn't cached, so the second read re-reads the marks and walks the top of the stored list,
  but that is under a millisecond (the whole Recommended page of 100 takes 8 ms), and each
  section reading for itself keeps a new section from having to know about the others'
  reads.
- **A sub-page's 404 as an HTML page** — rejected: every other refusal of a page's path, the
  405 and the 400, is JSON, and the 404 is the one the routes already send.
- **The 405 for an unknown sub-page**, as before — rejected: the plan asks for the 404, and
  a link to a section that was renamed or removed is a missing page.
- **Pill tabs for the second row too** — rejected: two rows of the same pills read as one
  control; a line row reads as the open tab's contents.
- **New tab for the pages' own links** — rejected: moving between the service's pages in one
  browser tab is what the tabs are for; only leaving the service keeps the page behind.

## Consequences

- The overview and each page are short. A link to a section, bookmarked or shared on the LAN,
  opens that section.
- The 405's message lists six GET paths now. It is a message for a person, not a code the
  player branches on.
- Measured on ADR 0022's generated 1M set scored from 4,000 seeds on mbp2021, release build
  under `nice` (`budget_of_the_page_on_1m_generated_releases` in
  `crates/api/tests/recommendations_page.rs`), 20 GETs each, the median and the slowest:
  the overview 38 ms and 39 ms, 15,839 bytes; Today 13 ms and 14 ms, 16,352 bytes;
  Recommended 8 ms and 9 ms, 64,026 bytes; Missing 29 ms and 30 ms, 9,779 bytes. The budget is
  200 ms and 300 KB for each. The one page was 37 ms and 66,815 bytes. Most of the overview's
  and Missing's time is the `missing` walk, which reads far down the generated list to find a
  few albums by the seeds' artists, whether it stops at 5 or 25.
- Phase 17's lately section is one more variant, listed first in `Section::ALL`, which puts
  it on the overview and the sub-tabs. It also brought what the library's sections don't
  need: a second list, read only for a page that shows it, its own words for the reasons, and
  a line in place of albums, with the reason, when it has none to show
  ([ADR 0045](0045-what-was-played-lately.md)).

## Amendments

- 2026-12-06: a fourth section, **Lately** (`/status/recommendations/lately`), is first in
  `Section::ALL`: the lately list's first 25 albums on its page and 5 on the overview
  ([ADR 0045](0045-what-was-played-lately.md)). The budget with it, measured as above with 200
  of the 4,000 seeds played lately: the overview 42 ms and 44 ms, 18,984 bytes; Lately 8 ms
  and 14 ms, 23,838 bytes; Today 15 ms, Recommended 9 ms and Missing 32 ms, within the noise
  of before.
