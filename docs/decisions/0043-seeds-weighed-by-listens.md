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
  factor only when it is rated, as before (`features::seed::weight`). `FLOOR` is 0.1 and
  `EXPONENT` 0.5, the root: 100 listens count 10, 400 count 20, and an album never played
  counts 0.1, a hundredth of the album heard 100 times. The log of 0026 made that album
  count 5.6 times an unplayed one; the root makes the weights follow what is played, and
  the floor keeps an album in the library, never played, from counting nothing.
- **The rating's factor stays 0026's.**

### The evaluation counts the played

- **`evaluate` also counts the hidden candidates with plays,** those with an album tagged
  with one of their releases that has a play, in each top, on a line after each `found`
  line, `found of the played` and `found of the played with them`
  ([ADR 0027](0027-evaluation-split.md)). A list that follows plays is judged by the albums that are played: an album never played
  says little about what the owner likes, and a weight that follows plays should bring the
  played ones back first. The counts of all the hidden stay, to show what a weight costs
  the rest.
- **The report is the command's alone.** No `/v1` reply and no page carries it, so the
  player's strict decoding isn't touched.

## Alternatives considered

- **Plays alone, as before** — rejected: the owner's words above.
- **Refusing a track count of 0** — rejected, as above.
- **The log of 0026 over the listens** — rejected: the owner's most played album, at 1 +
  ln(1 + listens), would still count only a few times an album never played.
- **The durations' sum for the album's length** — rejected: the plays are of tracks, not
  seconds, so the track count is what divides them into listens.

## Consequences

- A long album played as often as a short one, track for track, now weighs the same; one
  played through as often weighs the same whatever its length.
- The community sync's artist priorities read the seeds' weights too (`sweep::artists`), so
  they follow the listens with the lists.
