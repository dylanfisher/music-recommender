# 0040. The status page's forms: backup settings and "Back up now", without the bearer

- **Date:** 2026-12-05
- **Status:** accepted; amends [0008](0008-http-server-on-std-net.md) (a second GET path and
  two POSTs without the bearer), [0021](0021-status-page-get-and-basic-sign-in.md) (the page
  is no longer the only GET, nor read-only) and [0031](0031-status-page-without-sign-in.md)
  (what can be done without a sign-in); amended by [0044](0044-the-recommendations-page.md) (a
  third GET path, `/status/recommendations`), [0046](0046-the-recommendations-sub-pages.md)
  (three more, its sections' pages) and
  [0047](0047-a-download-from-the-recommendations-pages.md) (a third form, the recommendations
  pages' Download button, which queues a download and is guarded by this record's check)

## Context

The owner asked (2026-12-05) for the backups ([ADR 0039](0039-backups.md)) to be
"configurable via the status page, and where to save it (and have it all save the config)".
Until now the page was read-only: one GET, `GET /status`, open without a sign-in (ADR 0031),
and every other request a POST behind `Authorization: Bearer <player_token>` (ADR 0008). A
browser's HTML form can't send the bearer, and the page has no JavaScript. A form that
changes something and has no sign-in can also be posted by another site's page through the
owner's browser (cross-site request forgery), so it needs a check a browser does on its own.

## Decision

- **A second GET.** `GET /status/backup` is a settings page: the `[backup]` table, read from
  the config file, in a form with the folder (text), daily (checkbox) and the sets to keep
  (number), and a Save button. It doesn't reload itself, as the status page does every 30 s,
  since a reload would wipe a half-typed form. It links back to `/status`. The path is matched
  whole, as `/status` is.
- **Two POSTs from forms.** `POST /status/backup` saves the form, a body of
  `application/x-www-form-urlencoded` (`dir`, `keep`, and `daily=on` when checked; an
  unchecked box is absent). The body is decoded by hand, `+` as a space and `%XX` as a byte;
  a bad escape, text that isn't UTF-8, a field the form doesn't have or one sent twice is
  refused. The folder must be absolute and a folder that exists now; `keep` a whole number
  from 1 to 100. It saves through `config::save_backup` (ADR 0039), wakes the backup thread to
  read the table, and answers `303 See Other` to `/status/backup`, so a reload doesn't post
  again. A refusal is the settings page again with the message, escaped, and the values sent,
  with a 400. `POST /status/backup/run` is the status page's "Back up now", a form whose only
  control is the button: it asks the backup thread for a backup and answers `303` to
  `/status`; without a `[backup]` table it is an HTML 400 that says to set the folder first.
- **The `Origin` check instead of the bearer.** The two POSTs are taken only when the request
  has exactly one `Origin` header, and it is `http://` followed by the request's one `Host`
  header, compared without regard to case. A browser sends `Origin` with every form POST and
  a page can't change it, so a form posted from another site names that site (or `null`) and
  gets an HTML `403`, as does a request with no `Origin`. The `Host` header must also name
  this Mac in a form a public name can't take (see Amendments): a page on a name the
  attacker controls sends that name as both `Host` and `Origin`, and the comparison alone
  would pass it. They are matched before the bearer,
  as `GET /status` is, and their body is capped at 4 KB. Every other POST path keeps the
  bearer first and then the 404 (ADR 0008), `/status/backup/x` included.
- **Methods.** `Allow` names what each path takes: `GET` for `/status`, `GET, POST` for
  `/status/backup`, and `POST` for every other path, `/status/backup/run` included.
- **The cap on `keep` is 100**: at a few GB a set, more fills a large share of a NAS, and is
  more likely a slip than a plan. The config file itself takes any whole number from 1, for
  an owner who edits it by hand.

## Alternatives considered

- **Sign in to the forms** with HTTP Basic or the player token — rejected: the owner dropped
  the page's sign-in in ADR 0031 and asked for the setting on the page; a prompt for the
  forms alone brings it back.
- **A CSRF token in the form** — rejected for now: it needs state per page load or a secret to
  sign with, and the `Origin` check with the `Host` rule stops the same attack in every
  browser the owner uses.
- **Check `Referer`** — rejected: browsers may drop it by policy, and `Origin` is what they
  send for this purpose.
- **JSON POSTs from JavaScript** — rejected: the page has no script, and a form works with
  none.
- **A form crate or a URL-decoding crate** — rejected: the decoding is twenty lines.

## Consequences

- **Anyone on the LAN can change the backup settings or start a backup.** The page has no
  sign-in (ADR 0031, the owner's choice), so anyone who can reach the port can change the
  backup folder, turn backups off, or start one. The service will then write `backup-*`
  folders holding gzipped copies of its databases into any existing folder its user can
  write, and delete older `backup-*` folders there. It never shows or writes a secret: the
  form and its replies hold the folder, `daily` and `keep`, and the config writer changes
  only the `[backup]` table. It never writes anything else. The owner asked for the setting
  on the page ("make it configurable via the status page") on 2026-12-05.
- The forms are the first change a browser can make to the service; a later form follows the
  same pattern: a GET page, a POST checked by `Host` and `Origin`, a 303 after it.
- The player's routes and their shapes are unchanged; `POST /v1/sync/status` doesn't show the
  backups, since the shipped player refuses a field it doesn't know.
- A browser that opens the page at a name with a dot that isn't `.local`, say a name the
  owner adds for the Mac in DNS, gets the 403 on both forms: open it at the IP address, the
  `.local` name or the bare host name instead.

## Amendments

- 2026-12-05: the `Origin` check alone didn't stop another site. A page on a name the attacker
  rebinds in DNS to this Mac's LAN address is the same origin to the browser, and sends
  `Host: evil.example:7878` with `Origin: http://evil.example:7878`, which match. Before the
  comparison the two POSTs now also need the one `Host` header's host to be an IP address
  literal (v4, or v6 in brackets), `localhost`, a name ending in `.local`, or a name with no
  dot, without regard to case and with an optional `:port`. A public name is none of those,
  so a rebound name gets the same HTML `403`. This stops other sites' pages in the owner's
  browser; it doesn't add a sign-in, so any client on the LAN can still post the forms.
