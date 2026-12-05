import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { loadAppSource } from './load-app.mjs';

const html = readFileSync(new URL('../web/index.html', import.meta.url), 'utf8');
const app = loadAppSource();

function boot() {
    const dom = new JSDOM(html, {
        url: 'http://localhost/',
        runScripts: 'outside-only',
        pretendToBeVisual: true,
    });
    const stub = `
        window.h = {
            withImportedLocks,
            invalidateLockCache,
            get weekLockCache() { return weekLockCache; },
        };
    `;
    dom.window.eval(`${app}\n${stub}`);
    return dom;
}

test('withImportedLocks copies the cached set instead of mutating it', () => {
    const dom = boot();
    const base = new Set(['a']);
    const out = dom.window.h.withImportedLocks(base, [
        { id: 'b', imported: { origin: { invoiced: true } } },
        { id: 'c' },
    ]);
    assert.deepEqual([...base], ['a']);
    assert.deepEqual([...out].sort(), ['a', 'b']);
    dom.window.close();
});

test('invalidateLockCache restores ids and invoiced', () => {
    const dom = boot();
    dom.window.h.invalidateLockCache();
    assert.equal(dom.window.h.weekLockCache.ids, null);
    assert.equal(dom.window.h.weekLockCache.invoiced, null);
    dom.window.close();
});
