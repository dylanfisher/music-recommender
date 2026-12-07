# 0039. Backups: the databases that can't be rebuilt, gzipped to a folder in sets

- **Date:** 2026-12-05
- **Status:** accepted; amended by [0045](0045-what-was-played-lately.md) (a set also holds
  `history.sqlite`, the history of plays)

## Context

Nothing backed the data directory up. `community.sqlite` held 919,049 Discogs API replies
(10.9 GB), a month of rate-limited requests, in one copy on the Mac's disk. The owner asked
(2026-12-05) for "automatic backups of just the expensive data we fetch from discogs", then:
"lets buld this out and make it configurable via the status page, and where to save it (and
have it all save the config)". The folder will usually be on the NAS, mounted over SMB, which
may mount after `serve` starts and may not be mounted at all. `serve` writes the databases in
WAL the whole time, so a copy has to be consistent without stopping it. The page's forms are
in [ADR 0040](0040-status-page-forms.md).

## Decision

- **Config.** An optional `[backup]` table: `dir`, an absolute path, required with the table;
  `daily`, `true` or `false`, off when absent; `keep`, a whole number from 1, how many
  complete sets are kept, 2 when absent. Unknown keys are refused, as everywhere. Without the
  table backups are off. `dir` isn't checked to exist when the config is read, as `[dumps]
  dir` isn't (ADR 0022): a backup checks it when it runs.
- **Two sets by default.** The owner wants the copy off the Mac more than a history (owner,
  2026-12-05: "the main reason i want the backup is just so its not on the same machine"), so
  the default is small. It isn't 1: a backup taken after a database was emptied or damaged,
  for example by ADR 0006's reset of a file of another shape, would replace the only good
  copy within a day. With 2 the set before it survives a day longer. `keep = 1` is allowed
  for an owner who wants it.
- **Read again at each use.** `serve` doesn't hold the table from its start: the backup
  thread, the status and the pages read it from the file each time (`config::backup`, which
  runs `load`'s checks on the whole file). A save from the page takes effect without a
  restart, and config is still read in one crate only.
- **Writing it back.** `config::save_backup` is the one change the service makes to its
  config file. It removes the lines of an existing `[backup]` table, from its header line to
  the line its last value ends on (the parser gives the value's end, so a multi-line string
  is bounded), and writes the new table at the end with all three keys. Comments between the
  table's keys go with it; every other byte stays, the comments above its header and the
  blank lines and comments after its last key included, so the owner's comments and order
  survive. The folder is written as
  a TOML string by the `toml` crate, escaped. `backup` in a form a line scan can't edit
  safely (dotted keys at the top level, an inline table, a header spelled `[ backup ]` or
  `["backup"]`) is refused with an error that names the file and says to write it as a
  `[backup]` table; a sub-table is a key `load` refuses already. The result is parsed and
  must hold everything the old file held but `backup`, and the table written, so a misread
  can't be saved. It passes `load`'s checks, then replaces the file as a temporary file in
  the same folder created with mode 0600, synced and renamed over it, and the folder is
  synced. A config path that is a symlink is resolved first, and the file it points at is
  replaced in its own folder, so the link stays a link. The file is never readable by others or half written. Saves in one process take
  turns. No error carries a value from the file.
- **What a set holds.** A gzip of each database in the data directory that can't be rebuilt:
  `community.sqlite` (the fetched replies), `downloads.sqlite` (the jobs and the ledger of
  paths the service may delete, ADR 0011), `feedback.sqlite` and `rediscover.sqlite` (the
  owner's marks), and `history.sqlite` (the history of plays, ADR 0045), each as
  `<name>.gz`. The names are the stores' own constants. A database
  that doesn't exist has never been used and is skipped; a backup with none at all fails
  rather than write an empty set.
- **What it doesn't.** The catalog (rebuilt from the dumps on the NAS), the scores, the seed
  lists and the lately list (computed from the catalog, the profile and the history), and
  the kept profile (the player posts it again). Each is rebuilt by the service from something it doesn't own, and the
  catalog alone is tens of GB.
- **The copy.** Each database is copied with SQLite's `VACUUM INTO` from a read-only
  connection: one read transaction, so the copy is consistent while `serve` writes in WAL,
  and compact. The connection is opened as the status opens one (ADR 0021): it holds the
  store's `*.open.lock` shared while it opens and reads the schema, so it can't see a file
  between a reset's delete and create, and lets go before the copy, so a store's `open`
  isn't kept waiting for minutes; once open, the copy reads the file it opened. Nothing in
  the backup opens a database with a store's `open`, which can create, reset or delete a
  file: a backup never changes or deletes the owner's databases. The copy is written to
  `backup.work/` in the data directory, on local disk, since SQLite must not write its file
  to an SMB share; it is gzipped from there in a stream (flate2, the default level) into the
  set's folder, and deleted.
- **Sets.** A folder `backup-<UTC time>` in `dir`, the time as `2026-12-05T031500Z`: names
  sort by time and have no colon, which SMB refuses. It is written as `backup-<time>.partial/`,
  each file synced, and renamed only when every file is in it. A leftover `backup.work/` or
  `.partial` set from a crashed run is deleted at the start of the next backup. The last
  success isn't stored: it is the newest complete set, read from the folder (its name gives
  the time, its files the size).
- **Keeping.** After a set is complete, it and the newest `keep - 1` of the other complete
  sets are kept, and the rest deleted. The set just written is kept whatever its name says:
  after the Mac's clock steps back, its name sorts older than a set already there.
  Only folders whose names match `backup-<time>` exactly (the time read back to the same name)
  are listed, counted or deleted, and `.partial` ones only as leftovers; anything else in
  `dir` is left alone. This is the only place the backup deletes outside the data directory.
- **The folder must exist.** A missing `dir`, or one that isn't a folder, fails the backup
  with its path in the message. The backup never creates `dir`: on a NAS that isn't mounted,
  the mount point would otherwise get a local folder in its place.
- **One at a time.** A backup holds `backup.lock` in the data directory, taken without
  waiting, and `backup.running` for the status's probe: the pattern of ADR 0021's "Whether a
  sync is running", which the scores use too. A second backup, from the command or the
  thread, fails at once as busy.
- **The last failure.** Its time and message are kept in `backup.failed` in the data
  directory, so the page and `sync status`, in another process, can show it; the next success
  deletes it. A success that can't delete it is still a success: its log line and the
  command's output say the old record couldn't be removed and why, and no retry hour is set. A backup refused as busy, or without a `[backup]` table, isn't a failure of a
  backup and isn't kept.
- **When.** A thread in `serve`, always started, reads the table each time round. With
  `daily = true` it backs up when the newest complete set is 24 hours old or more, or there is
  none; without the table, or with `daily = false`, only when asked. After a failure it waits
  an hour before the next scheduled try (`RETRY_AFTER_FAILURE`, as the dumps' loop does); a
  backup asked for runs at once regardless. It wakes at least hourly to read the table again,
  and at once when the page saves it. Its waits are timed by a sleeper thread, since a sleep
  can't be cut short, and a new one starts only when none outstanding wakes in time: a
  client posting the forms in a loop doesn't pile up threads. Each outcome is logged.
- **From the command line.** `music-recommender backup` runs one backup with the config's
  table, prints a line, and fails without the table.
- **The status.** `features::status` gains the backups: off, on demand or daily, the folder,
  `keep`, the newest complete set's age and size, how many sets there are, whether one runs,
  and the last failure. A folder that can't be read is shown as such, not as "no backups",
  and a config file that no longer loads as its error. `sync status` prints it, and the page
  shows it as a section with a link to the settings page and a "Back up now" button (ADR
  0040). `POST /v1/sync/status` doesn't change: the player refuses a field it doesn't know.
- **Restore** is by hand, in the README: stop the agent, delete the database's `-wal` and
  `-shm`, gunzip the set's file into the data directory, start the agent.

## Alternatives considered

- **Copy the files with `cp` or `std::fs::copy`** — rejected: a file copied while `serve`
  writes in WAL is torn, and the `-wal` would have to be copied at the same instant.
- **The SQLite online backup API** — rejected: `VACUUM INTO` gives the same consistent copy in
  one statement with no new binding, compacted, and needs no write lock on the source.
- **`VACUUM INTO` straight to the NAS** — rejected: SQLite's locking and syncs are unreliable
  on SMB, and a dropped mount would leave a half database. The local copy costs disk space
  equal to the largest database for the length of one gzip.
- **Hold the open lock for the whole copy** — rejected: a store's `open` waits 5 s for it, so
  the sync and the API would fail for the minutes the copy of a 10 GB file takes.
- **Back up the whole data directory** — rejected: the catalog is tens of GB and rebuilt each
  month from the dumps; the five databases are what can't be fetched or computed again.
- **Keep the last success in a file** — rejected: the folder is the truth, and a file could
  say a set exists after someone deleted it.
- **Create `dir` when missing** — rejected: see "The folder must exist".
- **A restore command** — not now: a restore is rare and wants the owner watching, and the
  steps are three shell commands.

## Consequences

- A backup's read transaction stops WAL checkpoints from passing it, so `community.sqlite`'s
  `-wal` grows while a backup runs and is checkpointed after.
- The data directory needs free space for one uncompressed copy of the largest database, about
  11 GB today, while a backup runs.
- The service now writes in the `[backup]` folder: `backup-*` sets of gzipped databases, and
  it deletes older `backup-*` sets there (AGENTS.md's write boundary). With the page's forms
  (ADR 0040) anyone on the LAN can point it at another folder.
- A set gunzips to SQLite files in the shape the service had when it wrote them. Pre-release,
  a restored file of an older shape is reset when a store opens it, as any such file is.

## Amendments

- 2026-12-06: a set also holds `history.sqlite`, each album's rise in plays by day, which
  nothing else can rebuild ([ADR 0045](0045-what-was-played-lately.md)).
