# Frontend code standard

**Status: normative.** This page is the code standard for the TatuTime GUI:
`web/js/*.js`, `web/app.js`, `web/index.html` and the `gui-test/` harness. It
extends [D27 and D28](design-decisions.md) and is the frontend counterpart to
[coding-style](coding-style.md) (Rust).

The goal is **one obvious way to do each thing**, in modern JavaScript, without
changing what the user sees. A pull request that follows this page is a
behaviour-preserving refactor, not a redesign.

## Non-goals (read this first)

- **No visual, layout, copy or interaction change** in a standardisation pull
  request. Same markup, classes, spacing, colours, wording and focus order.
- **No new framework, bundler or runtime dependency.** `web/` stays vanilla ES
  modules embedded by rust-embed, with no build step (D27).
- **No CSS redesign.** Design work belongs to
  [ubuntu-design](ubuntu-design.md) and [responsive-layout-plan](responsive-layout-plan.md),
  not to a code-standardisation PR.
- **No drive-by refactor.** One concern per pull request.

If a "standardisation" change would alter a pixel, a label or a click target, it
is a design change. Stop and split it. A **bug fix** may change behaviour (for
example, stop a misdirected email or show a stale-data banner), but it still
must not redesign the UI; put the fix in its own PR with a regression test.

## 1. Modules and load order

- One concern per ES module. `api`, `dom`, `state`, `seq`, `route` are the core;
  views own one area each.
- `dom.js` is the **leaf**: it imports nothing. Importing a view into `dom.js`
  creates a cycle, makes `dom.js` evaluate last and breaks `$` at top-level
  wiring. Never do it.
- `web/app.js` is the browser entry point. A view must be reachable from it
  (directly or through an imported module) or the browser never evaluates it,
  even if the jsdom harness lists it.
- Use explicit relative paths with the `.js` extension. No globals and no
  `window.foo` for cross-module state; shared state goes in `state.js`.
- Keep imports at the top of the file, before statements that use them.
- When adding a module, update `web/app.js` **and**
  `gui-test/load-app.mjs`'s `MODULES`, in browser evaluation order. The harness
  concatenates modules; it is not a bundler.

## 2. Building the DOM

- `$('id')` for an element by id; `el(tag, opts, children)` for construction.
  Do not hand-roll `document.createElement` chains.
- **Data enters through `textContent`.** `innerHTML`, `outerHTML`,
  `insertAdjacentHTML` and `document.write` are forbidden for values. Static
  shell markup belongs in `index.html`.
- Clear with `replaceChildren()` or `textContent = ''`; batch many nodes with a
  `DocumentFragment` before appending.
- `el` options are the shared contract: `cls`, `text`, `type`, `value`, `style`
  (server-independent numbers only), `attrs`, `data`, `on`. Children accept one
  node or an array.
- Buttons state their intent: `data-positive="1"` for the primary action and
  `data-icon="…"` for a glyph. `decorateUbuntuButton` adds the Vanilla classes;
  do not hand-add `p-button--positive` to a new button.
