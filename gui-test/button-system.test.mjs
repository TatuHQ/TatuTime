// #633 button-system shape-layer guards.
//
// The canonical shape classes (`.btn-block`, `.btn-icon`, `.btn-secondary`,
// `.btn-danger`) are the site-wide button vocabulary: a view states the shape
// it needs instead of adding another context-locked descendant rule. This suite
// pins, statically and in jsdom, that:
//   * the four classes exist with the exact declarations the skins they replace
//     wore (`.btn-icon` is the renamed `.icon-action`, `.btn-secondary` the
//     `secondary` dialog skin, `.btn-danger` the outlined destructive the
//     invoice preview wore via `.ip-side-col button.danger`), and
//     `.btn-block` is applied to `#auth-submit` (its ID width rule retired),
//   * the retired names are gone (no `.icon-action` rule, no
//     `.ip-side-col button.danger` descendant rule, no `#auth-submit` rule),
//   * the dialog Cancel/Close/Back buttons that wore `secondary` now wear
//     `btn-secondary` (the neutral-`p-button` dismiss buttons are a separate
//     visual decision and stay untouched),
//   * `#mobile-primary` joined the shared create-"+" min-width rule while the
//     four desktop create buttons that render narrower than 11.5rem stay out
//     of it until the #633 visual PR (adding them is a visible width change),
//   * the decorator keeps the same class composition it had before the rename:
//     icon-action cells gain `btn-icon`, `btn-danger` keeps the neutral
//     `p-button` class off, `btn-secondary` still receives it (as `secondary`
//     always did).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { loadAppSource } from './load-app.mjs';

const html = readFileSync(new URL('../web/index.html', import.meta.url), 'utf8');
const css = readFileSync(new URL('../web/styles.css', import.meta.url), 'utf8');
const domJs = readFileSync(new URL('../web/js/dom.js', import.meta.url), 'utf8');
const invoicesJs = readFileSync(new URL('../web/js/invoices.js', import.meta.url), 'utf8');
const app = loadAppSource();

// The dialog footer Cancel/Close/Back buttons that wore the `secondary` skin
// before #633 and must wear `btn-secondary` now. The neutral-`p-button`
// dismiss buttons (entry-cancel, week-row-cancel, user-cancel, …) are the
// other half of the #633 item-3 split: unifying them is a visible border
// change (--field-rule -> --line) and ships with a design PR, not here.
const SECONDARY_DIALOG_DISMISS = [
    'iw-back', 'iw-close', 'ed-cancel', 'message-close', 'send-email-close',
    'expense-cancel', 'receipt-close', 'expense-category-cancel', 'dlg-cancel',
];

function classOf(id) {
    const at = html.indexOf(`id="${id}"`);
    assert.notEqual(at, -1, `#${id} exists in the shell`);
    const tagStart = html.lastIndexOf('<', at);
    const tagEnd = html.indexOf('>', at);
    const tag = html.slice(tagStart, tagEnd + 1);
    const cls = tag.match(/class="([^"]*)"/);
    return cls ? cls[1].split(/\s+/) : [];
}

test('the canonical shape layer exists with the skins it replaces (#633)', () => {
    // `.btn-icon`: the renamed `.icon-action` — the 44px box verbatim.
    assert.match(css, /button\.btn-icon\s*\{[^}]*width:\s*44px;[^}]*min-width:\s*44px;[^}]*min-height:\s*44px;/,
        'button.btn-icon keeps the 44px icon box');
    // `.btn-secondary`: the `secondary` skin declaration-for-declaration.
    assert.match(css, /button\.btn-secondary\s*\{[^}]*background:\s*var\(--surface\);[^}]*color:\s*var\(--fg\);[^}]*border-color:\s*var\(--line\);[^}]*\}/,
        'button.btn-secondary reproduces the secondary skin (surface + fg + line border)');
    assert.match(css, /button\.btn-secondary:hover\s*\{[^}]*background:\s*var\(--row-alt\);/,
        'button.btn-secondary hover stays the row-alt fill');
    // `.btn-danger`: the outlined destructive the invoice preview wore.
    assert.match(css, /button\.btn-danger\s*\{[^}]*background:\s*var\(--surface\);[^}]*border:\s*1\.5px solid var\(--danger\);[^}]*color:\s*var\(--danger\);[^}]*padding:\s*\.35rem \.5rem;[^}]*border-radius:\s*0;[^}]*font-weight:\s*400;[^}]*text-decoration:\s*none;/,
        'button.btn-danger keeps the outlined destructive skin');
    assert.match(css, /button\.btn-danger:hover\s*\{[^}]*background:\s*var\(--row-alt\);/,
        'button.btn-danger hover stays the row-alt fill');
    // `.btn-block`: the full-width page action, applied to the sign-in submit.
    assert.match(css, /(^|\n)\.btn-block\s*\{[^}]*width:\s*100%;/,
        '.btn-block is the full-width page action');
    assert.ok(classOf('auth-submit').includes('btn-block'),
        '.btn-block is applied: #auth-submit wears it');
});

