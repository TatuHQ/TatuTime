# Code and standardisation review — TatuTime (2026-12-05)

> *Historical snapshot — not current guidance.* The normative rules are
> [design-decisions](../design-decisions.md) (D34–D39) and
> [frontend-standards](../frontend-standards.md). This page records what was
> reviewed, what was accepted or rejected, and why.

Branch: `main` at `1be66e6d` (v0.2.44). Method: a Qwen4 35B-A3B `xhigh` pass over
13 selected backend subsystems and 13 frontend units, a full-tree static pass
with `#[cfg(test)]` modules stripped, then DeepSeek verification of every
material finding against the tree. Findings were filed only after verification;
false positives were withdrawn and are listed below.

**Scope honestly stated:** this is a risk-weighted review, not a line-by-line
audit of every file. The deep pass covered auth/session, SSO/calendar/OAuth,
vault/providers, store core and collections, API core/features/invoicing,
domain core and invoice import, jobs, email/backup/imports, config/runtime, the
GUI core, timesheets, invoices, settings, boot and `index.html`. The remainder
was covered by the static scan (panics, ignored results, blocking I/O, unsafe
patterns) but not read in depth. A clean result here is not a clean bill of
health for an unlisted module.

### What already holds (backend)

The production panic surface is small: after stripping `#[cfg(test)]` modules
the static pass found 8 `unwrap()`, 39 `expect(` and **0** `panic!`. The findings
below are therefore about swallowed failures, duplicated scaffolding and
atomicity, not crash-first code. Authorization, CSRF and the one error shape are
centralised and contract-tested; the pass did not find a route outside its
tier or a raw OS error in a response.

## 1. Accepted findings

### Security

| Severity | Finding | Issue | Verdict |
| --- | --- | --- | --- |
| P2 | SMTP sends `AUTH LOGIN` on non-465/587 ports; the plaintext relay mode is documented, but credentials are still sent over it. | #560 | Valid; downgraded from P1 because the plaintext mode is an explicit trade-off. |
| P3 | Attachment `filename="…"` does not escape `"`/`\`, so a name can break out of the quoted MIME parameter. CRLF is already rejected, so this is parameter confusion, not header injection. | #568 | Valid. |

### Stability and data integrity

| Severity | Finding | Issue | Verdict |
| --- | --- | --- | --- |
| P2 | `vault::hint` slices by byte offset; a secret ending in a 3/4-byte UTF-8 character panics the admin secrets list. | #561 | Valid. |
| P2 | Reminder notifications `unwrap_or_default()` store reads, so a read error broadcasts "no time logged today" to every active user. | #562 | Valid. |
| P2 | CSV/ZIP parsing runs on the async worker; bounded upload size does not bound decompression CPU. | #563 | Valid. |
| P2 | Issuing/revising reads the archived PDF with `fs::read`, bypassing `MAX_PDF_BYTES`. | #564 | Valid; local file, but an OOM path. |
| P2 | Accounting retry discards `record_sync` failures; a successful push whose ledger write failed remains `Failed` and can be pushed again. | #565 | Valid; provider idempotency keys reduce but do not remove the risk. |
| P2 | Atomic state writes differ across revoke/scheduler/email reminders/store/vault; some drop rename/encode errors and write an empty file on an encode failure. | #566 | Valid; also the mechanism behind a revoked session surviving a restart. |
| P2 | The three reminder jobs duplicate state/dedupe/audit/link code with divergent error and URL-validation behaviour. | #567 | Valid. |
| P3 | Preview marks the import reviewed with `let _ = …`, then reports success. | #569 | Valid. |
| P3 | Category uniqueness is checked outside the write, so concurrent creates can duplicate a name. | #570 | Valid. |
| P3 | SMTP reply reads use a per-read timeout, so a drip can hold a blocking worker. | #571 | Valid. |

### Standardisation and modernisation

| Severity | Finding | Issue | Verdict |
| --- | --- | --- | --- |
| P3 | `ValidJson`/`OptionalValidJson` duplicate the extractor core; mutex poisoning has three policies; six `too_many_arguments` allows; static security headers are re-parsed per response; `Store::open` hardcodes collection directories. | #572 | Valid; grouped because each is mechanical. |

## 2. Rejected or withdrawn findings

These were reported by the model pass or the static scan and deliberately **not**
filed. Recording them stops the next review repeating the work.

| Claim | Verdict | Evidence |
| --- | --- | --- |
| `sha256` path parameter enables traversal in the imported-PDF route. | **Invalid.** | The value is compared with `source.sha256`; the archive path is built from the import id, not the request string (`src/store/imports.rs:1296`). |
| `safe_filename` collisions can overwrite archived PDFs. | **Invalid.** | The archive path is `invoices/<uuid>.pdf` (`src/store/invoices.rs:214`); `safe_filename` is only the download name. |
| `let _ = sample_document(...)` discards a render error, so broken templates persist. | **Invalid.** | `sample_document` returns `pdf::Doc`, not `Result`; there is no error to discard (`src/api/invoicing/preview.rs:260`). |
| `AppConfig::update` mutates live config before a later key fails. | **Invalid.** | It mutates a local copy; the app config is only replaced after a successful update. |
| Random AES-GCM nonces hit the 2^32 birthday bound. | **Theoretical.** | The bound is correct, but it is far outside the lifetime writes of this vault; not actionable without a rekey design. |
| `ephemeral_session` is an exposed bypass. | **Not a product path.** | Test-only helper behind `#[doc(hidden)]`, used by contract tests; not routed. |
| Examples reference undefined variables, so doctests fail. | **Not doctests.** | The crate has no doctest harness; examples are illustrative by policy (`docs/coding-style.md`). |
| Direct `get_*` reads in async handlers violate D5. | **Allowed.** | D5 permits bounded point reads; the policy test encodes the distinction. |
| `amount_minor` defaulting to 0 corrupts stored lines. | **Legacy contract.** | Manual edit payloads may omit it and the server reprices; the default is documented on the field. |
| `OrgProfile` email fields lack the customer validator. | **Not filed.** | Admin-controlled values, and outbound headers reject control characters; a stricter format check is hardening, not a defect. |
| Rate-limit key eviction is fail-open. | **Documented trade-off.** | The eviction policy is deliberate; replacing it needs a capacity design, not a drive-by fix. |
| Store writes lack fsync. | **Folded into #566.** | One durability helper is the fix; it is not a separate defect. |

