# Security

This page describes how TatuTime authenticates users, protects records,
stores provider credentials and records security-relevant events. Configuration
names and precedence are in [Configuration](configuration.md).

## Sessions and cookies

- A successful sign-in issues a stateless, HMAC-SHA256-signed token in the
  `tt_session` cookie: `HttpOnly`, `Path=/`, `SameSite=Lax`, with a 24-hour
  `Max-Age`.
- The `Secure` attribute is controlled independently by
  `TATU_SECURE_COOKIES`. It defaults to on when `TATU_ENV=production` and off
  otherwise. Set `TATU_SECURE_COOKIES=0` for a plain-HTTP LAN deployment, or
  the browser discards the cookie and login loops.
- The signing key is `TATU_SESSION_SECRET`, else
  `TATU_SESSION_SECRET_FILE`, else the auto-created `<data>/session.key`.
  In production, `TATU_SESSION_SECRET` shorter than 32 bytes is a hard
  failure. A too-short or unreadable `TATU_SESSION_SECRET_FILE` is ignored
  and the auto-created key is used instead; production refuses to start if that
  file cannot be persisted. Outside production shorter values are accepted with
  a warning. The generated key keeps sessions valid across restarts and
  container upgrades.
- Logging out records the token id in `<data>/revoked.json`; the file is checked
  on every request. Password, role and active-state changes increment the user's
  session version, which invalidates sessions issued before the change. That
  makes logout immediate at a cost: every authenticated request reads the
  blocklist. Removal and demotion need no such read — they ride the session
  version — so the blocklist exists only for the case the version cannot see,
  a token that was signed out while its user stays untouched.
- The token is never stored server-side. A member who is deactivated or has
  their password changed is signed out on the next request.

## Cross-site request protection

The session cookie is `SameSite=Lax`, so a cross-site top-level navigation
can carry it. Every mutating request (`POST`, `PUT`, `DELETE`) except the
three that run before a session exists — `/api/auth/login`,
`/api/auth/bootstrap`, `/api/auth/sso/assertion` — must pass two
independent checks:

- It must carry `X-CSRF-Protection: 1`. A cross-origin page cannot set that
  header: there is no CORS middleware, so the browser strips a non-simple
  request header off a cross-origin call before it leaves. A missing header
  answers `403` with `{"error":{"code":"csrf","message":"missing X-CSRF-Protection header"}}`.
- When the caller sends an `Origin`, it must name the host the request was
  addressed by — the `Host` header, or the request target's authority for
  HTTP/2, where the host travels instead. `Host` is a forbidden header name,
  so no page script, same-origin or not, can forge it. A mismatch answers
  `403` with the same code and shape:
  `{"error":{"code":"csrf","message":"cross-site request"}}`.

A missing `Origin` is allowed on purpose: `curl`, scripts and other
non-browser clients send none, and they have no ambient cookie to abuse —
the header check still governs them. `Origin: null`, from a sandboxed frame
or a `data:` context, is refused because there is no host behind it to trust.
`X-Forwarded-Host` is deliberately never consulted: unlike `Host`, a
cross-origin caller can set it, so trusting it would let an attacker name
whatever host the check needs to see.

The host comparison is case-insensitive and fills in the scheme's default
port on both sides, so `https://app.example` matches `Host: app.example`; a
*different* port on the same host is a mismatch, because a cookie is scoped
by host alone and another service on that host could otherwise ride it.

## Passwords

Passwords are hashed with Argon2id and are never serialised to clients. Password
fields are masked and never prefilled. There is no invitation email and no
automated password-reset delivery: an administrator sets or changes a password
through **Settings → Users**.

Sign-in answers the same `401` shape for an unknown email, an inactive member
and a wrong password, but it short-circuits the first two before hashing: Argon2id
runs only for a known active identity, so response time separates "no such user"
from "wrong password". Closing that gap means hashing a dummy password for every
unknown identity, which costs every failed sign-in a full hash for a probe that
only has to be right about who exists — accepted, not fixed.

## Roles and private records

- **Admin** — manages users, owns invoices, approves submissions and claims, and
  manages retainers, catalog, templates and configuration.
- **Member** — records and edits only their own time and expenses.

Entries and expenses carry the author's `user_id`. A member sees only their own
records; an admin sees everything. A mutation attempted on a record the caller
does not own returns **404**, not 403, so its existence is not leaked. Customers,
projects, tasks and categories are shared organisation-wide reference data.

