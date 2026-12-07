# 0045. What was played lately: the history of plays and the lately list

- **Date:** 2026-12-06
- **Status:** accepted. Amends [0025](0025-kept-profile-and-library-matching.md) (a keep
  adds each album's rise in plays and skips to the history), [0034](0034-rediscover.md) (the
  service reads `key` to tell an album from one profile to the next, and the lately list uses
  Rediscover's 30 days), [0039](0039-backups.md) (the backup takes `history.sqlite`) and
  [0028](0028-recommendations-route.md) (the lately list is kept on disk as the seed lists
  are, beside them), [0026](0026-catalog-candidates-and-scores.md) (the `computed` row keeps
  the albums played that the lately list was scored from) and [0046](0046-the-recommendations-sub-pages.md) (a Lately section,
  first).

## Context

Phase 17 (plan.md, 17. What was played lately). A profile holds each album's plays and skips
to date, not when they happened, and the service replaces the kept profile whole (ADR 0025),
so it can't tell this month's listening from last year's. The library's list is scored from
years of plays (ADR 0043). The owner wants a list that follows what they are listening to
now. The shipped player decodes strictly, so no `/v1` request or reply can change: the
history has to come from the profiles the player already posts.

## Decision

### The history of plays

- **Each keep adds each album's rise since the profile kept before it,** in plays and in
  skips, to `history.sqlite` in the data directory (`catalog::history`, one `rise` table:
  the day, the album's key, the plays and skips it rose by). Both `POST /v1/profile` and
  `profile load` keep through `features::profile::keep`, which does it.
- **An album is told from one profile to the next by its `key`.** ADRs 0025 and 0034 make it
  the player's own name for an album, unique in a profile, and the player finds an album by
  it in the service's replies, so it names the same album from one profile to the next. The
  release id was rejected: two albums tagged with one release share it and an untagged album
  has none. Rediscover's `id` was rejected for the same reason: two untagged albums with one
  folded artist and title share it.
- **A fall records nothing,** for plays and skips each: a count that fell is a reset in the
  player, not a negative play. **The first profile records nothing,** having nothing to
  measure from, and neither does a kept file that doesn't parse (an older shape) or **an
  album new to the profile**: its plays may come from before, as with an album imported with
  its counts. Its plays from then on are counted, and `last_played` covers the gap (below).
- **The day** is the UTC day of the keep, from the injected clock, in days since
  1970-01-01. Two profiles kept on one day add to one row.
- **One keep at a time.** The history's write lock (SQLite's `BEGIN IMMEDIATE`) is taken
  before the kept profile is read and let go after the rises are written, so two keeps at
  once, in one process or two, each measure from the other's profile and count no play
  twice. The other keep waits for SQLite's busy timeout, 5 s.
- **The order: swap, then write the rises.** A history write that fails after the swap
  leaves the profile kept; the error says so (`ProfileError::is_kept`), the rebuild is still
  asked for, and that profile's rises are lost, since the next keep measures from it. The
  other order would count a profile's rises twice when the swap failed after them, and the
  next keep measured from the old profile again.
- **A broken history never blocks a profile.** A history that can't be opened or locked (a
  damaged file, a lock held past the busy timeout) doesn't stop the keep: the profile is kept
  without the lock, the error says it is kept (`ProfileError::History`, `is_kept`), and that
  profile's rises are lost. Refusing the keep would stop the library's list, Rediscover and
  the threads on a file only the lately list reads. A failed sync and a failed history write
  are reported together. A rise or a day's sum past 9,223,372,036,854,775,807, what SQLite
  stores as an integer, is refused by the history's write the same way: api.md gives `plays`
  and `skips` no upper bound, so the profile can't refuse it.
- **The backup takes it.** It can't be rebuilt from anything the service doesn't own; it is
  the fifth database in `catalog::backup::DATABASES`. A file of another shape is reset as the
  other stores' are, losing only the history (pre-release).

### The lately list

- **Seeds: the albums played in the last 30 days,** Rediscover's `RECENT_DAYS`, by UTC day:
  today and the 29 days before.