## 3. Backend decisions

The review produced five normative backend rules, now in the decision register:

- **D35 — shared, durable state writes.** One atomic-write helper (write, fsync,
  rename, fsync parent) and no `unwrap_or_default` for persisted state; a
  failure is visible. Migrate #566.
- **D36 — one reminder-job toolkit.** State, dedupe, audit and link parsing live
  in one place; the three jobs are configurations of it. Migrate #567.
- **D37 — the sync ledger is part of the push.** A successful provider call must
  not leave a stale `Failed` record; `record_sync` failures stop or back off the
  batch. Migrate #565.
- **D38 — CPU-bound work stays off async workers.** Parsing, decompression and
  PDF rendering run on the blocking pool, like store writes (extends D5).
  Migrate #563.
- **D39 — size caps apply on every read path.** A capped helper is not a cap if
  another path calls `fs::read` directly. Migrate #564.

## 4. Frontend review

### What already holds

The static pass confirmed the GUI's core defences, and they are now the
standard rather than an accident:

- No `innerHTML`/`outerHTML`/`insertAdjacentHTML`, `eval`, `new Function`,
  `document.write`, `window.confirm/prompt/alert`, `localStorage` or inline
  `on*=` handlers in first-party `web/js` and `index.html`.
- Every `/api` call goes through `api`; the only raw `fetch` is the cosmetic,
  failure-tolerant `/healthz` build stamp.
- `createSeqGuard`, `singleFlight`, `panelRefresh`, `showFormError`, `announce`,
  the shared native dialog and the `$`/`el` DOM helpers already exist and are
  used across views.
- `textContent` is the data path; the shared helpers insert it.

The audit's findings are therefore mostly consistency gaps, not missing
defences. The standard makes the existing good pattern mandatory.

The frontend pass used the same model and verification, with a hard constraint:
**no visual, layout, copy or interaction change**. Findings must be
behaviour-preserving. Its normative output is
[frontend-standards](../frontend-standards.md) (D34); individual findings are
listed in the table below once verified.

