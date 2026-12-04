# Testing

TatuTime has four layers of checks: Rust unit and contract tests, an offline
GUI suite in jsdom, a real-browser smoke gate, and the CI jobs around them.
Run the fast Rust gates on every change and the GUI gates before touching
`web/`.

## Rust tests

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

- **Unit tests** live beside the code in `src/` and cover domain rules, money
  and hours arithmetic, locking, vault and session behaviour, parsing and
  storage helpers.
- **Contract tests** live in [`tests/contract/`](../tests/contract/main.rs).
  They drive the real router in-process against a temporary data directory and
  diff the route surface and payloads against
  [`openapi.json`](../openapi.json). The suite covers valid and invalid shapes,
  rejection before persistence, the documented error shape, RBAC, lock
  refusals, invoice lifecycle, vault and configuration endpoints, email, SSO,
  accounting and scheduler behaviour.
- **Policy tests** assert invariants the type system does not. The main one is
  [`tests/store_blocking_policy.rs`](../tests/store_blocking_policy.rs): it
  scans `src/api` for direct store writes or unbounded listings inside `async fn`
  bodies and fails, so the pattern documented in
  [Store access in async handlers](store-access.md) cannot regress. It carries a
  self-check and an explicit `// store-blocking: allowed — reason` escape hatch.
- `cargo test --all-targets` runs both groups. CI uses
  `cargo test --locked --all-targets`, so the committed `Cargo.lock` must be the
  resolver's own output.

## GUI suite (jsdom and live server)

The jsdom harness lives in [`gui-test/`](../gui-test/README.md) and loads
`web/index.html`, concatenating the ES modules in `web/js/` (see
[`gui-test/load-app.mjs`](../gui-test/load-app.mjs)); `web/app.js` is the browser
entry point. The live smoke flow drives a running server.

```sh
cargo build --release
TATU_DATA_DIR=$(mktemp -d) TATU_PORT=8099 ./target/release/tatu-time &
cd gui-test
npm ci
node contrast.mjs
npm run test:jsdom
node gui.mjs
```

- `node contrast.mjs` checks light/dark contrast tokens.
- `npm run test:jsdom` runs every `*.test.mjs` file offline: routing, forms,
  dialogs, accessibility, pagination, settings, theme, component contracts and
  condition waits.
- `node gui.mjs` (also `npm test`) is the live smoke flow against
  `http://localhost:8099`.
- `npm run build:ubuntu` regenerates the vendored Vanilla assets; it is not
  needed for a normal test run.

Assertions wait for conditions, never for a fixed duration.
[`gui-test/README.md`](../gui-test/README.md) explains the harness, the
condition-wait helpers and the deliberate coverage gaps of jsdom.

## Real-browser gate

The jsdom suite cannot see the CSS cascade, module URL resolution or console
errors. [`gui-test/browser-smoke.py`](../gui-test/browser-smoke.py) closes that
gap with a real Firefox driven through Marionette; it uses only the Python
standard library.

```sh
cargo build --locked --release
python3 gui-test/browser-smoke.py
python3 gui-test/browser-smoke.py --dev-web-dir
```

It boots the release binary on a free port with a fresh temporary data
directory, signs in as a throwaway admin and walks every GUI route. It asserts
that the page loads, that no console message appears, that every module resolves
with a JavaScript MIME type, that closed dialogs are not laid out, that both
themes render and that every view has a layout box. `--dev-web-dir` additionally
proves the `TATU_WEB_DIR` live-reload path. Firefox must be on `PATH`; set
`TATU_FIREFOX` to point at a specific binary. Exit codes: `0` pass, `1`
assertion failure, `2` the gate could not run.

## Performance

There is no separate benchmark crate or timing test in this repository. The
performance-sensitive paths are bounded by design and covered structurally:

- date-range queries are capped at 400 days;
- list endpoints use keyset pagination with a bounded page size;
- per-collection writes are capped by `max_docs`;
- reads use side indexes instead of re-scanning every document;
- the lock providers answer from one memoised snapshot.

Any new performance test follows the shared rules in
[`AgentRules/test/performance.md`](../AgentRules/test/performance.md): one
measured characteristic, a threshold set before the run, a stable environment and
a recorded baseline.

## CI gates

The workflow is [`.forgejo/workflows/ci.yml`](../.forgejo/workflows/ci.yml). It
uses no external actions: checkout is plain `git`, and the toolchains come from
the pinned job images.

| Job | What it checks |
| --- | --- |
| `test` | Asserts the image's `rustc` matches `rust-toolchain.toml`, then `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --locked --all-targets` |
| `deps` | `cargo deny check advisories licenses sources bans` |
| `gui-test` | Builds the release binary, runs the real-browser gate twice (embedded and `--dev-web-dir`), then the jsdom/contrast/live suites |
| `secrets` | Runs gitleaks over the full git history and lints the workflow files with actionlint |
| `image` | Builds the container, scans it with Trivy (CRITICAL/HIGH, fixed findings only, honouring `.trivyignore`) and publishes it on pushes to `main`. This replaces the standalone `container-scan.yml`; branch protection requires `CI / image (push)` — see [the merge gate](#the-merge-gate) |

### The merge gate

Workflows run **on push only** (#505): a `pull_request` run is scheduled from the
PR's head ref, so the pull request decides whether the in-file guards exist, and
every job can reach the self-hosted runner's Docker socket. Fork pull requests
therefore get no checks at all, and branch protection on `main` requires the
`(push)` contexts — a `(pull_request)` context can never be satisfied.

Forgejo can report branch protection but 17.0.2 has no endpoint that writes it, so
the required list lives in
[`.forgejo/required-checks.txt`](../.forgejo/required-checks.txt). The `policy`
job in [`.forgejo/workflows/policy.yml`](../.forgejo/workflows/policy.yml) fails
when a listed context has no workflow job behind it (renamed job, renamed
workflow, deleted job) and when any workflow regains a `pull_request:` trigger
(#518). Renaming a job or a workflow means editing that file **and**
Settings → Branches → `main`; doing only the first leaves every check green and
every merge refused with `Not all required status checks successful`.

The shared testing rules are references, not duplicated here:
[`AgentRules/test/unit.md`](../AgentRules/test/unit.md),
[`AgentRules/test/contract.md`](../AgentRules/test/contract.md),
[`AgentRules/test/ui.md`](../AgentRules/test/ui.md) and
[`AgentRules/test/performance.md`](../AgentRules/test/performance.md).

---

Last verified against TatuTime 0.1.41.
