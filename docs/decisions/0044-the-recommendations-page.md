# 0044. The recommendations page: the library's list, a day's draw and the missing albums

- **Date:** 2026-12-06
- **Status:** accepted; amends [0021](0021-status-page-get-and-basic-sign-in.md) and
  [0040](0040-status-page-forms.md) (a third GET path, `GET /status/recommendations`),
  [0031](0031-status-page-without-sign-in.md) (what anyone on the LAN can read) and
  [0041](0041-the-pages-look.md) (a third tab); amended by
  [0046](0046-the-recommendations-sub-pages.md) (an overview and a page for each card, and a
  GET below the path that isn't a card's page is a 404) and
  [0047](0047-a-download-from-the-recommendations-pages.md) (the page has a form, a Download
  button on each row, that queues a download; a GET still writes nothing)

## Context

The owner asked (2026-12-06) to "look up and find connections and recommendations within the
recommender HTML UI itself", that "all recomendations should have links back to discogs
release", and: "i want to focus more on automatic recommendations based on my listen history,
rather than finding and selecting myself. i want it to be organic and generative". Until now
the lists were only the player's, through `POST /v1/recommendations`
([ADR 0028](0028-recommendations-route.md)), and the service's pages showed its status and
the backup settings. The player decodes the routes' replies strictly, so a new field in one
breaks it.

## Decision

- **A third page and tab.** `GET /status/recommendations`, beside Status and Backups, in the
  pages' look ([ADR 0041](0041-the-pages-look.md)), matched whole as the other pages' paths
  are: `/status/recommendations/`, `?x` and any other path are the 405 with `Allow: POST`,
  another method on the path the 405 with `Allow: GET`, a GET with a body the 400. It opens
  without a sign-in ([ADR 0031](0031-status-page-without-sign-in.md)). It has no form and
  doesn't reload itself: nothing on it changes until the list is scored again or the day
  turns.
- **It reads and never writes.** It opens the whole library's stored list with
  `features::list::List`, the function behind the route, and reads its pages with
  `List::albums`, so the caps of 3 an artist and a label and the feedback's marks hold as
  they do for the player. The stored list, the catalog, the profile, the feedback and the
  community values are all opened read-only; the library list queues nothing for the sync,
  as a discography does. No `/v1` request or reply changes.
- **Three cards**, each a list of rows written by one function, so a later card can call it:
  - **Today:** up to 12 albums (`today::DRAWN`) drawn for the day from the list's first 300
    (`today::POOL`, which is `sort::POOL`), in the list's order.
  - **Recommended:** the list's first 100 albums.
  - **Missing:** the first 25 albums of the list's `missing` filter, albums by artists the
    library has that it lacks.