| Severity | Finding | Issue | Verdict |
| --- | --- | --- | --- |
| P1 | Overlapping "Email invoice" opens can leave invoice B selected while A's recipient checkboxes are painted; confirming emails B's invoice to A's customer. | #576 | Valid; customer-data disclosure. |
| P2 | A second dialog overwrites the shared dialog's pending resolver, so the first `await` never settles. | #573 | Valid. |
| P2 | The timesheet lock index caches an empty set when `/submissions` fails, so submitted/approved rows render as editable (the server still refuses with 409). | #574 | Valid. |
| P3 | The week strip has no render guard and can paint the previous week after fast navigation. | #575 | Valid. |
| P3 | The invoice timeline accepts a superseded response after a close/reopen of the same invoice. | #577 | Valid; the suggested fix was corrected to avoid the PDF/timeline token invalidating each other. |
| P3 | `aria-labelledby="recurring-title"` points at an id the heading does not have. | #578 | Valid; the only dangling ARIA reference found. |
| P3 | Mechanical helper drift: unencoded path segments, hand-built queries, missing `singleFlight` on auth/reminders, hand-rolled/ill-placed render guards, shadowed helpers, duplicated option/reset builders, pointless `async`, unvalidated chart buckets. | #579 | Valid; grouped migration, each bullet verified. |
| P3 | Remaining loaders hide failures: `refreshCategories`, hierarchy filter handlers, `previewReceipt` decode/dialog, FX error masking, wizard validation. | #580 | Valid. |
| P2 | `startApp`'s `Promise.all` lets one rethrowing `panelRefresh` abort boot before the `data-booted="ready"` sentinel. | #581 | Valid. |
| P3 | The week grid has a `thead` but no `<caption>`; every sibling data table has one. | #582 | Valid. |
| P3 | The three import tabpanels omit `tabindex="0"`, unlike every other tabpanel. | #583 | Valid. |

**Rejected frontend findings.**

