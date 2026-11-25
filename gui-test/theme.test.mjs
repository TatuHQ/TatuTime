import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';

const html = readFileSync(new URL('../web/index.html', import.meta.url), 'utf8');
const script = readFileSync(new URL('../web/theme.js', import.meta.url), 'utf8');

function setup({ dark = false, saved, blocked = false } = {}) {
  const dom = new JSDOM(html, { runScripts: 'outside-only', url: 'http://localhost/' });
  let listener;
  dom.window.matchMedia = () => ({ matches: dark, addEventListener: (_event, handler) => { listener = handler; } });
  if (saved) dom.window.localStorage.setItem('tatutime-colour-mode', saved);
  if (blocked) Object.defineProperty(dom.window, 'localStorage', { get() { throw new Error('Unavailable'); } });
  dom.window.eval(script);
  dom.window.document.dispatchEvent(new dom.window.Event('DOMContentLoaded'));
  return { dom, changeSystem: (matches) => listener({ matches }) };
}

test('switch is below the rail and outside its tablist', () => {
  const { dom } = setup();
  const control = dom.window.document.getElementById('theme-switch');
  // #191: nothing inside role="tablist" may be announced as a tab candidate.
  // The wizard is a utility action under Setup and the report list is a labelled
  // group of buttons, never tabs; every other control in the tablist is a tab.
  assert.ok(
    dom.window.document.getElementById('wizard-open').compareDocumentPosition(control)
      & dom.window.Node.DOCUMENT_POSITION_FOLLOWING,
    'the colour switch comes after the rail, wizard included',
  );
  assert.equal(
    dom.window.document.getElementById('wizard-open').closest('.nav-group')
      ?.querySelector('.nav-label')?.textContent.trim(),
    'Setup',
    'the wizard sits under Setup',
  );
  assert.equal(dom.window.document.querySelector('#report-links').getAttribute('role'), 'group',
    'the report list is a labelled button group, not a tablist');
  assert.equal(
    dom.window.document.querySelector(
      '#tabs button:not([role="tab"]):not(#wizard-open):not(.nav-group__toggle):not(#report-links button)',
    ),
    null,
    'every other button in the tablist is a tab',
  );
  assert.equal(control.closest('[role="tablist"]'), null);
  dom.window.close();
});

test('default follows system until manual selection', () => {
  const { dom, changeSystem } = setup({ dark: true });
  const document = dom.window.document;
  assert.equal(document.documentElement.dataset.theme, 'dark');
  assert.equal(document.body.classList.contains('is-dark'), true);
  changeSystem(false);
  assert.equal(document.documentElement.dataset.theme, 'light');
  const dark = document.querySelector('input[value="dark"]');
  dark.checked = true;
  dark.dispatchEvent(new dom.window.Event('change'));
  changeSystem(false);
  assert.equal(document.documentElement.dataset.theme, 'dark');
  assert.equal(dom.window.localStorage.getItem('tatutime-colour-mode'), 'dark');
  dom.window.close();
});

test('saved light choice overrides dark system on reload', () => {
  const { dom } = setup({ dark: true, saved: 'light' });
  assert.equal(dom.window.document.documentElement.dataset.theme, 'light');
  assert.equal(dom.window.document.querySelector('input[value="light"]').checked, true);
  dom.window.close();
});

test('blocked storage does not prevent switching', () => {
  const { dom } = setup({ blocked: true });
  const input = dom.window.document.querySelector('input[value="dark"]');
  input.checked = true;
  input.dispatchEvent(new dom.window.Event('change'));
  assert.equal(dom.window.document.documentElement.dataset.theme, 'dark');
  dom.window.close();
});