Self-deletion, self-deactivation and self-demotion are blocked. The storage layer
also refuses to remove the last active administrator and enforces unique email
addresses under its writer lock. Deleting an account is permitted only when it
has no entries, expenses, submissions, claims or running timer; deactivate an
account with history instead.

## Single sign-on

SSO is additive to local password login.

- **OIDC / signed-token** is enabled by `oidc.client_secret` (vault) or
  `TATU_OIDC_CLIENT_SECRET`. The provider name is `oidc.issuer` /
  `TATU_OIDC_ISSUER`.
- **SAML** is a stub adapter. It requires both a pinned fingerprint
  (`saml.cert_fingerprint` / `TATU_SAML_CERT_FINGERPRINT`) and a shared signing
  secret (`saml.signing_secret` / `TATU_SAML_SIGNING_SECRET`); a fingerprint
  alone does not enable it.
- **Allowed domains** are a fail-closed allow-list. Only listed email domains
  are trusted; an empty or unset list trusts no domain. In that state the server
  logs a loud boot error, registers no provider and provisions nobody, while
  local login and the rest of the timesheet keep working.
- A verified assertion for a new user provisions a member account
  just-in-time; the IdP is the password store, so the local password is
  unusable. Provider secrets resolve vault first, environment second.
- The admin-group mapping is not read uniformly: see
  [Known limitations](configuration.md#known-limitations) for the difference
  between just-in-time provisioning and the role refresh of an existing account.

## Credential vault

Integration credentials entered in **Settings** (SMTP, OAuth tokens, ICS feed
URLs and similar) are encrypted at rest with AES-256-GCM in `<data>/secrets.bin`.
The master key is `<data>/vault.key`: 24 CSPRNG bytes as 32 base64url characters
(192 bits), written atomically with mode `0600` on first boot. A restored key
file that is group- or world-readable is tightened to `0600`; if that cannot be
applied, boot fails.

The fail-closed rules are deliberately asymmetric:

- A store with **no reachable key**, a **malformed** key (not exactly 32 bytes)
  or a **wrong** key is a hard boot failure. The app never silently regenerates a
  key over an existing store and never starts with an unreadable Settings tab.
- A failure to **write** a newly generated key (for example a read-only data
  directory) disables the vault for that boot and the server continues running.
  Nothing is stored in plaintext; fix the directory and restart.

`TATU_SECRET_KEY` / `TATU_SECRET_KEY_FILE` are an optional external override
that always wins and is never copied into the data directory. While an external
key or a valid `TATU_VAULT_ENABLED` is set, the vault is operator-managed: the
enable, disable and regenerate endpoints refuse with
`409 vault_managed_externally`. The key is never returned to a client or
logged; Settings shows only its source, the fixed file name `vault.key` and a
`sha256:…` fingerprint.

`vault_enabled` is read-only through `PUT /api/admin/config` (422
`validation_failed`). Only the dedicated lifecycle endpoints write it, and
disabling while any credential is stored is refused. Removing the last secret
deletes `secrets.bin`.

> **Backup trade-off.** The generated key sits beside the ciphertext, so a backup
> of the data directory contains both `secrets.bin` and `vault.key`. Protect the
> archive like the credentials it holds, keep an extra copy of the key
> elsewhere, or use an external key file outside `/data` and store that copy
> with the backup.

## Audit log

Security-relevant events are appended as JSON lines to `<data>/audit.log`:
`{"ts":…,"event":…,"subject":…}`. The log records event kind, subject (email or
id) and time only — never passwords, tokens or secret values. It rotates at
1 MiB with one previous generation (`audit.log.1`). Administrators can read the
recent tail through the audit endpoint.

## Rate limiting

Authentication failures are counted per identity in a fixed window: eight
failures within five minutes lock that key. A successful sign-in clears the
counter. The counter map is in-process and bounded to 10,000 keys; each write
prunes elapsed windows and evicts the oldest keys, so a flood of random
identities cannot exhaust memory. The limiter is per process, not shared across
replicas, which is appropriate for a single self-hosted server.

The lockout answer carries no `Retry-After`. It is a fixed-window counter that
does not expose the remaining window, so the server cannot honestly tell a
client how long to wait, and a guessed value would be wrong for a counter
another window already reset. The transient lock answers — `write_lock_busy`
and `lock_unavailable` — do send `Retry-After`, because those know the lock
they could not take. A client that wants to know when the lock clears has to
wait out the five-minute window and retry.

## Record locks and invoice permanence

Reads are never blocked. Only a write to a frozen record is refused, with
`409` and a reason.

| Provider | What it freezes | Released by |
| --- | --- | --- |
| `InvoiceLock` | Entries **and** expenses on any **non-draft** invoice | Deleting the invoice (admin tier, any status) — otherwise nothing |
| `SubmissionLock` | Entries in a submitted or approved week | Rejecting or withdrawing a submitted week; an approved week is permanent |
| `ClaimLock` | Expenses on a submitted or approved reimbursement claim | Rejecting a submitted claim |

Draft invoices lock nothing and can be edited or deleted. Once an invoice is
issued, its lines are frozen by the archived invoice document: settling (`paid`
or `partly_paid`) or writing off (`written_off`) does **not** release the
entries, because the timesheet must never drift from what was billed. The
normal way back to editable is before issue. The deliberate exception is
deleting the invoice itself: `DELETE /api/invoices/{id}` works on any status,
removes the document, its archived PDF (imported originals included), its
payments and its timeline sidecar, and records `invoice_deleted` in
`audit.log`; the register offers it on every row behind a confirmation.

`CombinedLocks` composes the three providers. They answer from one memoised
snapshot keyed on the source collections' directory mtimes, so a per-record check
does not re-read every invoice, submission or claim document, and a changed
directory forces a single re-scan. If the lock state cannot be verified, the
write is refused fail-closed with `503 lock_unavailable`; it is never allowed
because the check was inconclusive.

## Response headers

Every answer the router produces — API, GUI, docs and assets — carries:

- `Content-Security-Policy`, including `object-src 'none'` and an explicit
  `worker-src 'self'`. The vendored GUI has no `<object>`/`<embed>` surface,
  and the only worker it runs is pdf.js loaded from this origin, so both
  clauses tighten the policy without removing a capability the app uses.
  `frame-src 'self' blob:` stays open for the pdf.js viewer iframe.
- `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`,
  `Referrer-Policy: no-referrer`.
- `X-Robots-Tag: noindex, nofollow`. The app is meant to be reachable from a
  LAN, never indexed by a crawler or search engine.
- `Permissions-Policy: camera=(), microphone=(), geolocation=(),
  interest-cohort=()`. `web/js/` calls no `navigator.*` API, so nothing the
  GUI does depends on them. `fullscreen` and the media features stay at their
  defaults on purpose: they are inherited by the pdf.js viewer iframe, and
  restricting them would disable a control rather than a capability.

`Cache-Control: no-store` is added only for `/api`, `/docs` and
`/openapi.json`: the API answers from live file state, so a shared proxy or
corporate browser cache must never replay a stale register or a stale tier
answer. The header layer sits *outside* the static-asset fallback, and
`assets.rs` already answers its own directive (`no-store` for code and markup
— `text/*` and `application/json`, `index.html` included — and `no-cache` for
images and fonts), so an unconditional insert would clobber it and turn every
view into a re-download of the vendor tree.

`Strict-Transport-Security: max-age=63072000; includeSubDomains` is emitted
only when the session cookie carries the `Secure` flag, i.e. when
`TATU_SECURE_COOKIES` claims the deployment is HTTPS-fronted. Pinning an
HSTS entry for a host that declares it serves plain HTTP could break its own
LAN serving, so the two axes stay one decision. The flag is read once at
router-build time and handed to the middleware as its state.

## Transport and deployment

- Put a TLS reverse proxy in front of the GUI when it is reachable beyond a
  trusted network, then leave `TATU_SECURE_COOKIES` at its production default.
  The proxy must **forward** the client's `Host` rather than rewrite it to the
  upstream address (nginx `$http_host`, Caddy's default), because the
  cross-site check above compares the browser's `Origin` against that
  header; a rewritten `Host` gets every legitimate browser mutation refused.
- The container is hardened by default: read-only root, `/tmp` tmpfs, all
  capabilities dropped, `no-new-privileges`, non-root uid/gid 10001, and a
  loopback-only published port unless `TATU_HOST_ADDR=0.0.0.0` is set.
- The server holds `<data>/.server.lock`; a second instance against the same data
  directory refuses to start, so two schedulers cannot fire the same jobs.
- There is no hosted-checkout or payment-provider integration. Invoice payment
  details are the customer's own bank/transfer instructions, and settlement is
  recorded manually; no card data or provider credential exists in the system.

---

Last verified against TatuTime 0.2.28.
