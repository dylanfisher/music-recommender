# 0042. The service keeps the sync's counts for 30 seconds

- **Date:** 2026-12-05
- **Status:** accepted; amends [0021](0021-status-page-get-and-basic-sign-in.md) ("the same
  numbers as `sync status`": the service's counts can be up to 30 s older)

## Context

The status page took 1.3 s to open on the real community database, 919,080 requests on
2026-12-05, and `POST /v1/sync/status` took the same. Two reads took nearly all of it:

- **The failed releases**, about 1.1 s. SQLite chose to walk every release in `request` by its
  `(kind, id, page)` index and look each one's `result` up, to find the rows with an error.
  There were none.
- **The counts**, about 0.5 s: one pass over every request joined to its result, grouped into
  the library, the candidates and the lists.

Both grow with the database. The owner asked (2026-12-05) to "optimize this page" and "make
sure counts are cached".

## Decision

- **The failed releases are read from `result` first.** The query names the join order with
  `CROSS JOIN`, so SQLite scans `result` once and looks up only the failed rows' requests:
  0.04 s on the same database. A unit test holds the plan.
- **The service keeps the counts for 30 seconds.** `features::status::read` takes a `Counted`,
  which holds the three parts' counts and when they were counted. Counts under 30 s old by
  the clock are used as they are; otherwise the read counts and keeps the result. The API
  makes one `Counted` and every request thread shares it, so the page and
  `POST /v1/sync/status` count once every 30 s between them, and a second request arriving
  during a count waits for it. `sync status`, the command, makes its own and always counts.
- **Only the counts are kept.** The pause, the last error, the failed releases, the requests
  in the last hour, the queue's tiers, what is next and what was fetched last, and the dumps,
  scores and backups are read on every request. The time left is computed from the counts
  and is as old as they are.

## Alternatives considered

- **Counts kept up to date in the database as replies arrive** — rejected: a new table or
  column changes the file's shape, and before the first release a file of another shape is
  deleted, a queue that took ten days to fetch. Counters in the `state` table avoid that, but
  every write path (queueing, a tier change, a fetch, a failure, a 404) has to move the right
  ones, and "due for refresh" changes with the clock, not with a write.
- **Load the counts after the page, with JavaScript or an `<iframe>`** — rejected: the pages
  have no JavaScript (ADRs 0021, 0041), and with the queries fixed a page that counts takes
  about half a second.
- **Serve old counts and count again in a background thread** — rejected: it makes only the
  reloads of an open tab faster, which nobody waits on, and adds a thread and counts of no
  bounded age.
- **A longer time than 30 s** — rejected: a profile sent or a list asked queues hundreds of
  requests at once, and the owner looks at the page to see them. 30 s is the page's own
  reload, so the page already shows numbers that old.

## Consequences

- A page opened within 30 s of the last count answers in a few milliseconds; one that counts
  takes about 0.5 s at this size, and that part still grows with the database. If it grows
  past what a page can take, the counters in `state` are the next step.
- The counts on the page and in `POST /v1/sync/status` can be up to 30 s behind the rest of
  the same reply: "fetched last" can name a release the counts don't have yet.
- A database deleted and started again shows the old file's counts for at most 30 s.
