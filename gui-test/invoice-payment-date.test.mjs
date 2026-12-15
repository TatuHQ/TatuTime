// #639: the Record payment dialog asks for the actual payment date after the
// amount and reference. These jsdom tests drive the real recordPayment flow
// against a stubbed API and pin:
//   * a supplied date rides in the POST body as `received_at`;
//   * a blank answer omits the field entirely (the server stamps today);
//   * an invalid or future date is announced and posts nothing;
//   * cancelling the date prompt aborts without posting.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { loadAppSource } from './load-app.mjs';
import { waitFor } from './wait-for.mjs';

const html = readFileSync(new URL('../web/index.html', import.meta.url), 'utf8');
const app = loadAppSource();

const INV = { id: 'inv1', number: 'INV-0001', currency: 'EUR', total_minor: 20000 };

function setup() {
    const dom = new JSDOM(html, { runScripts: 'outside-only', url: 'http://localhost/invoices' });
    const { window } = dom;
    window.HTMLDialogElement.prototype.showModal = function showModal() {
        this.open = true;
        this.setAttribute('open', '');
    };
    window.HTMLDialogElement.prototype.close = function close() {
        this.open = false;
        this.removeAttribute('open');
    };
    if (!window.Element.prototype.scrollIntoView) window.Element.prototype.scrollIntoView = () => { };
    window.eval(`${app}
      window.__posts = [];
      api.get = async () => ({ invoices: [] });
      api.post = async (path, body) => {
        window.__posts.push({ path, body });
        // A partly-paid answer keeps the flow off the accountant-copy branch.
        return { status: 'partly_paid', currency: 'EUR', total_minor: 20000,
                 payments: [{ amount_minor: 10000 }] };
      };
      initDialog();
      window.t = { recordPayment };`);
    return { dom, window, document: window.document };
}

// Waits for the prompt whose message matches, then answers it (or cancels).
async function answerPrompt(ctx, messageRe, value, { cancel = false } = {}) {
    const { document } = ctx;
    await waitFor(() => messageRe.test(document.getElementById('dlg-message').textContent), {
        message: `the '${messageRe.source}' prompt to open`,
    });
    if (!cancel) document.getElementById('dlg-input').value = value;
    document.getElementById(cancel ? 'dlg-cancel' : 'dlg-ok').click();
}

// Starts the flow and walks past the amount and reference prompts. The
// returned `running` promise is the caller's to await — it stays pending
// until the date prompt is answered, so the helpers here must never adopt
// it (a `return running` in an async function would deadlock the caller).
function startFlow(ctx) {
    return ctx.window.t.recordPayment(INV, 20000);
}

async function throughAmountAndReference(ctx) {
    await answerPrompt(ctx, /Amount to record/, '200.00');
    await answerPrompt(ctx, /Payment reference/, 'wire-1');
}

test('a supplied payment date rides in the pay request (#639)', async () => {
    const ctx = setup();
    const running = startFlow(ctx);
    await throughAmountAndReference(ctx);
    // The prompt defaults to today (the server's historical stamp).
    await waitFor(() => /Payment date/.test(ctx.document.getElementById('dlg-message').textContent), {
        message: 'the payment date prompt to open',
    });
    assert.match(ctx.document.getElementById('dlg-input').value, /^\d{4}-\d{2}-\d{2}$/,
        'the date prompt defaults to today');
    ctx.document.getElementById('dlg-input').value = '2026-01-15';
    ctx.document.getElementById('dlg-ok').click();
    await running;
    assert.equal(ctx.window.__posts.length, 1);
    assert.equal(ctx.window.__posts[0].path, '/invoices/inv1/pay');
    // The body object was minted inside the jsdom realm, so compare a
    // round-tripped copy: `deepStrictEqual` also checks prototypes.
    const body1 = JSON.parse(JSON.stringify(ctx.window.__posts[0].body));
    assert.deepEqual(body1, {
        reference: 'wire-1',
        amount_minor: 20000,
        received_at: '2026-01-15',
    });
    ctx.dom.window.close();
});

test('a blank payment date omits the field so the server stamps today (#639)', async () => {
    const ctx = setup();
    const running = startFlow(ctx);
    await throughAmountAndReference(ctx);
    await answerPrompt(ctx, /Payment date/, '');
    await running;
    assert.equal(ctx.window.__posts.length, 1);
    assert.equal('received_at' in ctx.window.__posts[0].body, false,
        'a blank answer never sends received_at');
    const body2 = JSON.parse(JSON.stringify(ctx.window.__posts[0].body));
    assert.deepEqual(body2, { reference: 'wire-1', amount_minor: 20000 });
    ctx.dom.window.close();
});

test('an invalid payment date is announced and posts nothing (#639)', async () => {
    const ctx = setup();
    for (const bad of ['not-a-date', '2026-02-30', '15-01-2026']) {
        const running = startFlow(ctx);
        await throughAmountAndReference(ctx);
        await answerPrompt(ctx, /Payment date/, bad);
        await running;
        assert.equal(ctx.window.__posts.length, 0, `'${bad}' must not reach the wire`);
        assert.match(ctx.document.getElementById('live-region').textContent,
            /valid payment date/i, `'${bad}' is announced as invalid`);
        // Reset the live region for the next round of the loop.
        ctx.document.getElementById('live-region').textContent = '';
    }
    ctx.dom.window.close();
});

test('a future payment date is announced and posts nothing (#639)', async () => {
    const ctx = setup();
    const tomorrow = new Date(Date.now() + 24 * 60 * 60 * 1000).toISOString().slice(0, 10);
    const running = startFlow(ctx);
    await throughAmountAndReference(ctx);
    await answerPrompt(ctx, /Payment date/, tomorrow);
    await running;
    assert.equal(ctx.window.__posts.length, 0, 'a future date must not reach the wire');
    assert.match(ctx.document.getElementById('live-region').textContent,
        /valid payment date/i, 'the future date is announced');
    ctx.dom.window.close();
});

test('cancelling the payment date prompt aborts without posting (#639)', async () => {
    const ctx = setup();
    const running = startFlow(ctx);
    await throughAmountAndReference(ctx);
    await answerPrompt(ctx, /Payment date/, '', { cancel: true });
    await running;
    assert.equal(ctx.window.__posts.length, 0, 'cancel aborts before the POST');
    ctx.dom.window.close();
});