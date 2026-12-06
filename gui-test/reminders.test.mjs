import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { loadAppSource } from './load-app.mjs';

const html = readFileSync(new URL('../web/index.html', import.meta.url), 'utf8');
const app = loadAppSource();

function boot() {
    const dom = new JSDOM(html, {
        url: 'http://localhost/timesheets/week',
        runScripts: 'outside-only',
        pretendToBeVisual: true,
    });
    dom.window.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
    dom.window.HTMLDialogElement.prototype.close = function () { this.open = false; };
    const calls = [];
    const stub = `
        window.h = { openReminders, saveReminders, api };
        api.get = async () => ({ mode: 'weekly', weekday: 'friday' });
        api.put = async (path, body) => { window.__calls.push({ path, body }); return body; };
    `;
    dom.window.__calls = calls;
    dom.window.eval(`${app}\n${stub}`);
    return { dom, calls };
}

test('openReminders loads the saved schedule and shows the weekday for weekly', async () => {
    const { dom } = boot();
    await dom.window.h.openReminders();
    assert.equal(dom.window.document.getElementById('reminders-mode').value, 'weekly');
    assert.equal(dom.window.document.getElementById('reminders-weekday').value, 'friday');
    assert.equal(dom.window.document.getElementById('reminders-weekday-group').hidden, false);
    assert.equal(dom.window.document.getElementById('reminders-dialog').open, true);
    dom.window.close();
});

test('saveReminders disables #reminders-save while the PUT is in flight', async () => {
    const { dom } = boot();
    await dom.window.h.openReminders();
    dom.window.document.getElementById('reminders-mode').value = 'daily';
    let release;
    dom.window.h.api.put = () => new Promise((resolve) => { release = resolve; });
    const pending = dom.window.h.saveReminders();
    await Promise.resolve();
    const button = dom.window.document.getElementById('reminders-save');
    assert.ok(button, 'the stable save id exists');
    assert.equal(button.disabled, true);
    assert.equal(button.dataset.busy, '1');
    release({});
    await pending;
    assert.equal(button.disabled, false);
    assert.equal(button.dataset.busy, undefined);
    dom.window.close();
});

test('saveReminders sends daily without a weekday', async () => {
    const { dom, calls } = boot();
    await dom.window.h.openReminders();
    dom.window.document.getElementById('reminders-mode').value = 'daily';
    await dom.window.h.saveReminders();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].path, '/me/reminders');
    assert.equal(calls[0].body.mode, 'daily');
    assert.equal(calls[0].body.weekday, null);
    dom.window.close();
});