- **Each weighed by its listens in them:** for each day with a rise, the plays it rose by
  over the album's track count (phase 15's listens, ADR 0043, without the loves, which the
  history doesn't hold), times the day's recency, summed. **Recency** is 1 today and a 30th
  less for each day back, so a listen 29 days ago counts a 30th and an album leaves the list
  gradually rather than all at once on its 31st day. A rise on a day after today, from a
  clock set back, counts as today.
- **An album whose `last_played` is in the 30 days and which has no rise of its plays in
  them counts one listen on its last day,** so the list starts before the history has
  anything, and an album new to the profile still counts. A rise of skips alone is no
  listen.
- **The seed's weight** is the library seeds' curve on those listens:
  `(0.25 + √listens) × (1 + 0.2 × (rating − 3))` (`seed::weighed`). Two albums tagged with
  one release are one seed at the greater weight, as in the library's list.
- **The same scoring pass.** `Seeds::read_weighed` reads the seeds for those releases and
  weights, and `rescore::compute` scores them as it does a seed list: every library album
  is still excluded, and the missing albums are other albums of the played albums' artists.
- **Scored on the rebuild's thread,** after the library's list and under the scores' lock,
  each time the rebuild runs (a profile kept, an import, `serve`'s start, `profile load`).
  Its inputs are the library list's with the seeds' release ids and weights, and each played
  album's artist and release id, folded into the profile digest. The missing albums' scope is
  read from every played album, untagged ones included, as the library list's is read from
  every library album, so an untagged album entering or leaving the 30 days scores it again
  even when the seeds are the same. The weights change with the day, so a rebuild on a new
  day scores it again, and one on the same day with the same plays writes nothing.
- **A lately list that fails doesn't undo the library's.** The rebuild returns the library's
  summary inside the error (`RescoreError::Lately`), which counts as built: `serve` logs the
  summary and the error and doesn't retry, and `profile load` prints the summary and exits
  non-zero. The lately list kept before stays, and the next rebuild (a profile kept, an
  import, a start) tries again; a retry loop would repeat a pass over the catalog for a list
  that fails the same way each time.
- **Kept in `lately.sqlite` in the data directory,** of the scores' shape with its
  `computed` row, written as `lately.next.sqlite` and renamed in, as a seed list is
  (`seed_list::lately_writer`, `seed_list::open_lately`). Outside `seed-lists/`, since that
  folder's sweep deletes every list whose inputs aren't the library's. It is rebuilt from the
  history, so the backup leaves it out. Its `computed` row also keeps `played`, the albums
  played in the 30 days that it was scored from, untagged ones included, so the page says
  the count of the list it shows without reading the history; the column is empty for every
  other list of the scores' shape.
- **Nothing played that is a seed** keeps an empty list (no seeds, no candidates), so its
  inputs are recorded and it isn't scored again until something is played.

### The status

The status page's Scores card, and `sync status`, show the history's days and albums
(`History of plays: 12 days, 48 albums`, or `none yet`).

### Budgets

- **Keeping a profile, no more than 50 ms slower:** a 6,541-album library kept 20 times,
  each with 205 albums played once more, on mbp2021 in a release build
  (`budget_of_a_keep` in `crates/features/tests/profile.rs`): median 19.2 ms, against
  14.4 ms for the same bench at `7359c2c`, before the history. The added time is the read of
  the kept profile and the history's write.
- **The lately list in under 30 s** on ADR 0022's generated 1M releases with 200 albums
  played in a library of 4,000 tagged albums (`budget_of_the_lately_list_on_1m_generated_releases`
  in `crates/features/tests/lately.rs`, release build under `nice`): 1.07 s for the rebuild's
  run on a day after the library's list was built, when the lately list alone is scored:
  1,658 candidates from 200 seeds.

## Alternatives considered

- **A field in the profile for recent plays** — rejected: the player decodes strictly and
  would have to change with it; the history comes from what it already sends.
- **Keeping every profile, or a row per album per keep** — rejected: a 2 MB file, or 6,500
  rows, a keep, for the few albums that change; a row per album and day with a rise holds the
  same.
- **The album's release id, or Rediscover's id, as its name across profiles** — rejected:
  neither is unique in a profile (above).
- **Counting an album new to the profile at its full plays** — rejected: an album added with
  its counts imported would look played that day. `last_played` covers one played on the day
  it was added.
- **Skips lowering the weight** — not built: the plan weighs the albums by their listens; the
  skips are recorded for a later use.
- **A half-life instead of the 30-day line** — rejected: an album would still count a little
  on its 31st day and then drop out; the line reaches near nothing at the window's end.
- **A second scorer for the lately list** — rejected (AGENTS.md, principle 1): it is a seed
  list of other seeds and weights.
- **Keeping it in `seed-lists/`** — rejected: the sweep deletes lists whose inputs aren't the
  library's, and the cap of 32 would count it.
- **Scoring it when the page is opened** — rejected: a pass over the catalog takes seconds,
  where the page reads a list kept on disk.
- **A `seen` table of each album's last counts, in place of reading the kept profile at a
  keep** — not built: parsing the previous profile is about 5 ms of the keep's added time,
  within the budget, and a table would be a second copy of what the kept profile holds.
- **One error for a keep or a rebuild that failed in part** — not built: the partial failures
  have their own variants, `ProfileError::History` (with the sync's error inside it) and
  `RescoreError::Lately` (with the library's summary), so the caller gets both what was done
  (the profile kept, the library's list built) and what failed.
- **A trait, or a flag, for the reasons' words** — not built: a section passes its rows the
  function of its words, `reason::words` or `reason::lately_words`
  (`fn(&Connection) -> String`); a trait would have one method and two implementations.
- **Reading the history for the page's count of albums played** — replaced by the `played`
  column: a read per request, and a count that could differ from the list shown when the
  history had changed since it was scored.
- **An accessor `Album::listens`** — not added: the lately list divides the rise of the plays,
  not the album's plays, so it doesn't repeat the album's triple; the library's weight and
  `evaluate` remain the only two callers with it.

## Consequences

- The data directory holds `history.sqlite` (with its open lock) from the first keep and
  `lately.sqlite` from the first rebuild after it; each backup set holds one more gzip.
- The lately list is as fresh as the last rebuild: when no profile is kept and nothing else
  starts a rebuild for days, the list keeps the day it was scored on. The player posts its
  profile on its own, so a day without one is a day without listening.
- The list follows the player's counts: a player that resets its counts loses nothing from
  the history, but the plays after the reset are counted only from the next profile.
- A change to the key scheme in the player makes every album look new for one profile: that
  profile records nothing, and `last_played` carries the list.

## Amendments

- 2026-12-06: **On the page.** A Lately section, first in ADR 0046's `Section::ALL`:
  `/status/recommendations/lately` shows the lately list's first 25 albums, the overview its
  first 5 with "See all" when there are more. `List::lately` opens `lately.sqlite` from the
  library's list already opened, with its tagged releases, so both cards read one profile;
  the count of albums played is the list's `played`. Its reasons name what was played, the
  library's words with "played lately" in place of "you have" (`reason::lately_words`): "by
  Cora Seed, on 2 albums played lately", "styles played lately: …", "X, an alias of Y
  (played lately)", "X, a group Y is in (played lately)". Its card holds one line instead of
  albums when no album was played in those 30 days ("Nothing was played in the last 30
  days."), when no lately list is kept or the one kept is damaged or of another shape ("Not
  scored yet: … is scored with the next rebuild."), and when it can't be read, naming the
  error; that failure stays on its card, so the overview's other cards show. Albums played
  but none a seed show the card's "No albums." The library list's states (no catalog, no
  profile, out of date, being scored) are the page's whole, as on the other sections. The
  page reads the list kept on disk as it is: one scored on an earlier day is shown until the
  next rebuild. Measured with ADR 0046's budget, 200 of the 4,000 seeds played lately:
  the Lately page 8 ms (slowest 14 ms), 23,838 bytes, and the overview 42 ms (slowest
  44 ms), 18,984 bytes, against 200 ms and 300 KB; the count of albums played no longer reads
  the history and the profile is parsed once a request.
