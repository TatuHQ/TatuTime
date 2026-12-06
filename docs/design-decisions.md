# Design decisions and invariants

**Status: normative.** This page is the map of the decisions that every change —
human or model — must preserve. It does not replace the detailed pages; it names
each decision, states the rule, and points at the source of truth and the check
that enforces it.

Read it before designing a feature. When a decision changes, change this page and
the detailed page in the same pull request (an ADR for the architectural ones,
see [the decision-change process](#changing-a-decision)).

IDs are stable: quote them in issues and pull requests (`D7`, `D21`).

## 1. Architecture and storage

| ID | Rule | Detail | Enforced by |
| --- | --- | --- | --- |
| **D1** | No database. The filesystem under `TATU_DATA_DIR` is the store; the API is its only writer; the GUI is presentation only and never reads storage. | [storage-and-retention](storage-and-retention.md), [ADR-001](architecture/adr-001-filesystem-and-seams.md) | review; `gui-test` has no storage path |
| **D2** | Writes are atomic (temp file + rename), serialised by a process-local lock and a cross-process file lock. Path components come only from validated ids/codes. | [storage-and-retention](storage-and-retention.md#layout) | `src/store/io.rs`, store tests |
| **D3** | Dot files are never documents. Side indexes, the invoice timeline sidecar and the import journal are hints/auxiliary, excluded from `MAX_DOCS`, and a read must work without them. | [storage-and-retention](storage-and-retention.md) | store collection tests |
| **D4** | Existing documents must keep reading after a change. Never reinterpret or regenerate a stored document; add a field or a loader branch instead. | [AGENTS.md](../AGENTS.md) | contract tests, legacy fixtures |
| **D5** | The store is synchronous. Async code runs writes and unbounded listings on the blocking pool (`store_blocking`); bounded `get_*` reads may stay inline. This applies to new and existing features. | [store-access](store-access.md) | `tests/store_blocking_policy.rs` |
| **D6** | Side effects go through the `AppState` seams (clock, store, locks, email, transport) so tests can substitute a fake. No direct `std::time::now()`, SMTP or HTTP client in a handler. | [ADR-001](architecture/adr-001-filesystem-and-seams.md) | review; unit tests drive fakes |

## 2. Data correctness

| ID | Rule | Detail | Enforced by |
| --- | --- | --- | --- |
| **D7** | Money is **minor units** (`u64` cents); time is **hundredths** (`u32`). Floats never touch persisted values or arithmetic. | [storage-and-retention](storage-and-retention.md#exact-money-and-time) | domain/unit tests |
| **D8** | A project owns its currency and rate (required). The customer holds only the default (prefill + legacy resolution). Tasks carry no currency/rate overrides. | [AGENTS.md](../AGENTS.md) | domain tests (`effective_rates`) |
| **D9** | An issued invoice is permanent: its lines snapshot the resolved rate and its PDF is archived once and never rewritten. Settling or writing it off does **not** release the entries. Corrections are a new revision (`supersedes`/`superseded_by`); the original stays in the register and out of active aggregates. | [invoicing-and-expenses](invoicing-and-expenses.md#frozen-records) | contract tests, `InvoiceLock` |
| **D10** | Nothing is deleted automatically. Entry archiving is an operator-run pass that moves whole day folders with a sha256 manifest and leaves every reader merging them back. Timeline events are trimmed for display only. | [storage-and-retention](storage-and-retention.md#entry-growth-and-archival) | archive tests |

## 3. API contract

| ID | Rule | Detail | Enforced by |
| --- | --- | --- | --- |
| **D11** | One error shape (`{"error":{"code","message","fields?"}}`). Never expose paths, stack traces, raw OS errors or secrets. `503` refusals carry `Retry-After`. | [api](api.md#errors) | contract tests, `Error.code` enum |
| **D12** | `POST` → **201** when it mints a new addressable resource; **200** for a command/transition on an existing one. The borderline codes are deliberate and pinned. | [api](api.md#status-conventions) | `openapi.json` |
| **D13** | Validate the whole payload before any write (`deny_unknown_fields` + `domain::validate_*`). An invalid request changes nothing. | [AGENTS.md](../AGENTS.md) | contract tests (invalid shapes) |
| **D14** | Range queries are capped (400 days); lists are paginated. Do not add an unbounded query. | [api](api.md#range-queries) | contract tests |
| **D15** | `openapi.json` is the contract. Route and contract changes land together; it carries the crate version; every operation and tag has a description. | [api](api.md) | `contract_info_version_matches_the_crate`, `contract_describes_every_operation_and_declared_tag` |
| **D16** | GUI routes are an explicit allowlist in `spa_page`; `TAB_ROUTES`/`DEFAULT_ROUTE` mirror it. Unknown paths keep the JSON 404. | [api](api.md#gui-routes) | `tests::route_parity` |

## 4. Security

| ID | Rule | Detail | Enforced by |
| --- | --- | --- | --- |
| **D17** | Authorization is tiered and centralised: public (login/bootstrap/SSO), member (`require_auth`), admin (`require_admin`). A handler does not re-check a role unless it is mutation defence-in-depth. Members see and edit only their own entries/expenses; a non-owned record is **404**, not 403. | [api](api.md#authentication-tiers), [security](security.md#roles-and-private-records) | router layers, contract RBAC tests |
| **D18** | Sessions are HMAC-signed `HttpOnly`, `SameSite=Lax` cookies (24 h) with `session_version` revocation. `password_hash` is never serialised. The `Secure` flag is its own configuration axis. | [security](security.md#sessions-and-cookies) | contract tests, unit tests |
| **D19** | Every mutating request carries `X-CSRF-Protection: 1` and, when `Origin` is present, it must match the request host. Only login/bootstrap/SSO-assertion are exempt (pre-session). | [security](security.md#cross-site-request-protection) | `csrf_guard`, contract tests |
| **D20** | Passwords use Argon2id; verification runs off the async worker. Password fields are masked and never prefilled. | [security](security.md#passwords) | unit tests |
| **D21** | SSO is additive, fails closed, and never trusts an empty domain allow-list. Assertions verify signature, issuer, audience, `exp`/`nbf` and replay; JIT-provisioned users are members unless the explicit mapping says otherwise. Provider secrets live in the vault/env. | [security](security.md#single-sign-on) | SSO unit/contract tests |
| **D22** | The vault is AES-256-GCM at rest under `<data>/vault.key` (0600). A missing/malformed/wrong key is a hard boot failure — never silent regeneration. Key material is never returned or logged. | [security](security.md#credential-vault) | vault tests |
| **D23** | Security-relevant actions are audited (no secrets); failures to write the audit log must be visible, never silent. Login/SSO attempts are rate-limited. | [security](security.md#audit-log), [security](security.md#rate-limiting) | unit/contract tests |
| **D24** | Security headers (CSP, HSTS policy, frame/type/referrer) come from the router. `X-Forwarded-Host` is never trusted; the proxy must forward `Host`. | [security](security.md#response-headers) | header tests |
| **D25** | Reads are never blocked. A write to a frozen record is refused; if the lock state cannot be verified, refuse fail-closed with `503 lock_unavailable`. The check runs **inside** the write transaction. Providers: invoice, submission, claim, import. | [security](security.md#record-locks-and-invoice-permanence) | `src/lock.rs`, transaction tests |
| **D26** | Outbound email validates headers (control characters rejected), sets timeouts and caps sizes. There is no hosted payment provider — do not reintroduce one. | [invoicing-and-expenses](invoicing-and-expenses.md#pdfs-email-and-reminders) | email tests |
| **D33** | Bulk reminder email is opt-in and deduplicated: timesheet reminders are per-user and default off, invoice/month-end reminders are operator-enabled, and a run sends at most one message per recipient. Every automated send passes a shared daily budget, per-recipient cooldown and dry-run switch; links are built from `public_url`. | [reminders](reminders.md) | `bulk_mail` tests, job tests |

## 5. Frontend

| ID | Rule | Detail | Enforced by |
| --- | --- | --- | --- |
| **D27** | `web/` is dependency-free vanilla HTML/CSS/JS, embedded (no build step). User data goes in with `textContent`, never `innerHTML`; the GUI never reads storage; mutating calls send the CSRF header. | [AGENTS.md](../AGENTS.md) | jsdom + browser gate |
| **D28** | New views keep the accessibility bar: keyboard-navigable tabs, labelled fields, `aria-live`, contrast in both themes. | [AGENTS.md](../AGENTS.md) | GUI gate |

## 6. Change discipline

| ID | Rule | Detail | Enforced by |
| --- | --- | --- | --- |
| **D29** | Nothing breaks by default: no route, method, status, payload shape, client-visible header or stored byte moves. A genuine break is its own pull request naming every affected client. | [AGENTS.md](../AGENTS.md) | review |
| **D30** | Behaviour changes ship contract tests (valid **and** invalid shapes). Invariants that the type system cannot express ship a policy test. | [testing](testing.md) | CI `test` |
| **D31** | Bump the patch in `Cargo.toml`, `Cargo.lock` and `openapi.json` in the same pull request. The merge is released automatically; do not tag by hand. | [AGENTS.md](../AGENTS.md) | `contract_info_version_matches_the_crate`, `release.yml` |
| **D32** | `docs/` changes with user-visible behaviour, routes, configuration or the merge gate. `AgentRules/` is synced upstream and is never edited here. | [AGENTS.md](../AGENTS.md) | review |

## 7. Code standards from the 2026-12 review

These decisions came out of the backend and frontend review recorded in
[reviews/CODE_REVIEW_2026-12-05](reviews/CODE_REVIEW_2026-12-05.md). They apply
to new code and to existing code you touch; the linked issues migrate callers
that still predate the rule.

| ID | Rule | Detail | Enforced by |
| --- | --- | --- | --- |
| **D34** | The GUI follows [frontend-standards](frontend-standards.md): one helper per concern, `textContent` only, `api` for every `/api` call, `createSeqGuard`/`singleFlight`/`panelRefresh`, and the shared dialogs/errors. A standardisation change is **behaviour-preserving**: no visual, layout, copy or interaction change. | [frontend-standards](frontend-standards.md) | review; jsdom and browser gates |
| **D35** | Persisted state uses one atomic-write helper (write, fsync the file, rename, fsync the parent). Failures are visible: no dropped rename/encode results and no `unwrap_or_default` for state that changes behaviour. | [storage-and-retention](storage-and-retention.md), #566 | review; #566 |
| **D36** | The reminder jobs are configurations of one toolkit (state, dedupe, audit, absolute-link validation); a fix applies to all three. | [reminders](reminders.md), #567 | job tests |
| **D37** | A provider push and its sync-ledger record are one operation: the record write is never fire-and-forget, and a failure stops or backs off the batch. | [invoicing-and-expenses](invoicing-and-expenses.md), #565 | review; #565 |
| **D38** | CPU-bound parsing, decompression and PDF rendering run on the blocking pool, never a Tokio worker. This extends D5 from store I/O to CPU work. | [store-access](store-access.md), #563 | review; #563 |
| **D39** | Size caps apply on every read path: archived bytes go through the capped helper, never a bare `fs::read`. | [storage-and-retention](storage-and-retention.md), #564 | review; #564 |
| **D40** | In-process mutex poisoning has one policy: recover the guard through `mutex_ext` (caches, config, state maps). The store **writer** lock is the only fail-closed exception because a panic may have left a partial document; do not add another. | [coding-style](coding-style.md#in-process-locks), #572 | `mutex_ext::tests::poisoned_mutex_and_rwlock_guards_are_recovered` |
| **D41** | A function with many inputs takes a named parameter struct; do not add `#[allow(clippy::too_many_arguments)]`. | [coding-style](coding-style.md#parameter-structs), #572 | review; `rg too_many_arguments src` stays empty |

## Adding a feature

For anything under `web/` or `gui-test/`, read
[frontend-standards](frontend-standards.md) first; a standardisation change is
behaviour-preserving (D34), and a visual change is a design pull request.

1. **Decide the surface.** Is it a new route, a transition on an existing
   resource, or a GUI-only view? That sets the status code (D12) and the tier
   (D17).
2. **Pick the tier.** Public only for pre-session flows; member for personal
   records; admin for org-wide configuration, invoicing and approvals. Put the
   route in the matching router — do not re-check the role in the handler.
3. **Write the store method first.** It owns atomicity and locking (D2, D25).
   Validate path components and payload before writing (D13).
4. **Call it through `store_blocking`** if it is a write or an unbounded listing
   (D5). If a sync helper needs it, make the helper `async`.
5. **Keep money and time exact** (D7). Never introduce `f64` into a persisted
   value or a total.
6. **Update `openapi.json`** in the same commit (D15): summary, description,
   tags, status codes, error codes.
7. **Add contract tests** for the valid and the invalid shapes (D30). Add a
   policy test if you introduced an invariant.
8. **Update `docs/`** for anything a user or operator can see (D32), and bump
   the version (D31).
9. **Run the gates** before pushing: `cargo fmt --all -- --check`,
   `cargo clippy --all-targets -- -D warnings`,
   `cargo test --locked --all-targets`.

## Changing a decision

Architectural decisions (D1–D10) change through an ADR in
[`docs/architecture/`](architecture/) plus an entry in this register. Contract,
security or code-standard decisions (D11–D28, D33–D41) change with the code, the
contract, the tests and the detailed page in one pull request. A decision is
never changed by quietly editing a handler.

## Where the detail lives

| Topic | Page |
| --- | --- |
| Sessions, CSRF, SSO, vault, audit, locks, headers | [security](security.md) |
| Data layout, money/time, invoice permanence, archival | [storage-and-retention](storage-and-retention.md) |
| Mounts, tiers, errors, pagination, range queries | [api](api.md) |
| Invoice lifecycle, expenses, claims, retainers, sync | [invoicing-and-expenses](invoicing-and-expenses.md) |
| Timesheet and invoice reminders, schedules, links | [reminders](reminders.md) |
| Store access in async code | [store-access](store-access.md) |
| Tests and CI gates | [testing](testing.md) |
| Frontend code standard | [frontend-standards](frontend-standards.md) |
| Review verdicts and rejected findings | [reviews](reviews/README.md) |
| Why the filesystem, entity ownership, seams | [ADR-001](architecture/adr-001-filesystem-and-seams.md) |
| Repository rules and commands | [AGENTS.md](../AGENTS.md) |
| Working with a model | [model-playbook](model-playbook.md) |