| Claim | Verdict | Evidence |
| --- | --- | --- |
| `refreshTimesheetView` swallows a failed loader with no banner. | **Invalid.** | All three loaders call `panelRefresh` (`timesheet.js:117`, `:540`; `calendar.js:32`), which renders the stale-data banner; the `.catch` only prevents an unhandled rejection. |
| `openEntryForm` awaits `refreshProjectPicker` with no error handling. | **Invalid.** | `refreshProjectPicker` catches, fills a retry placeholder and announces (`state.js:90-97`). |
| `jumpToEntry` interpolates `entryId` into a selector and rejects unhandled. | **Invalid/overstated.** | The function has no caller in `web/` or `gui-test/`; the id is a server UUID, not request text. It is dead code, not a reachable path. |
| A legacy record with no `active` opens unticked and is saved inactive. | **Invalid.** | The API always serialises `active` as a bool; the project legacy reader defaults it to true (`ProjectDoc`), and the GUI only edits API responses. The `!== false` style is consistency, not a data-corruption fix. |
| `e.imported?.origin.invoiced` throws because `origin` may be absent. | **Invalid.** | `ImportedTime.origin` is a required, non-optional domain field; a record missing it does not load. |
| `renderPdfDocument` leaks a clobbered pdf.js worker path. | **Invalid.** | `workerSrc` is set to one constant local path on every call; there is no per-host variation to clobber. |
| `invoiceBalance` is a redundant pass-through alias. | **Deliberate.** | The comment names it as the alias the preview path uses; removing it is a naming change, not a defect. |
| `document.getElementById` instead of `$` in one billing lookup. | **Not filed.** | Style-only; the standard now says use `$`, and #579 covers the migration. |
| `markInvoiceSent` compares timeline lengths without a render token. | **Valid but not filed.** | Worst case is a wrong "already marked as sent" announcement; no data effect. Fold into the timeline guard work when #577 lands. |
| `saveUser`/`saveUserPassword` `finally` re-enables the button after a newer dialog generation. | **Invalid.** | `userSaving`/`passwordSaving` block a second request until the old one finishes; when `finally` runs there is no request in flight, so enabling the new dialog's button cannot duplicate a save. The generation guard already protects close/error handling. |
| `refreshSettings`' `Promise.all` has no catch and can reject. | **Invalid.** | Every listed loader catches its own failure (`refreshUsers`, `refreshConfig`, `refreshEmailSettings`, `refreshBackup`, etc.); the array does not reject on an API error. |
| `textContent = ''` and `replaceChildren()` are used inconsistently. | **Not a defect.** | Both are the approved clearing idioms in the standard; consistency is not worth touching working renderers. |
| Calendar/invoice handlers in `boot.js` swallow failures with `.catch(() => {})`. | **Invalid.** | The callees are `panelRefresh` views; they render the stale-data banner before rethrowing. The empty catch only prevents an unhandled rejection. |
| `theme.js` attaches its listeners only on `DOMContentLoaded`, so they never run. | **Invalid.** | `theme.js` is a classic script in `index.html`'s head; it executes during parsing, before `DOMContentLoaded`. |
| Every dialog duplicates its own Escape/cancel wiring. | **Valid, low; in #579.** | The duplication is real, but the dialogs intentionally differ on close semantics; a shared helper must keep callbacks. |
| `aria-controls="panel-submissions"` is dangling and the Approvals tab can return with one attribute. | **Invalid dangling reference.** | `#panel-submissions` exists at `index.html:1325`; the model saw only the first HTML third. The comment about one attribute is stale (three attributes are hidden), but the ARIA target is real. |
| `#week-table` has no `<thead>` or caption. | **Half valid.** | `refreshWeekBody` builds the `<thead>` (`timesheet.js:631`); only the caption is missing (#582). |
| The six static `p-form-validation is-error` wrappers split error state. | **Not a defect.** | `showFormError` toggles the inner message's `hidden`; `is-error` is static styling, not a second state that needs syncing. |
| Mobile quick-nav buttons need `role="tab"`/`aria-selected`. | **Not filed.** | They are a quick-navigation `<nav>`, not the tablist; `aria-controls` on a button is valid. Changing the role would require a tablist/panel restructure and is design work. |
| `#csv-link` ships `href="#"` while hidden. | **Not filed.** | The link stays hidden until the report renderer assigns a blob URL; the placeholder is unreachable in the normal flow. |
| A receipt named `.svg`/`.html` can execute script in the preview (stored XSS). | **Invalid.** | `receiptMime` is an allow-list: SVG becomes `image/svg+xml` in an `<img>` (scripts disabled in image context); non-images map to `application/pdf` or `application/octet-stream` in the iframe, never `text/html`. A `sandbox` on the PDF iframe is defence-in-depth, not a fix for a reachable XSS. |
| `#import-error` is a lone `<p>` so imports hand-roll show/hide. | **Invalid.** | `imports.js:38-47` already calls `showFormError`/`clearFormError` on it; the wrapper class is not required. |
| The two category dialogs duplicate the same form. | **Valid, low; in #579.** | Drive both from one parameterised routine; no output change. |
| Several polite live regions make announcements order-dependent. | **Not a defect.** | `#ed-error` is `role="alert"`; the polite statuses serve different actions and do not overlap in normal use. `role="status"` + `aria-live="polite"` is redundant but valid. |
| The template-preview iframe has no `sandbox` and can render user-controlled HTML (XSS). | **Invalid.** | It loads the **PDF blob** from `POST /admin/invoice-template/preview` (`settings.js:1137`), not server HTML; the payload is an admin-authored template rendered by the server. A PDF viewer is not app-origin script execution. A `sandbox` is defence-in-depth at most and can break the viewer. |
| The reminders submit button has no id. | **Valid, low; in #579.** | Add `id="reminders-save"`; the handler currently has no stable control to pass to `singleFlight`. |
| Duplicate `#182` comments and the reminders dialog's indentation. | **Style-only, not filed.** | No behaviour or contract effect; a later formatting pass can clean them without a ticket. |

## 5. What this review does not claim

- It does not prove the absence of bugs; it records what was examined and what
  was rejected.
- The model pass is a draft generator. Every filed finding was checked against
  the tree; the rejected table is as important as the accepted one.
- The GUI review is a code-standardisation review, not a visual audit. A finding
  that requires a layout or design change is out of scope and stays in the
  design backlog.
