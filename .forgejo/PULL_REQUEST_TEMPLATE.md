## What changes

<!-- What the change does, in terms a reader of `main` will notice. Replace this. -->

## Why

<!-- The reason a diff cannot show: the issue it answers, the invariant it protects,
the precedent it follows. Name the issues, e.g. (#505). Replace this. -->

## Issues

Forgejo only auto-closes an issue when the keyword precedes **each** number —
`Closes #505, #506` closes #505 alone. Repeat the keyword, one line per issue
(#517). Write each line as ordinary text: a keyword inside a code fence or a
backtick span is never parsed, so the pull request merges having named nothing
and the issue stays open (#530). Delete the placeholder line below if this PR
closes no issue.

Closes #NNN

## Verification

- [ ] `cargo test --all-targets` — domain units and the HTTP contract suite
- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `npm run test:jsdom` in `gui-test/` — when anything GUI-facing changes
- [ ] Behaviour changes ship contract tests in `tests/contract/`, invalid shapes included

## Release

- [ ] `Cargo.toml` (and `Cargo.lock`) version bumped: the crate version **is** the
      release version, and `release.yml` tags the commit that lands in `main` as
      `v<version>`. A merge without a bump is released as `v<version>+<sha>`.
- [ ] `openapi.json` → `info.version` bumped to the same number. The spec is served
      from the checked-in file, so it documents whichever build it was committed
      with; `contract_info_version_matches_the_crate` fails the suite when the two
      drift (#523). Bump all three files in one commit.

## Do not forget

- [ ] **Nothing breaks** — this is a production application running on live
      data: no route, HTTP method, status code, request or response shape,
      client-visible header or stored byte moves. A change that has to break
      something is its own pull request, and its body names the break and the
      clients affected.
- [ ] `docs/` updated when user-visible behaviour, routes or the merge gate change.
- [ ] [Design decisions](docs/design-decisions.md) reviewed; a new invariant
      has a policy test and a line in that register.
- [ ] A renamed **workflow or job** means editing `.forgejo/required-checks.txt` **and**
      Settings → Branches → `main` → Require status checks; only the first leaves every
      check green and every merge refused with "Not all required status checks successful"
      (#518).

---

Commits follow `type(scope): summary` with a prose body that records the decision. The
workflows are push-only (#505), so the checks you see come from the push of this branch,
and `main` gates the merge on the `(push)` contexts. A branch is opened by an agent and
merged by a person: post the findings, leave the pull request open for review.
