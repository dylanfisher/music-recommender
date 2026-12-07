# 0043. Seeds weighed by listens

- **Date:** 2026-12-06
- **Status:** accepted; amends [0026](0026-catalog-candidates-and-scores.md) (a seed's
  weight: its listens, plays over track count, on a root curve above a floor, in place of
  the log of its plays above 1)

## Context

ADR 0026 weighed a seed album by `(1 + ln(1 + plays + 10 × loved)) × (1 + 0.2 × (rating −
3))`. The profile's `plays` is the sum of the album's track plays, so a 2-track album heard
20 times (40 plays) weighed the same as a 20-track album heard twice (40 plays), and the log
flattened the rest: the owner's most played album (2,676 plays) weighed 8.9 times an album
never played, and 4,321 of the 6,575 albums have no plays, at weight 1 each. The lists
followed what the library holds more than what is played.

The owner (2026-12-06): "i want to focus more on automatic recommendations based on my listen
history, rather than finding and selecting myself. i want it to be organic and generative
based on my listening counts", and of the summed plays: "if an album has 2 tracks and i
listen to it 20 times that should be important".

## Decision

### Listens

- **An album's listens are its plays, with each loved track as 10 plays, over its track
  count** (`features::seed::listens`): 2 tracks played 40 times are 20 listens, 20 tracks
  played 40 times are 2. A listen is the album heard through once, on average.
- **Dividing by the track count fits 0026's reason for leaving it out.** 0026 rejected the
  prototype's bonus for an artist's track count because "an album's track count says how
  long it is, not how much it is liked". Summed plays carry that length in: a long album
  gathers more plays for the same liking. Dividing takes it back out.
- **A track count of 0 counts as 1.** The profile's checks (`profile::parse`) accept any
  `track_count`, 0 included, and the kept profile is read through the same checks, so
  refusing 0 there would make a kept profile with one such album unreadable at the next
  start and change the player's contract (`docs/api.md`). Refusing it in `Seeds::read`
  would fail every rebuild for one album. The field is required, so 0 is a value the player
  sent, not a missing one; counted as 1, the album's listens are its plays.
- **The track count is one of the score's inputs.** `rescore`'s digest of what the score
  reads from the profile includes it, so a profile that changes only a track count rebuilds
  the list, and `score::VERSION` rose to 6 so a list stored by the old weight is scored
  again.

### The curve

- **A seed weighs `(FLOOR + listens^EXPONENT) × (1 + 0.2 × (rating − 3))`**, the second
  factor only when it is rated, as before (`features::seed::weight`). `FLOOR` is 0.25 and
  `EXPONENT` 0.5, the root: 100 listens count 10.25, 400 count 20.25, and an album never
  played counts 0.25, about a fortieth of the album heard 100 times. The log of 0026 made
  that album count 5.6 times an unplayed one; the root makes the weights follow what is
  played, and the floor keeps an album in the library, never played, from counting
  nothing.
- **The values are the ones that brought back the most played hidden albums** on the
  owner's library (below, The values). The floor is positive, so no seed weighs 0 and the
  seeds' mean weight, which a score divides by (ADR 0026), is never 0.
- **The rating's factor stays 0026's.**

### The evaluation counts the played

- **`evaluate` also counts the played hidden candidates,** those with an album tagged
  with one of their releases that has listens, the quantity the weight reads
  (`seed::listens`): a play, or a loved track, which counts as plays. They are counted in
  each top on a line after each `found` line, `found of the played` and `found of the
  played with them` ([ADR 0027](0027-evaluation-split.md)). A list that follows plays is
  judged by the albums that are played: an album never played says little about what the
  owner likes, and a weight that follows plays should bring the played ones back first.
  The counts of all the hidden stay, to show what a weight costs the rest.
- **The report is the command's alone.** No `/v1` reply and no page carries it, so the
  player's strict decoding isn't touched.

### The values

`music-recommender evaluate` (seed 1, release build, under `nice`) on the owner's real
installation, 2026-12-06, mbp2021, read-only. The split hides 387 of the tagged albums' 3,867
candidates; 370 are counted, 147 of them played; the list has 825,574 candidates. Found is
the catalog score's list, before the community values; the played columns count the hidden
candidates with plays. These runs counted an album as played by its plays alone; `played`
now reads its listens, so a loved album never played counts too, and a rerun on a library
with such albums can count more played than the table. Each cell is in the top 100 / in
the top 500, median rank.