test('the retired names are gone from the sheet and the modules (#633)', () => {
    // Check live rules, not prose: the sheet's comments may name the retired
    // selectors to document the rename, but no rule may target them.
    const liveCss = css.replace(/\/\*[\s\S]*?\*\//g, '');
    assert.ok(!/button\.icon-action/.test(liveCss) && !/\.icon-action\s*[>{]/.test(liveCss),
        'no .icon-action rule may remain — it is .btn-icon now');
    assert.ok(!/\.ip-side-col button\.danger/.test(liveCss),
        'the .ip-side-col button.danger descendant rule is retired; .btn-danger carries the skin');
    assert.ok(!/#auth-submit/.test(liveCss),
        'the #auth-submit width rule is retired; .btn-block on the element carries it');
    assert.ok(!/icon-action/.test(domJs), 'dom.js decorates icon cells with .btn-icon, not .icon-action');
    assert.match(domJs, /classList\.add\('btn-icon', 'p-tooltip--top-center'\)/,
        'the icon-cell decorator adds the canonical .btn-icon class');
    assert.match(invoicesJs, /rowAction\('btn-danger', 'Delete'/,
        'the invoice detail Delete action wears .btn-danger');
    assert.match(invoicesJs, /rowAction\('btn-danger', 'Write off'/,
        'the invoice detail Write off action wears .btn-danger');
});

test('the dialog Cancel/Close/Back buttons wear the canonical secondary skin (#633)', () => {
    for (const id of SECONDARY_DIALOG_DISMISS) {
        const cls = classOf(id);
        assert.ok(cls.includes('btn-secondary'), `#${id} wears btn-secondary (got ${cls.join(' ')})`);
        assert.ok(!cls.includes('secondary'), `#${id} no longer carries the legacy secondary class`);
    }
});

test('the create "+" sizing rule carries #mobile-primary and only the neutral-safe ids (#633)', () => {
    // The shared min-width: 11.5rem rule. #mobile-primary joins it neutrally
    // (the phone action bar already gives it full width). The four desktop
    // create buttons that render narrower than 11.5rem (#invoice-new,
    // #manual-new, #import-new, #category-new) stay out until the visual PR —
    // adding them is a visible width change, measured on main.
    const start = css.indexOf('#day-add,');
    assert.notEqual(start, -1, 'the shared create "+" rule still exists');
    const end = css.indexOf('min-width: 11.5rem', start);
    assert.notEqual(end, -1, 'the shared create "+" rule still declares min-width: 11.5rem');
    const block = css.slice(start, end);
    for (const id of ['day-add', 'customer-new', 'project-new', 'task-new', 'expense-new', 'user-new', 'mobile-primary']) {
        assert.ok(block.includes(`#${id}`), `#${id} is in the shared create "+" rule`);
    }
    for (const id of ['invoice-new', 'manual-new', 'import-new', 'category-new']) {
        assert.ok(!block.includes(`#${id}`),
            `#${id} must stay out of the rule until the #633 visual PR (it renders narrower than 11.5rem)`);
    }
    // The neutrality rationale for #mobile-primary joining: the rule's
    // display/align-items/justify-content restate the values `button[data-icon]`
    // already gives every icon-bearing button (one centred flex row), so the
    // phone action bar's icon/label layout cannot shift. If that rule ever
    // loses its centring, #mobile-primary's neutrality here needs re-measuring.
    assert.match(css, /button\[data-icon\]\s*\{[^}]*display:\s*inline-flex;[^}]*align-items:\s*center;[^}]*justify-content:\s*center;/,
        'button[data-icon] keeps the centred-flex-row values #mobile-primary relies on');
});

test('the decorator keeps the pre-rename class composition (#633)', () => {
    const dom = new JSDOM(html, { runScripts: 'outside-only', url: 'http://localhost/' });
    dom.window.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
    dom.window.HTMLDialogElement.prototype.close = function () { this.open = false; };
    dom.window.eval(`${app}\nwindow.bs = { el, decorateUbuntuButton, iconActionsCell };`);
    const { el, decorateUbuntuButton, iconActionsCell } = dom.window.bs;
    const document = dom.window.document;

    // Icon-action cells: the shared builder decorates with .btn-icon (+ tooltip).
    const cell = iconActionsCell([el('button', { type: 'button', text: 'Edit', data: { icon: 'edit' } })]);
    const iconButton = cell.querySelector('button');
    assert.ok(iconButton.classList.contains('btn-icon'), 'icon-cell buttons wear .btn-icon');
    assert.ok(iconButton.classList.contains('p-tooltip--top-center'), 'the tooltip class is unchanged');
    assert.ok(iconButton.getAttribute('aria-label') === 'Edit', 'the accessible name is unchanged');

    // `.btn-danger` keeps the neutral `p-button` class off (as `danger` did).
    const danger = el('button', { type: 'button', cls: 'btn-danger', text: 'Delete', data: { icon: 'delete' } });
    assert.ok(!danger.classList.contains('p-button'), 'btn-danger does not gain the neutral p-button class');
    assert.ok(!danger.classList.contains('p-button--positive'), 'btn-danger never becomes positive');

    // `.btn-secondary` still receives `p-button` — exactly as `secondary` always
    // did, so the rendered class composition (and the cascade winner) is unchanged.
    const secondary = el('button', { type: 'button', cls: 'btn-secondary', text: 'Cancel' });
    assert.ok(secondary.classList.contains('p-button'), 'btn-secondary keeps the p-button composition it always had');

    // The legacy text-link skins are untouched.
    const link = el('button', { type: 'button', cls: 'link danger', text: 'Remove' });
    assert.ok(!link.classList.contains('p-button'), 'link/danger buttons still skip the neutral skin');
    dom.window.close();
});

// #633 item 4: the Day/Week/Calendar `.day-nav` stepper buttons join the other
// period controls (`.invoice-period-nav button`, `.navigation-control`) at
// 2.75rem (44px) instead of the 40px outlier they used to declare.
test('the .day-nav stepper buttons are the canonical 44px box (#633 item 4)', () => {
    // #633 item 4: the desktop `.day-nav button` rule declares the 44px box.
    assert.match(css, /\.day-nav button\s*\{[^}]*width:\s*2\.75rem;[^}]*height:\s*2\.75rem;/,
        '.day-nav button declares the 2.75rem (44px) stepper box');
});