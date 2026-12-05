# Working with a model on TatuTime

This page is for a human directing a model (Qwen, DeepSeek, or any other) and for
the model itself. It turns the decisions in
[design-decisions](design-decisions.md) into an operating protocol: what to read,
what never to infer, and how to prove a change is correct.

The repository assumes every change lands in front of a live production instance
with real timesheet data. A plausible-sounding change that is wrong is worse than
no change.

## Read order

1. [`AGENTS.md`](../AGENTS.md) — repository rules, commands, release discipline.
2. [`design-decisions.md`](design-decisions.md) — the decision register (D1–D39).
3. The detail page for the area you will touch:
   [security](security.md), [storage](storage-and-retention.md),
   [API](api.md), [invoicing](invoicing-and-expenses.md), and
   [frontend-standards](frontend-standards.md) for anything under `web/` or
   `gui-test/`.
4. [`store-access.md`](store-access.md) if the change touches the store.
5. [`testing.md`](testing.md) before running the gates.

Do not start from the code alone. The rules that matter are often outside the
file that looks wrong.

## Non-negotiables

- **Nothing breaks.** No route, method, status code, request/response shape,
  client-visible header or stored byte moves without a dedicated pull request
  that names the break (D29).
- **The API is the only writer.** The GUI never reads storage (D1).
- **Exact integers.** Money in minor units, time in hundredths, no floats in
  persisted values (D7).
- **Issued invoices are permanent.** Never rewrite one; add a revision (D9).
- **Centralised authorization.** Put the route in the right router tier; do not
  add a second role check to a handler unless it is mutation defence-in-depth
  (D17).
- **Validate before writing.** No partial persistence (D13).
- **One error shape.** No paths, stack traces or secrets in a response (D11).
- **Store writes and unbounded listings never run on a Tokio worker** (D5);
  CPU-bound parsing, decompression and PDF rendering do not either (D38).
- **The GUI is standardised, never redesigned** in a code change: follow
  [frontend-standards](frontend-standards.md), and keep the same markup, classes,
  copy and layout (D34).
- **Persisted state and sync records are part of the operation** (D35, D37):
  no fire-and-forget writes, no `unwrap_or_default` for state that changes
  behaviour, and a size cap on every read path (D39).
- **Bump the version** in `Cargo.toml`, `Cargo.lock` and `openapi.json` (D31).
- **Run the gates and paste the output.** Do not claim a test passed without
  running it.

## Verification protocol

Before reporting a finding or finishing a change, check the thing you are about
to claim:

| Claim | How to verify |
| --- | --- |
| "This route has no auth" | Read `src/router.rs`: which router is the route in, and which `route_layer` wraps it (`require_auth`, `require_admin`)? |
| "This error is ignored" | Trace the expression. `blocking(...).await?` unwraps only the wrapper; a provider error may be captured in the returned `Result` and recorded. |
| "This is injectable" | Find the validator/sanitizer and its tests. Attachment names, email headers and ZIP paths already have one — quote the function. |
| "This identifier is trusted" | Follow it to the store or the domain check; is it scoped to the session user (`visible_to`, ownership)? |
| "Line N is wrong" | Quote the enclosing function name and the exact line from the current tree. Line numbers drift; never invent one. |
| "The severity is critical" | State the reachable path, the attacker, and the impact. A client-side validation gap that the server rejects is not critical. |
| "This GUI change is standardisation" | Prove the UI is unchanged: same markup/classes/copy/focus order, shared helpers used, and the jsdom + real-browser gates pass (D34). A pixel or layout change is a design PR. |
| "The tests pass" | Run `cargo test --locked --all-targets` and paste the summary; for the GUI, also paste the jsdom/contrast/browser results. |
| "This is a bug" | Check whether the behaviour is a documented trade-off (e.g. rate-limit eviction is deliberately fail-open). |

When a claim fails verification, say so. Withdrawing a wrong finding is a
success, not a failure.

## Common failure modes

These are the errors models actually made on this repository; check for them:

1. **Inferring authorization from a handler.** The `/audit` handler has no
   check because it lives under `require_admin`. Read the router first.
2. **Mislabelling `?`.** `?` on a `spawn_blocking` wrapper is not `?` on the
   provider result inside it. A captured `Result` that is recorded is not
   "silently ignored".
3. **Claiming a sanitizer is missing** without opening it. Email attachment
   names reject control characters; ZIP extraction uses `enclosed_name` and
   `sanitize`; import rollback tolerates `NotFound`.
4. **Inventing line numbers** or reading a file without its callers. Use
   `grep -n` and quote the function.
5. **Overstating severity.** A UI race or a client-side `NaN` is not a security
   incident; the server validates and the request is rejected.
6. **Treating a documented trade-off as a defect.** Some choices (rate-limit
   eviction, timeline trimming, no backup retention) are deliberate; the doc or
   comment says why.
7. **Ignoring deployment constraints.** The app runs on a live data directory;
   no migration, no reinterpretation of existing bytes, no "a later PR will fix
   it".
8. **Unbounded scope.** A review that touches 60 files and a refactor in the same
   change cannot be reviewed. One concern per pull request.

## Reviewing code with a model

- Chunk by risk, not alphabetically: auth, sessions, vault, backups, imports,
  email, then the rest.
- Include the file **and its router/caller context**. A handler is not
  self-contained.
- Ask for `path:line`, a trigger, an impact and a fix per finding, and cap the
  count so the model chooses the important ones.
- **Verify every CRITICAL and HIGH** against the code before filing an issue.
  Expect false positives; a review that files ten unverified issues costs more
  than it saves.
- Record the verdict on each finding (valid / overstated / invalid) so the next
  review does not repeat it.

## Implementing a change with a model

1. Branch from `main`; never commit to `main`.
2. Read the decision IDs that apply and the detail page for the area; for `web/`
   or `gui-test/`, read [frontend-standards](frontend-standards.md).
3. Make the smallest change that satisfies the feature; no drive-by refactors.
4. Add or update contract tests for valid and invalid shapes; add a policy test
   if the change introduces an invariant.
5. Update `openapi.json`, `docs/`, and the version together.
6. Run the gates. Fix warnings rather than allow them.
7. Open a pull request. A human merges.

## Model capability, honestly

Local and quantized models (for example a 35B-A3B model served through Strata on
a 16 GB card) are useful for first-pass review, narrow edits and bulk mechanical
work, but they make more cross-file reasoning errors than a larger frontier
model. They are more likely to miss router-level wiring, misread control flow and
invent precise-looking details. Treat their output as a draft that must be
verified, and give them the smallest task that still has a testable outcome.

The documents in this repository exist to reduce that gap: a model that reads
`design-decisions.md` and `store-access.md` starts from the rules instead of
rediscovering them from the code.

## Definition of done

- The behaviour is covered by a test, including its refusal paths.
- The contract and the docs are updated in the same change.
- The version is bumped.
- The gates are green, with the output pasted.
- The pull request states any deployment assumption; there should be none.
- No finding or claim is left unverified.