- State the shape with the canonical class layer (#633), not a new
  context-locked descendant rule: `.btn-block` (full-width page action),
  `.btn-icon` (the compact 44px icon button `iconActionsCell` applies),
  `.btn-secondary` (the one cancel/close skin dialog dismiss buttons wear) and
  `.btn-danger` (the outlined destructive). `decorateUbuntuButton` keeps the
  neutral `p-button` class off `.btn-danger` exactly as it does for
  `link`/`danger`.
- Reuse the row/table helpers: `rowAction`, `iconActionsCell`, `statusChip`,
  `fillSelect`. They exist because the same markup was copied five ways.
- Ids are a test contract. Renaming one requires updating the jsdom and
  browser tests in the same change. Add a stable id rather than selecting by
  text.
- No inline `onclick`/`onchange`/`oninput` in `index.html`; wire in the module.

## 3. Talking to the API

- Use `api` from `api.js`: `get`, `post`, `put`, `del`, `getBlob`,
  `requestBlob`, `upload`, `fetchAll`.
- **Never call `fetch('/api/…')` directly.** `api` centralises the session
  cookie, the `X-CSRF-Protection: 1` header required on mutations (D19), JSON
  encoding, the 204/304 cases and the one error shape (D11).
- The only raw `fetch` is the cosmetic `/healthz` build-stamp probe in
  `boot.js`. It is outside `/api`, tolerates failure and is deliberately not a
  data path; do not copy it for API calls.
- Keep `err.status` and `err.payload`; show `err.message` and let
  `showFormError` render `err.payload.error.fields`. Do not stringify the error
  or invent a second shape.
- Build query strings with `URLSearchParams` and path segments with
  `encodeURIComponent`; encode **every** dynamic segment, including ids the
  server mints as UUIDs. The uniformity is the point: one call site cannot
  become the exception that lets a `/` or `?` through.
- Do not shadow a shared helper name (`el`, `$`, `api`, `state`, `announce`)
  with a parameter or local. The shadow is legal JavaScript and a future edit
  trap.
- Binary responses use `getBlob` (download), `requestBlob` (preview with ETag /
  304) or `upload` (raw CSV/ZIP body). Do not base64 a file into JSON.
- Lists use `fetchAll` with its page cap; never write an unbounded loop.

## 4. State and async rendering

- Shared reference data and filters live in `state.js`; read them through the
  helpers (`customerName`, `fillCustomerSelect`, `fillProjectSelect`,
  `fillTaskSelect`) instead of caching another copy.
- **Last-call-wins** for any async render that can race: `createSeqGuard()` from
  `seq.js`. Do not hand-roll a sequence counter.
- When one selection loads several regions (for example the invoice PDF and its
  timeline), one render token is bumped once for the selection, or each region
  has its own token. Reusing a region's token in another region makes one
  region invalidate the other; an id-only guard cannot tell a close/reopen of
  the same record from a new render.
- Dependent pickers keep their existing per-select sequence
  (`fillProjectSelect` / `fillTaskSelect`); a slower old response must never
  overwrite a newer one.
- Double submits go through `singleFlight(button, run)`. It sets
  `disabled`/`aria-busy`, ignores a second run and restores the control in
  `finally`; do not disable buttons by hand. This includes the login,
  bootstrap and setup forms, not only create dialogs.
- View loads go through `panelRefresh(panelId, label, run)`. It keeps the last
  known good rows, shows one retry banner on failure and clears it on success.
  Rethrow so the caller can announce.
- No module-level mutable state that survives logout or a route change without
  a reset. Clear caches in the boot/logout path.
- On failure, say the data is stale; never blank a panel or present old data as
  current.

## 5. Errors, feedback and dialogs

- One error element per form (`<p id="…-error" hidden>`); call
  `showFormError(errorEl, err)` on failure and `clearFormError(errorEl)` when the
  form opens or resets. The helper sets text, `aria-invalid`,
  `aria-describedby` and the `data-error-code` hook.
- Global status/errors go through `announce(msg)`, which writes the
  `#live-region` (`aria-live`). Do not add a second live region.
- Confirm, prompt and alert use `askConfirm`, `askPrompt`, `askAlert` or
  `showDialog`. **Never** use `window.confirm`, `window.prompt` or
  `window.alert`.
- Dialogs are the shared native `<dialog>` (`#app-dialog`); focus return is
  installed by `initDialogFocusReturn()`. Keep Escape/Enter behaviour central.
- A dialog dismiss button is `Cancel` when it abandons a form/editor, `Close`
  when it merely dismisses a read-only dialog, and `Back` only for in-flow step
  navigation (never as a dismiss).
- **There is one dialog, so never open a second request while one is pending.**
  `showDialog` stores the resolver on the element; a silent overwrite leaves the
  first `await` hanging forever. Settle or queue the previous request; callers
  await their own dialog.
- Do not expose server internals: the 5xx path names the contract code and
  status, never a path or raw OS error (D11).
- A decode/parse failure on stored data (base64 receipt, JSON blob, object URL)
  is caught and reported through the same error path; it is never thrown from a
  click handler or left to a half-open dialog.

## 6. Events and lifecycle

- Wire once, at module top level, after the DOM is parsed. `boot.js` owns the
  boot order; a view wires its own controls when its module evaluates.
- Use named handlers and `addEventListener`; no inline handlers and no
  re-assigned `onclick`.
- For rows rendered in a loop, prefer one delegated listener on the container.
  Otherwise the listener is created and removed with the row.
- A listener that outlives one render needs an `AbortController` signal or an
  explicit teardown. Do not add a fresh global listener on every render.
- Keyboard behaviour belongs to the component: Enter/Escape/arrows, roving
  `tabindex` (`nextTabIndex`), `aria-selected`. Do not stop propagation unless
  the component owns the key.
- Preserve focus across a re-render; return it to the opener on dialog close.

## 7. Accessibility (D28)

- Every control has a `<label for>` or an `aria-label`; every error is linked
  with `aria-describedby`.
- Every `aria-labelledby`, `aria-controls` and `aria-describedby` target id
  exists. A dangling reference is a bug, not a cosmetic detail.
- Data tables have a `<caption>` (it may be `sr-only`) and a header row with
  `scope`. A grid that builds its header in JS still owns its caption.
- Async work is announced and marked busy (`aria-busy`): `singleFlight` marks
  the control busy and `announce` speaks the status.
- Tabs use `role="tablist"`/`tab`/`tabpanel` with keyboard navigation.
- Modals are labelled, modal and focus-managed; the title is the accessible
  name.
- Status is never colour-only and contrast passes in both themes
  (`node contrast.mjs`).
- Icons are decorative (`aria-hidden`); icon-only buttons have a label
  (helpers add it). Keep a visible focus ring.
- Do not remove an accessibility affordance to make a test or a layout simpler.

## 8. Modern JavaScript, behaviour-preserving only

Adopt these where they do not change behaviour:

- `const`/`let`, never `var`; no implicit globals; `===`/`!==`. The one
  deliberate exception is `== null`, which means "null or undefined"; keep it
  where that is the intent and do not generalise it to other values.
- Optional chaining `?.` and nullish coalescing `??` for nullable API data.
  Use `??`, not `||`, when `0`, `''` or `false` are valid values.
- `Object.hasOwn`, `Array.prototype.at`, `replaceChildren`, `structuredClone`
  (where the runtime has it), `queueMicrotask`, `AbortController`,
  `URLSearchParams`, `Intl` for display.
- `for...of` when the index is unused; spread/`Array.from` for NodeLists.
- Early returns and small pure helpers over deep nesting.
- No `eval`, `new Function` or `document.write`.
- No polyfill/build step: target the current browser gate (Firefox) and jsdom.

Modernisation must not change evaluation order, event timing or the rendered
result. If it does, it is not a standardisation change.

## 9. HTML and CSS

- `index.html` is the shell: landmarks, static dialogs, templates and the
  pinned ids. It carries no server data.
- Keep ids and classes that CSS and the tests use. A rename is a contract
  change: update the stylesheet, the jsdom tests and the browser gate together.
- Use Vanilla Framework classes and the app tokens. Inline `style` is reserved
  for computed, server-independent geometry (the invoice chart), as today.
- CSS changes are design changes and are out of scope here. Both themes
  (`data-theme`) and the contrast tokens must keep passing.

## 10. Tests and gates

- Put jsdom coverage in `gui-test/*.test.mjs`. Wait for conditions with the
  harness helpers; never sleep for a fixed duration.
- Update `gui-test/load-app.mjs` `MODULES` when a module is added or its
  evaluation order changes.
- **Pinned counts are contracts.** Adding a form control or a route requires
  updating `gui-test/forms.test.mjs` and `gui-test/browser-smoke.py` in the same
  change. Do not loosen a count to make a test pass.
- Run the GUI gates before claiming success:
  `npm run test:jsdom`, `node contrast.mjs`, `node gui.mjs`, and
  `python3 gui-test/browser-smoke.py` (plus `--dev-web-dir` when touching the
  dev-web path).
- A markup/class change must update the browser gate and be explained as
  non-visual; if it is visible, it is a design PR.

## 11. Change discipline

- A standardisation PR is **behaviour-preserving**. Its body says what pattern
  it replaces, lists the files, and states that the UI is unchanged.
- One concern per PR; do not mix a refactor with a feature or a fix.
- The normative rules live here and in
  [design-decisions](design-decisions.md); the review record lives in
  `docs/reviews/`. Issues carry the `path:line` evidence.
- Update this page when a new shared helper becomes the standard, in the same
  change that introduces it (D32).
- Bump the version with the merge (D31).

## Review checklist

- [ ] No raw `/api` `fetch`, no `innerHTML`/`outerHTML` for data.
- [ ] `$`/`el`, `textContent`, and the shared row/select helpers reused.
- [ ] `createSeqGuard`, `singleFlight` and `panelRefresh` used where they apply.
- [ ] Errors go through `showFormError`/`announce`; no native dialogs.
- [ ] Listeners wired once; no leak on re-render; focus preserved.
- [ ] Labels, live region, `aria-busy`, keyboard and contrast preserved.
- [ ] Modern syntax adopted only where behaviour is identical.
- [ ] `load-app.mjs` order and pinned counts updated.
- [ ] **No visual, layout, copy or interaction change.**