- **A row** is the album's stored rank, its title linked to its Discogs page
  (`https://www.discogs.com/master/<id>` for a master, `/release/<id>` for a release without
  one, written by `page::discogs_link`, which the status page's scrape rows use too), its
  year, artists, label and styles, each reason's words, and, when the sync has fetched its
  representative, its rating with its votes, have and want. A rank can skip numbers: it is
  the place in the stored list, before the caps and the marks, as the route's `rank` is.
  Every text from the catalog is escaped.
- **No list, no cards.** No catalog (or one of another version), no profile, no list and a
  list out of date, being rebuilt or not, are each a card titled for the state with the
  message `POST /v1/recommendations` refuses with. A list that can't be read is a 500 with
  the error, escaped, as the status page shows its own: the database, catalog and profile
  errors name the file in the data directory that failed and the OS's reason, the exposure
  ADR 0031 accepts for the status page's errors and folders. They hold no token or other
  secret: the list's reads never touch the config's keys.
- **The day's draw** (`features::today`). The day is the UTC day of the service's clock,
  counted from the Unix epoch. Each album of the pool gets a number from 0 to 1 from the day
  and its kind and id, through SplitMix64's finalizer (`primitives::hash`, which the
  evaluation's split also uses; the draw has its own hash of the two, so a change to the
  split doesn't reshuffle it), and the pool is ordered by `ln u × √r` for the
  album of rank `r` in the stored list: a draw weighted by `1/√r` without replacement
  (Efraimidis and Spirakis), as Rediscover draws. The first 12 in that order that keep one
  album an artist (an album of two artists takes both) and two a label are the day's, shown
  in the list's order. The list leaves out an album whose artists are all Various Artists
  but keeps one of Various with another artist, so the artist cap skips Various
  (`score::VARIOUS`, id 194) and counts the other. The first place is about 17 times as likely as the 300th to come
  first; over a year of days on a pool of 300 albums by different artists and labels, 1,602
  of the 4,380 drawn came from the first 50 places and 399 from the last 50. With fewer
  albums than the caps let through, the day shows what there is.
- **What moves the draw within a day.** Each album's key depends only on the day, the album
  and its stored rank, so hiding an album the day didn't draw (a mark made in the player)
  leaves the rest as they were; the weight is by rank, not by place in the pool, for that.
  The draw does change mid-day when a rescore changes the ranks or the albums, when a drawn
  album is marked (the next album in the day's order that the caps let through takes its
  place), and when a mark above the 300th brings the next album into the pool, which can
  outdraw one of the day's.

## Alternatives considered

- **Weigh the draw by score**, as Rediscover does — rejected: the scores are scaled to the
  list's best and their spread depends on the library, so how strongly the draw favors the
  top would change with every rebuild and differ between libraries. The rank is the same
  on any list.
- **Weigh by the place in the pool** — tried first and replaced: a mark above an album moves
  it up a place, which changes its weight and every album's below it, and so the day's draw.
- **Weigh by `1/p`** — rejected: about half the first pick's weight falls on the first 12,
  so the same albums would come back most days. **No weight** — rejected: the 300th would
  come as often as the first, and the plan asks for the higher places to come more often.
- **Rediscover's hash of the day's text** (FNV-1a through `catalog::score::digest`) — tried
  first and replaced: its top bits barely move when only a text's last characters do, and
  candidates differ in their last digits, so most of the pool got nearly the same number and
  the draw followed the list's order (3,495 of the year's 4,380 from the first 50, 39 from the
  last 50). The test now holds the last 50 to more than 200.
- **A draw seeded by the time of the request, or a new draw on each reload** — rejected: the
  page would change under the owner's eyes and a link followed and come back from would be
  gone. A draw a day is what Rediscover does.
- **The player's local date, as Rediscover takes it** — rejected: a browser's GET carries no
  date without JavaScript; the UTC date is the clock the service has.
- **A sort by a community value, or the page's own order** — not built: the route's sorts
  are there for the player, and a choice is what the owner asked to do without.
- **A JSON field or route for the page** — rejected: the player decodes strictly, and the
  page is HTML written by the service, which needs neither.
- **A table per card** — rejected: eight columns scroll sideways in a 500 px window; a row
  of stacked lines reads in one.

## Consequences

- **The owner's taste is readable on the LAN.** Anyone who can reach the port can read the
  library's recommendations, the artists and labels of its seeds in the reasons, and its
  missing albums, as ADR 0031 already accepts for the status page. The page shows no token.
- Why 100, 300, 12 and 25: 100 is the route's largest page, about 200 KB of JSON, and
  enough to read down in one sitting; 300 is the pool ADR 0033 keeps close to the library
  and the sync fetches the values of, so most of the day's albums have them; 12 is a screen
  of rows; 25 missing albums fits below without crowding the list.
- Measured on ADR 0022's generated 1M set scored from 4,000 seeds on mbp2021, release
  build under `nice` (`budget_of_the_page_on_1m_generated_releases` in
  `crates/api/tests/recommendations_page.rs`): the page in 37 ms median, 39 ms the slowest
  of 20, 66,815 bytes; the budget is 200 ms and 300 KB. The generated rows are short and
  have no community values; a real row with long names, three reasons and values is a few
  times longer, so the real page should stay well under 300 KB.
- The page reads the stored list twice, the first 300 and the missing walk. The missing
  walk reads the whole list when few albums pass: ADR 0028 measured 23 ms on the generated
  set and projected about half a second on the owner's list.
- The list and the day's draw move when the scores are rebuilt, as the route's pages do; a
  mark made in the player takes an album off the page at its next load.
