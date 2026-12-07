# 0048. A miss is searched again daily for a week, then weekly

- **Date:** 2026-12-07
- **Status:** accepted; amends [0014](0014-search-progress-and-the-last-miss.md),
  [0017](0017-stalled-and-offline-peers.md) and [0023](0023-requeue-and-tried-peers.md)
  (each states the miss schedule of 6 h, 1 d, 3 d, then weekly, 8 attempts)

## Context

A `not_found` job searched again 6 hours, a day, 3 days and then a week after each attempt,
8 attempts in all, the last about five weeks after the first. The owner found that this
backed off too fast: an album missing today often appears on Soulseek within days, and
searching once a day is right for the first week. Only then should the waits grow.

## Decision

After each of a job's first 7 attempts the next search is a day away, and after each of the
next 4 it is a week away. After the 12th attempt the job stays `not_found` with no
`next_attempt_at` until the owner retries it, as before. The searches run on days 1 to 7, then
14, 21, 28 and 35, so the last is about five weeks after the first, as it was.

`features::download` holds the schedule as a daily wait, the count of daily retries and a
weekly wait, with `MAX_ATTEMPTS` at 12. `MAX_ATTEMPTS` also bounds a download whose candidates
all fail: the job fails at `download` once that happens in the 12th attempt.

## Alternatives considered

- **A table of waits, as before.** Rejected: with 11 waits of two values, a daily count and
  two durations say the schedule more plainly than a table that repeats them.
- **Daily searches until the owner retries.** Rejected: an album still missing after a week
  is unlikely to turn up on any given day, and 35 searches a job over five weeks would cost
  three times the searches for little more chance of a find, against the politeness limits.
- **Daily for a week, then stop.** Rejected: it would end the search at day 7 where it used to
  run to day 35, and some albums appear weeks later.

## Consequences

- A job that never finds a copy sends 12 searches of up to 2 queries each over five weeks,
  where it sent 8. The 30 searches an hour across all jobs still caps the total.
- The first retry comes after a day, not 6 hours, so a miss caused by a peer briefly offline
  waits longer for its second try. A dropped peer's search still follows its own shorter
  schedule ([ADR 0017](0017-stalled-and-offline-peers.md)).
- The reply's shape is unchanged; only the values of `next_attempt_at` and `attempt`'s limit
  differ, so the player needs no change.