| Weight | All found | All median | Played found | Played median | With values, played | Took |
|---|---|---|---|---|---|---|
| 0026's, `1 + ln(1 + plays)` | 8 / 21 | 29,568 | 5 / 15 | 13,962 | 3 / 10 | 51.5 s |
| floor 0, root | 8 / 16 | 23,446 | 6 / 13 | 9,544 | 4 / 12 | 50.9 s |
| floor 0, linear | 6 / 12 | 33,383 | 4 / 9 | 12,317 | 4 / 10 | 49.4 s |
| floor 0.1, root | 9 / 17 | 33,451 | 6 / 14 | 11,130 | 4 / 12 | 51.9 s |
| floor 0.1, linear | 7 / 15 | 43,326 | 5 / 12 | 12,245 | 4 / 10 | 51.9 s |
| **floor 0.25, root** | **9 / 18** | **30,190** | **6 / 14** | **11,673** | **4 / 12** | **51.8 s** |
| floor 0.25, linear | 7 / 16 | 35,077 | 5 / 12 | 12,390 | 4 / 10 | 51.9 s |

- **Kept: floor 0.25 and the root.** The root beat the linear curve at every floor. The
  floors of 0.1 and 0.25 tie on the played, 6 in the top 100 and 14 in the top 500: one
  more than 0026's weight in the top 100 (5) and one fewer in the top 500 (15). 0.25 brings
  back one more of all the hidden in the top 500 and ranks them higher (median 30,190
  against 33,451), so it breaks the tie. With the community values weighed in, the
  list the service stores, the root brings back 4 played in the top 100 and 12 in the top
  500 against 0026's 3 and 10.
- **A floor of 0 was measured and not kept.** Every seed never played weighs 0 there: it
  still excludes its album but connects nothing, so 40 hidden candidates fall out of the list
  (302 anywhere against 342), and a library with no plays at all would have a mean weight
  of 0 to divide by.
- **The differences are a few albums of 147,** one split of one library. They say the root
  doesn't lose to the log on the played and doesn't wreck the rest; the owner's judgment of
  the list (plan.md, phase 15's checkpoint) decides the rest.
- **The time is the same.** 0026's weight at 35b4594, the commit this phase started from,
  took 51.9 s (52.4 s real, 1.71 GB peak) on the same day, and the values kept 52.3 s (52.9 s
  real, 1.70 GB). Both are over phase 4's 46.8 s, from before the evaluation weighed in the
  community values (ADR 0032) and on a smaller catalog (821,673 candidates); this weight
  adds no time. The 0026 row above was run on this phase's build with the old weight, to
  count its played. The first run of the day
  took 69.9 s with the catalog not yet in the file cache; the times above are later runs.

## Alternatives considered

- **Plays alone, as before** — rejected: the owner's words above.
- **Refusing a track count of 0** — rejected, as above.
- **The log of 0026 over the listens** — rejected: the owner's most played album, at 1 +
  ln(1 + listens), would still count only a few times an album never played.
- **A linear curve, the listens themselves** — rejected: fewer played albums came back at
  every floor (The values), and the few albums with the most listens outweigh the rest.
- **A floor of 0** — rejected, as above.
- **The durations' sum for the album's length** — rejected: the plays are of tracks, not
  seconds, so the track count is what divides them into listens.

## Consequences

- A long album played as often as a short one, track for track, now weighs the same; one
  played through as often weighs the same whatever its length.
- The community sync's artist priorities read the seeds' weights too (`sweep::artists`), so
  they follow the listens with the lists.
- The service rebuilds the stored list at its next start after a redeploy, since
  `score::VERSION` rose; the seed lists kept on disk are recomputed the same way.
- **No single album dominates.** Measured on the owner's profile on 2026-12-06 with the
  values kept: 3,969 tagged seeds, 1,748 of them played. The heaviest seed weighs 15.0
  (1,513 plays over 7 tracks) and holds 0.5% of the seeds' total weight; the top 10 hold
  2.6%, the top 50 8.2% and the top 200 21.7%; the unplayed seeds together hold 17.1%. So
  neither the mean a score scales the weights by (ADR 0026) nor the sweep's artist
  priorities lean on one album, and the listens need no cap.
- `profile load`'s budget wasn't measured by the builder: it writes the kept profile and
  the scores, and the measuring here was read-only. Its rebuild scores the same seeds with
  weights that cost no more to compute. The orchestrator measures it at install.
