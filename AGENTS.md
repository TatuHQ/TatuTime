# AI Agent Rules — TatuTime

Rules and guidelines for AI agents working on TatuTime.

## Shared rules

Organisation-wide rules live in [`AgentRules/`](AgentRules/) and apply to every repository.
Read them before making changes. This file records only what is specific to this repository.

**`AgentRules/` is synced automatically from
[TatuAgentRules](http://192.168.2.252:3000/tatuhq/TatuAgentRules), the single source of
truth shared with [TatuTestAPI](http://192.168.2.252:3000/tatuhq/TatuTestAPI) and
[TatuTestGUI](http://192.168.2.252:3000/tatuhq/TatuTestGUI). Do not edit
files under `AgentRules/` in this repository — submit changes against TatuAgentRules instead and
they will arrive here as an automated pull request.**

---

## Repository-specific rules

### What this project is

TatuTime is a timesheet system: time entries recorded per day/week against a
customer and project code, with per-customer and per-project currency and hourly
rate. A single Rust binary serves the REST API, the browser GUI and the API docs;
data is file-based JSON (no database), mirroring the TatuTest suite philosophy.
The GUI is a presentation layer and nothing more — it never reads storage.

### Production application

TatuTime runs against a company's real timesheet data. There is no staging
instance, no disposable data set and no operator waiting to be told: assume
every change lands in front of live data and live users.

- **Nothing can be breaking.** A change may not move a route or HTTP method, a
  status code, a request or response shape, a header a client depends on, or any
  stored byte. Additive is the default: a new field, a new route, a
  narrower refusal. When something genuinely has to break, it gets its own
  pull request, and its body names the break and every client it affects.
- **Data integrity outranks every other consideration.** The API is the only
  writer, so writes stay atomic (tmp + rename), every payload is validated
  before anything is written, and no change may reinterpret a document that
  already exists: a legacy record has to read after the change, not be
  regenerated. "A later migration will fix it" is not an argument.
- **Say what the change assumes about the deployment.** Configuration arrives as
  `TATU_*` environment variables over a data directory an operator owns. If the
  change depends on the reverse proxy, TLS termination, file permissions or the
  container's hardening, the commit body states that assumption so the reviewer
  can confirm it against the real host.
- **A human reviews and merges.** An agent opens the pull request, posts its
  findings as review comments, and stops. It does not merge, does not close an
  issue before its fix has landed, does not touch Settings → Branches, and never
  force-pushes or rewrites a branch whose commit SHAs are already quoted in
  posted comments — merge `main` into the branch instead. After the merge, an
  issue the keywords missed is closed with a comment recording the verdict and
  the commit that answers it.
- **Verify before pushing, not after.** The gates listed under Commands must be
  green locally before a branch is pushed; the workflows are push-only, so a
  red run costs the reviewer a queue's wait on a self-hosted runner.

### Store access in async handlers

**This is the standard for every feature, new or existing.** `Store` is
`std::fs`. Its writer lock polls a cross-process lock file with
`std::thread::sleep` for up to 5 s, and a listing walks a collection or a date
range. Neither may run on a Tokio worker:

- In an `async fn` under `src/api/`, use `store_blocking(...).await?` for every
  write (`put_/delete_/update_/create_/ensure_/mark_/commit_/remove_/rename_/reset_/write_`)
  and every unbounded read (`list_/merged_/has_`).
- Bounded point reads (`get_*`) and the `root` / `clone` / `data_dir` accessors
  may stay inline.
- New code follows the rule. When a change touches an existing handler that
  still calls the store directly, it converts that call in the same pull
  request.
- A reviewed exception is marked `// store-blocking: allowed — <reason>` on the
  call (or the line above), and the pull request states the reason.
- `tests/store_blocking_policy.rs` enforces the rule. The full table, examples,
  the typed-error pattern and the migration steps are in
  [`docs/store-access.md`](docs/store-access.md).

### Branching

This repository is **`main`-only**: there is no `develop` branch and none is
expected. Every change — feature, fix, chore or dependency bump — is proposed as
a pull request branched from `main` and merged back into `main`, and Renovate
targets `main` too. The shared rules in
[`AgentRules/coding/branching-and-git.md`](AgentRules/coding/branching-and-git.md)
describe a Gitflow flow with a `develop` branch; for this repository, read them
as requiring the default branch only and substitute `main` for `develop`
throughout. That divergence is deliberate and repository-specific — `AgentRules/`
is auto-synced from TatuAgentRules and must not be edited here, so reconciling
the upstream wording is an upstream change, not a local one.

Forgejo only auto-closes an issue when the keyword precedes **each** number —
`Closes #505, #506` closes #505 alone, which is what happened to #517. Repeat
the keyword per issue (`Closes #505` and `Closes #506` on separate lines), and
write it as ordinary text: a keyword inside a code fence or a backtick span is
not parsed, so the pull request merges as if it had named nothing (#530). Then
check the issue list after the merge: closing an issue explicitly is fine when
the keywords missed it.

Pull requests open from
[`.forgejo/PULL_REQUEST_TEMPLATE.md`](.forgejo/PULL_REQUEST_TEMPLATE.md), which carries
that reminder plus the verification gates and the patch bump. Forgejo reads it from the
default branch only, so when a rule below changes, update the template with it.

### CI and the merge gate

The workflows are **push-only** (#505), and branch protection on `main` requires
the `(push)` contexts; a `(pull_request)` context can never be satisfied. Forgejo
cannot be asked whether protection and CI still agree, so the list is pinned in
[`.forgejo/required-checks.txt`](.forgejo/required-checks.txt) and the `policy`
job diffs it against the workflow definitions (#518). Rename a job or a workflow
and you must update that file **and** Settings → Branches → `main`; see
[`docs/testing.md`](docs/testing.md#the-merge-gate).

### Releases

The crate version in [`Cargo.toml`](Cargo.toml) **is** the release version: a
PR bumps the patch inside the change that lands, and the merged commit is the
one that gets tagged. **Bump the patch in your PR.**

`openapi.json` carries the same number in `info.version`: the spec is served from the
checked-in file (`OPENAPI` in `src/lib.rs` is an `include_str!`), so a release that
bumps `Cargo.toml` and not the spec documents the previous build to every client that
reads `/openapi.json`. `contract_info_version_matches_the_crate` fails the contract
suite when the two drift (#523), so bump `Cargo.toml`, `Cargo.lock` and `openapi.json`
in one commit.

Releasing is no longer a manual step.
[`.forgejo/workflows/release.yml`](.forgejo/workflows/release.yml) runs on every
push to `main` and releases the commit it is given: it creates the annotated
tag `v<version>` and the Forgejo release, whose notes are built from the
`git log` commits since the previous release.

A version that is already tagged falls back to build metadata instead of
colliding, so no commit can go unreleased: a merge that carries no bump — a
Renovate dependency bump, which cannot edit `Cargo.toml`, or any human PR that
forgets the bump — is released as `v<version>+<short-sha>`, semver build metadata
identifying the commit. The workflow never deletes, moves or rewrites an existing
tag or release, and re-running it on a commit that already has its tag and
release is a no-op. That is what makes the "a release on every commit that lands
in `main`" rule hold by construction (#352); the carve-out recorded by hand on
the `v0.1.8` release notes is no longer needed.

### Dependency updates

Renovate — the replacement for GitHub's Dependabot — runs centrally for the
`tatuhq` organisation and opens one grouped PR of scheduled Cargo, npm, Docker
base-image and action-pin updates when updates are available. See
[`renovate.json`](renovate.json); security updates may arrive separately.
Forgejo has no Dependabot: Renovate opens the pull requests. Patch, minor, pin
and digest updates automerge once the required branch-protection checks pass
(`renovate.json` sets `platformAutomerge`); major bumps — and anything
unclassified — still need review against their release notes before merging.

### Architecture invariants

The consolidated register every change must preserve is
[`docs/design-decisions.md`](docs/design-decisions.md) (D1–D39). The model
workflow — read order, non-negotiables and the verification protocol — is
[`docs/model-playbook.md`](docs/model-playbook.md). The detail below remains the
repository-specific source for each decision.

- Money is **minor units** (`u64` cents) and hours are **hundredths** (`u32`);
  floats never touch persisted values. Rate resolution: a project always
  carries its own currency + rate (required, #11); the customer holds the
  *default* used only to prefill new projects and to resolve legacy documents
  (see `domain::effective_rates`, `domain::project_from_bytes`).
- Tasks carry no currency or rate overrides. Legacy task billing fields are
  ignored on load; task entries use the existing person/project/customer rate
  resolution and project/customer currency resolution.
- Storage layout below `TATU_DATA_DIR` (the API is the only writer):
  `customers/<id>.json`, `customers/<id>/projects/<CODE>.json`,
  `customers/<id>/projects/<CODE>/tasks/<TASK>.json` (optional task tier, #38),
  `entries/<YYYY-MM-DD>/<id>.json`, `invoices/<id>.json`, `users/<id>.json`,
  `categories/<id>.json`, `expenses/<id>.json`, `submissions/<id>.json`,
  the admin-only `imports/<id>.json` + `imports/<id>/{time.csv,expenses.csv,invoices.zip}`,
  `plus audit.log` (#52), `revoked.json` (#45), `scheduler.json` (#61),
  `secrets.bin` (#77, AES-256-GCM encrypted) and the auto-created `vault.key`
  (master key, 0600), `config.json` + `session.key`
  (#94), `.server.lock` (single-instance guard), the `retainers/`, `claims/`,
  `schedules/`, `timers/`, `items/` and `notifications/` doc folders,
  `sync/accounting.json` (#33), archived
  `invoices/<id>.pdf` (#113), `invoices/.seq.json` (number ledger, B3),
  `invoices/.timeline.<id>.json` (#349 per-invoice timeline sidecar),
  `imports/.journal.<id>.json` (#401 write-ahead import journal) and
  the `*.idx.*` side indexes (D3): `invoices/.idx.numbers.json`,
  `users/.idx.emails.json`, the #335 per-user read indexes
  `entries/.idx.users.json` + `expenses/.idx.users.json`, and the #350 cold id
  index `archive/entries/.idx.ids.json` (written only by the archival pass; every
  read treats it as a hint), plus the cold tree that
  #349 retention primitive relocates whole day folders to —
  `archive/entries/<YYYY-MM>/<YYYY-MM-DD>/<id>.json`, written by an
  operator-run `archive_entries_before` pass (same bytes, with a per-run sha256
  manifest; every reader merges it back in — a relocated day still reads by date,
  range and id, and the lifetime scans count it exactly once, the #350 read story).
  Dot files are never documents — the collection reader skips them, so a side
  index — the timeline sidecar included — stays out of the `MAX_DOCS` count.
  Atomic writes (tmp + rename).
- **In-app backups:** Settings → Backup writes unencrypted ZIPs of the data
  directory (files at the archive root, so restore is extracting into the data
  dir) to a sibling `Backup/` folder (`/Backup` in the image;
  `TATU_BACKUP_DIR` overrides). Since #614 the first ZIP entry is a
  `manifest.json` (size + sha256 per file), so `tatu-time --verify` checks an
  archive without extracting it; the store never reads that root file back as
  a document, and a data-root `manifest.json` is left out of the next archive
  (the name is reserved for the manifest entry). Names are
  `<datetime>_tatutime-backup_<company>.zip`, timestamped and slugged in the
  server's local zone. `backup_enabled` / `backup_cadence` / `backup_time` are
  whitelisted `config.json` keys; a 60-second scheduler job reads them live.
  No retention pass: archives are never deleted automatically.
- **Secret vault (#77):** admin-entered integration credentials are encrypted at
  rest (AES-256-GCM) under a master key created automatically on first boot at
  `<data>/vault.key` — 24 CSPRNG bytes as 32 base64url characters (192 bits),
  written 0600 and atomically. An existing key file that is group/world-readable
  is tightened to 0600 on read; if that cannot be applied boot fails with an
  operator message. `TATU_SECRET_KEY` / `TATU_SECRET_KEY_FILE` are an
  optional override that always wins and is never copied into the data
  directory. Fail-closed: a store (`secrets.bin`) with no reachable key, a
  malformed key (not exactly 32 bytes) or a wrong key is a hard boot failure —
  never silent regeneration. `vault_enabled` (default true) opts out, but it is
  read-only through `PUT /api/admin/config` (422 `validation_failed`): only the
  dedicated lifecycle endpoints write it, and disabling while any credential is
  stored is refused. A valid `TATU_VAULT_ENABLED` (or an env key/`*_FILE`)
  makes the vault operator-managed: enable/disable/regenerate refuse with 409
  `vault_managed_externally` and `can_enable`/`can_disable` are false. The key is
  never returned to clients (source, fingerprint and the fixed file name only)
  or logged; removing the last stored secret deletes `secrets.bin`.
- **Locking (#18 seam):** entry edits/deletes and expense deletes consult
  `CombinedLocks`, which composes `InvoiceLock` (entries **and** expenses on
  any **non-draft** invoice — #8/#114. **Invoiced records are permanent:**
  issuing freezes them and settling (`paid`) or writing off (`written_off`)
  does **not** release them, because the archived invoice document is the
  record of what was billed and the timesheet must never drift from it. The
  only way back to editable is before issue (drafts lock nothing). The one
  explicit escape hatch is deleting the invoice itself: `DELETE
  /api/invoices/{id}` works on **any** status (admin tier, every register row
  offers it), removes the document, its archived PDF (an imported original
  included), its payment ledger and its timeline sidecar under one
  writer-lock, clears the opposite `supersedes`/`superseded_by` link, records
  `invoice_deleted` in the audit log, and therefore releases the entries it
  locked. The GUI reflects all of it by hiding the actions of invoiced rows,
  showing a lock that links to the invoice, and confirming before a delete),
  `SubmissionLock` (entries in a
  submitted/approved week, #16), `ClaimLock` (expenses on a
  submitted/approved reimbursement claim, #24 — the #190 follow-up, no longer
  a direct scan in `api::expenses`) and `ImportLock` (#398: entries/expenses
  whose import provenance marks them invoiced in the source system; permanent,
  and independent of any local invoice). Reads are never blocked. If the lock
  state cannot be verified the write is refused fail-closed with 503
  `lock_unavailable` (#185) — never allowed because the check was
  inconclusive. The invoice, submission and claim providers answer from one
  memoized `store::LockSnapshot` keyed on the source collections' directory
  mtimes (#255): a per-record check no longer re-reads
  every invoice/submission/claim document, a changed directory stamp forces a
  single re-scan (so the set can never go stale behind an atomic tmp+rename
  write), and a scan failure is never cached. `ImportLock` reads the
  provenance carried by the record itself; the submission path answers from
  the week's already-loaded records (`EntryLock::locked_entries_of`), so
  submitting a week never scans the whole entry tree.
- Every payload is validated against the contract before any write
  (`deny_unknown_fields` + `domain::validate_*`); no partial persistence.
  Errors use the single JSON shape in `openapi.json`; responses never expose
  paths or raw filesystem errors.
- The **contract is `openapi.json`** (checked in, served at `/openapi.json`,
  rendered at `/docs`). Route changes and contract changes land in the same
  commit. Range queries are capped at 400 days. The contract documents itself:
  every operation carries a `summary` **and** a `description`, and every tag an
  operation uses is declared with its own `description`
  (`contract_describes_every_operation_and_declared_tag`, #524).
- **Page routing:** the JSON API is mounted under `/api` (`nest` in
  `build_router`); only `/healthz`, `/openapi.json`, `/docs` and the GUI stay
  at the root. Each GUI view owns a top-level path (`/timesheets/day|week|
  calendar`, `/customers`, `/projects`, `/tasks`, `/invoices`, `/expenses`,
  `/approvals`, `/reports`, `/settings/security`, `/settings/users`,
  `/settings/company`, `/settings/invoice-template`, `/settings/catalog`,
  `/settings/expenses`, `/settings/email`, `/settings/import`). `spa_page` (lib.rs) is the
  case-insensitive allowlist serving
  `index.html`; unknown paths keep the JSON 404. `TAB_ROUTES`/`DEFAULT_ROUTE`
  in `web/js/route.js` mirror that list; `tests::route_parity` fails the build if the two drift (#264).
- `web/` is dependency-free vanilla HTML/CSS/JS embedded via rust-embed (no
  build step). All DOM data is inserted with `textContent`, never `innerHTML`.
  Follow [`docs/frontend-standards.md`](docs/frontend-standards.md) (D34) for
  `web/` and `gui-test/`: shared DOM/API/state helpers, no raw `/api` fetch,
  `createSeqGuard`/`singleFlight`/`panelRefresh`, and **no visual or layout
  change in a standardisation pull request**.
- **Auth (#19):** users are file-based (`users/<id>.json`), passwords argon2id,
  sessions are HMAC-signed HttpOnly cookies (`tt_session`). Data routes require a
  valid session; `/api/users` requires `admin`. First-run `/api/auth/bootstrap` creates
  the initial admin only while no users exist. Key: `TATU_SESSION_SECRET[_FILE]`
  else the auto-created `<data>/session.key`, so restarts keep sessions (#94);
  the `Secure` cookie flag is the independent `TATU_SECURE_COOKIES` axis
  (default on iff `TATU_ENV=production`; `=0` allows plain-HTTP LAN serving,
  review A5). `password_hash` is never serialised to clients.
- **SSO (#32, #260):** identity providers (OIDC/signed-token, SAML stub) are
  additive to local login and JIT-provision members from a verified assertion.
  `allowed_domains` is a **fail-closed allow-list**: only listed domains are
  trusted and an empty/unset list denies every domain — `registry_from_vault`
  then registers no provider and logs a loud boot error (#260, mirroring vault
  #77). Provider secrets stay in the vault/env, never in the repo or responses.
- **RBAC / private-per-user (#51):** entries and expenses carry `user_id` (the
  author). A **member** sees/edits only their own records; an **admin** sees all
  and owns `/api/invoices` (admin tier) and submission approval. Enforce via
  `visible_to()` on reads and by ownership check on mutations (a non-owned record
  returns 404, not 403, to avoid leaking existence). Customers/projects/tasks/
  categories are shared org-wide reference data (any authenticated user).
- **Invoices (#8):** generated from a period's billable, not-yet-invoiced entries; each line snapshots the resolved rate at generation, so a later rate change never rewrites an issued invoice. Issuing sets `status=issued`, which the `InvoiceLock` (a `lock::EntryLock` provider wired in `AppState`) uses to reject edits/deletes of referenced entries with 409. Draft invoices do not lock. Every builder (the API draft/preview pipeline and the recurring scheduler) resolves already-invoiced lines through one shared predicate, `domain::already_invoiced`, which excludes **every non-draft** invoice: settling (`paid`/`partly_paid`) or writing off an invoice releases its entries from the edit lock but never re-bills them (#248). Invoice number is sequential (`INV-0001`).
  Editing a sent or imported invoice never rewrites it: `POST
  /api/invoices/{id}/revise` creates a **correction revision** with its own id,
  the same number and its own PDF, `supersedes` on the revision and
  `superseded_by` on the untouched original — which stays in the register and
  out of every active aggregate. The reviewed `status` may return the revision
  to draft. Import provenance is **not** a status: the register shows one
  status per invoice and the import is a history entry on the timeline; the
  import review's `Subtotal`/`Payments` overrides win over the PDF's own text
  while the original PDF is archived byte-for-byte.
- **Getting paid is provider-free (by design):** there is **no** hosted-checkout
  or payment-provider integration — no Stripe, no PayPal, no webhook receiver,
  no demo-flag env vars. An invoice answers "how does this client pay us" from
  `Customer::payment_details` (bank name and address, account name/number/type,
  routing number, IBAN, BIC, reference, free-text instructions;
  `domain::PaymentDetails`), rendered into
  the GUI's *Get paid* panel, the invoice/reminder emails ("How to pay") and
  the document PDF, plus the `%payment_details%` template variable. Settlement
  is recorded manually (`POST /invoices/{id}/pay`, ledger `method: "manual"`);
  nothing in the invoice lifecycle prompts for, blocks on, or depends on an
  external payment provider. Do not reintroduce one.
- **HTTP status codes (C8):** a `POST` returns **201** when it mints a new,
  client-addressable resource (`POST /api/customers`, `/api/entries`,
  `/api/invoices`, `/api/claims` → a new reimbursement claim, …).
  It returns **200** when it is a *command or transition on an existing
  resource* and hands back that resource's new state (`/invoices/{id}/issue`,
  `/invoices/{id}/pay`, `/timer/stop` — which materialises the derived entry
  but is a stop of the existing timer — and `/claims/{id}/submit`). The two
  borderline cases are deliberate, not drift; the codes are pinned in
  `openapi.json`.

### Commands

| Task | Command |
| --- | --- |
| Run (GUI + API on :8080, data in `./Data`) | `cargo run` |
| All tests (domain units + HTTP contract) | `cargo test --all-targets` |
| Format check / apply | `cargo fmt --all -- --check` / `cargo fmt --all` |
| Lint (CI treats all clippy lints as errors) | `cargo clippy --all-targets -- -D warnings` |
| Latest version of a crate | `cargo info <crate>` (or crates.io API) |
| Container image (distroless, uid 10001, ~41 MiB) | `docker build -t tatutime .` |
| Container run (hardened, loopback-only) | `docker run -d --read-only --tmpfs /tmp --cap-drop ALL --security-opt no-new-privileges -p 127.0.0.1:8080:8080 -v tatutime-data:/data -v tatutime-backups:/Backup tatutime` |
| Container stack (same hardening, from `docker-compose.yml`) | `docker compose up -d` |

The toolchain is pinned by `rust-toolchain.toml` and the Dockerfile/CI images
carry the same version; bump all three in one intentional PR.

### Test policy beyond the shared rules

- Behaviour changes ship with contract tests in `tests/contract/` (entry point
  `tests/contract/main.rs`; in-process router, temp data dir); cover the invalid
  shapes too — rejection without persistence is part of the contract.
- Accessibility: the GUI keeps keyboard-navigable tabs, labelled fields,
  `aria-live` announcements and passing contrast in light/dark themes; check
  new views against the same bar.


<!-- shared-rules-table:begin -->
| Area | Rules |
| --- | --- |
| API & data contracts | [`AgentRules/coding/api-and-data-contracts.md`](AgentRules/coding/api-and-data-contracts.md) |
| Branching & git | [`AgentRules/coding/branching-and-git.md`](AgentRules/coding/branching-and-git.md) |
| Code review | [`AgentRules/coding/code-review.md`](AgentRules/coding/code-review.md) |
| Dependencies | [`AgentRules/coding/dependencies.md`](AgentRules/coding/dependencies.md) |
| Peak-hour warnings | [`AgentRules/generic/peak-hours.md`](AgentRules/generic/peak-hours.md) |
| Principles | [`AgentRules/generic/principles.md`](AgentRules/generic/principles.md) |
| Ticket template | [`AgentRules/project-management/ticket-template.md`](AgentRules/project-management/ticket-template.md) |
| Ticket workflow | [`AgentRules/project-management/workflow.md`](AgentRules/project-management/workflow.md) |
| Security | [`AgentRules/security/security.md`](AgentRules/security/security.md) |
| Contract tests | [`AgentRules/test/contract.md`](AgentRules/test/contract.md) |
| Performance tests | [`AgentRules/test/performance.md`](AgentRules/test/performance.md) |
| Browser & end-to-end tests | [`AgentRules/test/ui.md`](AgentRules/test/ui.md) |
| Unit tests | [`AgentRules/test/unit.md`](AgentRules/test/unit.md) |
<!-- shared-rules-table:end -->
