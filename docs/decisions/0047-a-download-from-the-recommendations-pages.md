# 0047. A download from the recommendations pages, its snapshot built from the Discogs API

- **Date:** 2026-12-06
- **Status:** accepted; amends [0009](0009-downloads-contract.md) (the service makes a job
  itself, `source: "recommendation"`, besides the player's `create`),
  [0040](0040-status-page-forms.md) (a third form, the recommendations pages' Download
  button, under the same check), [0044](0044-the-recommendations-page.md) and
  [0046](0046-the-recommendations-sub-pages.md) (the pages have a form, a POST to their
  paths is its press, and they take `GET, POST`), [0031](0031-status-page-without-sign-in.md)
  (anyone on the LAN can queue a download), [0041](0041-the-pages-look.md) (a button, a
  badge or a note at the right of each album's row) and
  [0020](0020-yield-to-the-player.md) (a press's request is recorded with the sync's sends,
  and a running sync takes it for another client's)

## Context

The owner (2026-12-06) asked for a download button on the recommendations, queuing the album
in the player's downloads "without repeating ourselves", and of the ways offered chose "add
the fetch on click". The service owns the jobs and the player lists them
(`POST /v1/downloads/list`), so a job made here shows in the player's Downloads window with
no change to the player. A job needs its release's snapshot: the artist, title and year, and
the one or two tracklists of the player's `ReleaseTracklist.flattenings`
([downloads.md](../downloads.md#the-release-snapshot)). Until now only the player built
one, from its local catalog, because the service's catalog keeps a release's track count and
not its tracks. The Discogs API's `GET /releases/{id}`, which the community sync already
sends for a release's values, carries the tracklist. The player decodes every `/v1` reply
strictly, so no shape may change or gain a field, and the pages have no JavaScript and must
work in macOS 12's Safari ([ADR 0041](0041-the-pages-look.md)).

## Decision

- **The button.** Each album row on the recommendations overview and on each section's page
  ends with a Download button, written once in the row function every section uses
  (`download_button::Rows`), so a new section has it with no change. It is a form whose one
  control is the button: `POST` to the page's own path with one field,
  `album=<kind>/<id>` (`master/100`, `release/2003`), the Discogs link's kind and id. The
  POST is taken as ADR 0040's forms are, before the bearer: one `Host` naming this Mac in a
  form a public name can't take and one `Origin` that is `http://` and that host, else an
  HTML 403; its body is capped at the forms' 4 KB. A form that isn't the button's (another
  field, two fields, a kind that isn't `master` or `release`, an id that isn't a whole
  number from 1) is an HTML 400, and so is a press while the downloads are off. Otherwise
  the answer is a `303 See Other` to the page it was pressed on, whatever came of the press.
- **What a press does.** It finds the release: a release album is its own; a master album
  is the master's `main_release` from the catalog (`Catalog::main_release`), not the
  representative the community values come from. It fetches that release through the
  sync's `api::Client` (`features::snapshot`), builds the snapshot by the player's rules
  below, and queues it through `api::downloads::queue`, the function `POST
  /v1/downloads/create` calls, with `source: "recommendation"` and the `flac` policy. The
  job is the shape the player's `create` makes, and the player lists it like its own.
- **The pacing of the one request.** Before it sends, the press opens the community
  database, seeds a new `Pacer` with the sends of the last 65 s, as a sync run starts
  (ADR 0020), waits what the pacer says on the API's clock (about a second after the last
  send at 60 a minute), records its send in the `send` table, and sends. The press waits
  for that pacing; the browser waits with it. A 429 or other trouble isn't retried: its
  reason shows on the row and the owner presses again.
- **The player's rules, copied.** The snapshot is what the player would send for the same
  release from its catalog, read from music-player's `Core/Discogs`:
  - `ApiRelease.fetched`: text trimmed; an empty position or duration is none; a row with
    sub-tracks is an index track, a row with neither a position nor a duration a heading,
    any other a track (the API's `type_` isn't read); the tracklist refused past 2,000 rows,
    sub-tracks nested past 3, or a text past 2,000 characters; a reply for another release
    refused.
  - `ReleaseTracklist.flattenings`: headings dropped unless no row or sub-track has a
    position, when every row is a track; an index track's sub-tracks are its parts, a
    heading among them dropped as the others are; when the release has an index track, a
    second list keeps each index track whole, and the parts' list comes first.
  - `ReleaseSnapshot.positions`: a track's own position; an index track without one, its
    sub-tracks' joined with `+` (`A2a+A2b`), refused when one of them has none; a list in
    which nothing has a position numbered `1`, `2`, `3`…; a position still missing or two
    alike refuse the release. `ReleaseTracklist.seconds`: an index track without a length
    takes its parts' together when each has one.
  - `ReleaseSnapshot.init`: the artist is each canonical name without Discogs's `(2)`, the
    join word between two, or a comma where it is empty; the year is `released`'s first
    four characters when they are a number above 0; no artist or no title, or a tracklist
    of none or over 500 tracks, refuse the release. Each refusal is in the player's words.
  Durations are read by `primitives::duration::seconds`, the service's one parser.
- **The row's state.** With the downloads on, each page reads, for the albums it shows, the
  state of each one's job that isn't terminal, by its download release
  (`Downloads::active`: one lookup of the unique index on `active_release` a row, the file
  opened read-only, so a GET still writes nothing). Such a row shows the state as a badge
  ("Queued", "Searching", "Not found", "Failed"…) in place of the button.
- **A press that made no job** leaves a note on its album's row, which the page shows after
  the 303 in destructive text beside the button: Discogs's answer ("Discogs has no release
  2003", a token refused, a 429, trouble, a reply that can't be read), the player's refusal
  of the release, the catalog lacking the master, or `already_active` ("job 7 for this
  release isn't done", shown beside the job's badge). The notes are kept in the server's
  memory, by album: a later press of the album replaces its note or, when it makes a job,
  takes it away; a note shows for an hour; at most 100 are kept, the oldest dropped first;
  a restart forgets them.
- **No button while the downloads are off** (no `[slskd]` and `[staging]` tables): the rows
  are as before, and a POST says the downloads are off.

## Alternatives considered

- **The player's catalog, through the player** — rejected: the button is on the service's
  page, and the service can't reach the player; the owner chose the fetch on click.
- **The release's reply the community database keeps** (ADR 0019 keeps it whole) —
  rejected: a master's stored reply is its most-owned version's, not its main release's,
  many albums have none, and one stored months ago may have an older tracklist. One path,
  the fetch, also has one set of failures to show.
- **The representative release for a master**, as the community values use — rejected: the
  plan says a master's album downloads its main release, the pressing Discogs shows for it.
- **Queuing the release in the sync and waiting for its reply** — rejected: the press would
  wait behind the sync's queue and its yield to the player's tagger, and the sync records
  replies for their community values, not for a job.
- **The press's reason in the 303's URL** (`?note=…`) — rejected: the pages' paths are
  matched whole, a query is a 405 or a 404 (ADR 0046), and a reason in the URL would be
  shown again on every reload. **Answering a failed press with the page itself and a 400**,
  as the backup settings' Save does — rejected: a reload would post the press again, and
  the plan asks for the 303 in every case.
- **One form around each card**, the buttons telling the albums apart by their value —
  rejected for now: the per-row form is clearer in the markup and the tests, and the page
  stays far inside its 300 KB.
- **A field per kind and id, or a page to return to** — rejected: one field that names the
  album as its link does, posted to the page it is on, needs no check of a page to return to.
- **The player's duration parser copied** — rejected: the service has one parser,
  `primitives::duration`, which reads `4:60` and a lone `45` as no length where the player
  reads 300 s and nothing. Only a row with no position and such a length is read
  differently (a heading here, a track there), which no real release has been seen to have.

## Consequences

- **Anyone on the LAN can queue a download.** The page has no sign-in (ADR 0031), so anyone
  who can reach the port can press Download on a recommended album, or post the form for
  any master or release id. Each press costs one Discogs request, paced with the sync's, and
  makes at most one job a release (`active_release`); slskd's own search limits apply after.
  ADR 0040's check stops other sites' pages in the owner's browser, as it does for the
  backup forms; it doesn't stop a client on the LAN. The owner asked for the button on
  2026-12-06.
- **The sync yields for one interval after a press.** The running sync's pacer doesn't read
  the `send` table between requests, so the press's request shows in the next reply's
  `Used` as another client's: the sync logs that it is yielding and sends one request
  65 s later, which shows no other client, and it sends normally again. A sync run that
  starts after the press seeds its pacer with the press's send and doesn't yield.
- The service can now build a snapshot itself, so `downloads.md`'s "queueing happens on a
  Mac with the catalog" holds only for the player.
- The flattening rules are a second copy of the player's. A change there, such as a new
  refusal or another way to name an index track, has to be made here too; the tests in
  `features::snapshot` name the player's functions they follow.
- Each row gains about 200 bytes of form, and each page one read of the catalog and one of
  the downloads database for its albums. Measured on ADR 0022's generated 1M set scored from
  4,000 seeds on mbp2021, release build under `nice`
  (`budget_of_the_page_on_1m_generated_releases`), 20 GETs each with the downloads on and
  no downloads database yet, the median and the slowest: the overview 39 ms and 40 ms,
  17,910 bytes; Today 14 ms and 14 ms, 18,871 bytes; Recommended 9 ms and 9 ms, 84,127 bytes;
  Missing 30 ms and 31 ms, 9,980 bytes (the generated set's Missing page has no rows). The
  budget is 200 ms and 300 KB for each; ADR 0046 measured 38, 13, 8 and 29 ms and 15,839,
  16,352, 64,026 and 9,779 bytes without the buttons. With a downloads database the lookup
  is one indexed read a row, which wasn't measured here.
