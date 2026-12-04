# 0038. A master's rating

- **Date:** 2026-12-04
- **Status:** accepted; amends [0024](0024-profile-community-and-feedback-routes.md) (each
  row of `POST /v1/community` has its release's master's rating) and
  [0030](0030-candidate-scrape.md) (a library master's versions are listed past the cap of 2
  pages, in the library tier)

## Context

The player's Community Rating column is to show a master's rating as discogs.com shows it on
a master's page: master 723 shows "Avg Rating 4.64 / 5, Ratings 21,544", the mean of the
votes on its versions, weighted by each version's votes. The Discogs API has no such value.
`GET /masters/{id}` has no community block; `GET /masters/{id}/versions` gives each version's
`stats.community` owners and wants, not its rating; `GET /masters/{id}/rating` answers 404;
and the versions list ignores `sort=have` and `sort=rating`. A release's rating comes only
from `GET /releases/{id}`, one request each, at 60 a minute.

The owner's library has about 3,000 masters. Fetching every version of every one is about
46,000 release requests. Measured on the owner's library, for masters with at least 30
versions, the 20 most-owned versions hold about 88% of the owners on average, the 30 most
owned about 94% and the 50 most owned about 98%.

## Decision

- **A master's rating is the vote-weighted mean of the ratings of its 20 most-owned
  versions,** Σ(average × count) ÷ Σcount over those with a fetched rating of at least one
  vote, with Σcount as its votes; every version when it has fewer than 20. 20 is
  `master::CHOSEN`. About 19,300 release requests for the library's masters, against 46,000
  for every version.
- **Versions are ranked by owners, `have`, the lower id first among equals.** The versions
  list gives every version's owners at 100 a page; a version's rating is unknown until it is
  fetched, and the API can't sort the list.
- **A library master is a master the catalog gives a profile release** (`release.master_id`
  above 0). Each time the kept profile or the stored list changes (a rebuilt catalog brings a
  new list), the sync's planner queues the first page of each one's versions in the library
  tier, at priority 0, and moves its pages queued before, the sweep's, into the tier.
- **A library master's versions are listed to their last page,** not to the sweep's cap of 2
  pages: a list page in the library tier queues its next page whenever there is one. A list
  the sweep stopped at its cap gets its next page queued by the planner. The list's length is
  `pagination.pages` of the reply to its highest page, read from the stored reply.
- **Once every page is listed, the 20 most owned are queued as releases in the library tier,**
  at priority 20 for the most owned down to 1, so each master's most-owned version is fetched
  first, ahead of the library's releases still waiting at 0. The sync chooses them when it
  records a library master's last page, and the planner again for every master already
  listed. They are refreshed like every release, 90 days after their fetch; a refreshed list
  whose owners moved chooses again.
- **The value, by what the community database holds:**
  1. Versions listed to the last page: the mean over the chosen versions with votes. The
     first value after the listing is the most-owned version's rating, and it comes to the
     mean of the 20 as they are fetched.
  2. Otherwise (not listed yet, a page not fetched, failed or gone): the release asked
     about's own values, when it has a vote.
  3. Otherwise none: no average and no count, never a count of 0.
- **The contract:** each row of `POST /v1/community` gains `master`, `null` when the catalog
  has the release without a master, doesn't have it, or there is no catalog; otherwise
  `master_id`, `rating_average` and `rating_count` (both `null` without a vote),
  `versions_rated` (the releases with votes in the mean, 1 or 0 before the listing) and
  `versions_chosen` (`null` until the listing, then min(20, versions)). Every field is always
  present. `/v1/recommendations` and Rediscover keep their rows as they were, since the player
  decodes them strictly with the same type as the release's own values.

## Alternatives considered

- **Every version of every library master.** Rejected: 46,000 requests, about 13 hours of the
  sync against about 5 for the top 20, for the last 12% of owners, whose versions are mostly
  rated by few.
- **The top 30 or 50.** Rejected for now: 94% and 98% of owners for half again or twice and a
  half the requests. `CHOSEN` is one constant to raise if the means move.
- **Ranking versions by votes.** Rejected: a version's votes are known only once it is
  fetched, which is what the ranking is meant to limit.
- **The library release's own rating alone.** Rejected: that is the release column, not the
  master's; it stays as the value until the versions are listed.
- **A table for each master's list length or its value.** Rejected: a new table makes the
  community database another shape, which is deleted with days of fetched values. The length
  is in the stored reply already, and the value is computed when it is read.
- **A field on every reply that carries the release's values.** Rejected: the player decodes
  the recommendations and Rediscover replies strictly with one values type, and only the
  library columns show a master's rating.

## Consequences

- The library tier now holds list requests and releases outside the profile, so the status's
  library counts include the chosen versions, and its list counts the library masters' pages.
- A master's rating moves while its versions are fetched, from the most-owned version's to the
  mean of the 20; `versions_rated` against `versions_chosen` says how far it has come.
- A master's versions listed by the sweep alone, within its 2 pages, have a value too, from
  whichever of its 20 most owned the sync fetched for other reasons.
- A reply for `POST /v1/community` reads, for each release with a master, its list's state,
  its 20 most owned and their values: a few indexed reads each.
