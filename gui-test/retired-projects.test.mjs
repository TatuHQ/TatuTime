// #532: every picker that starts a NEW record is rebuilt from a fresh
// GET /customers/{id}/projects when the control opens, so a project retired or
// deleted in Settings can no longer be picked for an entry, an expense or a
// timer — while the record being edited keeps its retired project selectable
// (labelled "(inactive)") and saving against an active project still works.
// Offline jsdom against the real index.html + modules.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { loadAppSource } from './load-app.mjs';
import { waitFor } from './wait-for.mjs';

const html = readFileSync(new URL('../web/index.html', import.meta.url), 'utf8');
const app = loadAppSource();

// P1 and P2 both start active, so a test can retire P2 "in Settings" and then
// reopen a picker that was built from the older list. The fixture lives in the
// realm (`window.projects`) so the mock serves whatever the test just changed.
function setup(wiring) {
  const dom = new JSDOM(html, { runScripts: 'outside-only', url: 'http://localhost/' });
  dom.window.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  dom.window.HTMLDialogElement.prototype.close = function () { this.open = false; };
  dom.window.Element.prototype.scrollIntoView = function () { };
  const stub = `
window.projects = {
  c1: [
    { code: 'P1', name: 'Current work', currency: 'EUR', rate_minor: 6000, active: true },
    { code: 'P2', name: 'Old work', currency: 'EUR', rate_minor: 6000, active: true },
  ],
};
window.calls = { get: [], post: [] };
api.get = async (path) => {
  // The app's DOMContentLoaded boot probes /auth/status. The offline harness
  // drives the wiring directly, so leave that probe pending (as in
  // hierarchy.test.mjs): otherwise the first-run wizard grabs focus.
  if (path === '/auth/status') return new Promise(() => { });
  window.calls.get.push(path);
  if (path === '/customers') return { customers: [{ id: 'c1', name: 'Active Co', currency: 'EUR', default_rate_minor: 6000, active: true, email: '' }] };
  if (path.startsWith('/calendar/events')) return { events: [{ start: '2026-11-02T09:00:00', title: 'Standup' }] };
  let m = path.match(/^\\/customers\\/([^/]+)\\/projects$/);
  if (m) return { projects: window.projects[m[1]] || [] };
  m = path.match(/^\\/customers\\/([^/]+)\\/projects\\/([^/]+)\\/tasks$/);
  if (m) return { tasks: [] };
  return {};
};
api.post = async (path, body) => { window.calls.post.push({ path, body }); return body; };
state.customers = [{ id: 'c1', name: 'Active Co', currency: 'EUR', default_rate_minor: 6000, active: true, email: '' }];
initTabs();
window.h = {
  state, api, fillCustomerSelect, fillProjectSelect, openEntryForm, refreshCalendar, resetEntryForm, startEdit, saveEntry,
  wireDayAndCalendar, wireEntryForm, wireSetupPanels,
  projects: window.projects,
  calls: () => window.calls,
};`;
  dom.window.eval(`${app}\n${stub}`);
  const h = dom.window.h;
  if (wiring === 'setup') {
    h.wireSetupPanels('2026-11-02');
  } else {
    h.wireDayAndCalendar();
    h.wireEntryForm();
  }
  return { dom, h, document: dom.window.document };
}

// Read option arrays in the test realm: the harness's own arrays belong to the
// jsdom realm and would fail `deepStrictEqual` on prototype identity alone.
const values = (document, id) => [...document.getElementById(id).options].map((o) => o.value);
const texts = (document, id) => [...document.getElementById(id).options].map((o) => o.textContent);
const pick = (document, id) => document.getElementById(id);

// Choose a customer the way the app does — through its own picker. Assigning
// `select.value` directly is rejected when the option list does not yet hold
// that customer, which would leave the project picker showing its
// "Choose a customer first…" placeholder instead of the current projects.
const choose = (h, document, id) => {
  h.fillCustomerSelect(pick(document, id), 'c1', true);
  assert.equal(pick(document, id).value, 'c1', 'the customer picker holds the chosen customer');
};

// Recorded requests live in the jsdom realm; copy the list into this realm
// first so `deepStrictEqual` does not fail on the array's prototype alone.
const gets = (h) => [...h.calls().get];
const posts = (h) => [...h.calls().post];

test('the entry dialog offers the current projects of the chosen customer (#532)', async () => {
  const { dom, h, document } = setup('timesheet');
  choose(h, document, 'entry-customer');
  pick(document, 'day-add').click();
  await waitFor(() => values(document, 'entry-project').length === 3, {
    message: 'the entry project picker to load the current projects',
  });
  assert.deepEqual(values(document, 'entry-project'), ['', 'P1', 'P2'],
    'both projects are active, so both are offered');
  assert.ok(gets(h).includes('/customers/c1/projects'),
    'opening the dialog asked the server for the projects');
  dom.window.close();
});

test('a project retired in Settings is gone the next time the dialog opens (#532)', async () => {
  const { dom, h, document } = setup('timesheet');
  choose(h, document, 'entry-customer');
  pick(document, 'day-add').click();
  await waitFor(() => values(document, 'entry-project').length === 3, {
    message: 'the first opening to offer both projects',
  });

  // Retire P2 in Settings, then open the dialog again for a NEW record.
  h.projects.c1[1].active = false;
  pick(document, 'day-add').click();
  assert.equal(pick(document, 'entry-project').options.length, 0,
    'the previous options are dropped as soon as the dialog opens, not after the fetch');

  await waitFor(() => values(document, 'entry-project').length === 2, {
    message: 'the reopened dialog to offer only the active project',
  });
  assert.deepEqual(values(document, 'entry-project'), ['', 'P1'],
    'the retired project cannot be picked for a new record');
  assert.equal(gets(h).filter((path) => path === '/customers/c1/projects').length, 2,
    'each opening refetches instead of reusing the options it already painted');
  dom.window.close();
});

test('editing a record still offers its retired project (#532)', async () => {
  const { dom, h, document } = setup('timesheet');
  h.projects.c1[1].active = false;

  h.startEdit({
    id: 'e1', date: '2026-11-02', customer_id: 'c1', project_code: 'P2', task_code: '',
    hours: 2, note: '', billable: true,
  });
  await waitFor(() => values(document, 'entry-project').length === 3, {
    message: 'the edit dialog to load the record project even though it is retired',
  });
  assert.deepEqual(values(document, 'entry-project'), ['', 'P1', 'P2'],
    'the edited record keeps its retired project selectable');
  assert.match(texts(document, 'entry-project')[2], /\(inactive\)$/, 'and labels it');
  assert.equal(pick(document, 'entry-project').value, 'P2',
    "and keeps the record's own pick selected");
  dom.window.close();
});

test('the new-expense dialog refetches its project list (#532)', async () => {
  const { dom, h, document } = setup('setup');
  // An earlier opening left the (since retired) project in the picker: filling
  // with the record's own code keeps a retired project selectable, which is
  // exactly the stale state a reopened NEW-record dialog must not carry.
  h.projects.c1[1].active = false;
  await h.fillProjectSelect(pick(document, 'expense-project'), 'c1', 'P2');
  assert.ok(values(document, 'expense-project').includes('P2'), 'the stale list holds the retired project');

  // Opening the dialog resets the form (the customer must be picked again), so
  // the first thing a reopened dialog must do is drop the stale projects.
  pick(document, 'expense-new').click();
  assert.deepEqual(values(document, 'expense-project'), [''],
    'the previous options are gone before any pick is possible');
  assert.equal(texts(document, 'expense-project')[0], 'Choose a customer first…',
    'and the picker waits for a customer instead of trusting the old list');

  // Picking a customer (a `change` on the picker) refetches that customer's
  // current projects.
  choose(h, document, 'expense-customer');
  pick(document, 'expense-customer').dispatchEvent(new dom.window.Event('change', { bubbles: true }));
  await waitFor(() => values(document, 'expense-project').length === 2, {
    message: 'the reopened expense dialog to offer only the active project',
  });
  assert.deepEqual(values(document, 'expense-project'), ['', 'P1'],
    'a retired project cannot be picked for a new expense');
  assert.equal(gets(h).filter((path) => path === '/customers/c1/projects').length, 2,
    'the reopened dialog and the customer pick each asked the server');
  dom.window.close();
});

test('the timer bar refetches its project list (#532)', async () => {
  const { dom, h, document } = setup('setup');
  h.projects.c1[1].active = false;
  await h.fillProjectSelect(pick(document, 'timer-project'), 'c1', 'P2');
  assert.ok(values(document, 'timer-project').includes('P2'), 'the stale list holds the retired project');

  choose(h, document, 'timer-customer');
  pick(document, 'timer-open').click();
  assert.equal(pick(document, 'timerbar').hidden, false, 'expanding the bar opens the start-a-timer form');
  assert.equal(pick(document, 'timer-project').options.length, 0,
    'the stale options are dropped as soon as the bar expands');
  await waitFor(() => values(document, 'timer-project').length === 2, {
    message: 'the opened timer bar to offer only the active project',
  });
  assert.deepEqual(values(document, 'timer-project'), ['', 'P1'],
    'a retired project cannot start a new timer');

  // Collapsing the bar leaves the pickers alone (#532 only refetches on open).
  pick(document, 'timer-open').click();
  assert.equal(pick(document, 'timerbar').hidden, true, 'the bar collapsed again');
  assert.equal(gets(h).filter((path) => path === '/customers/c1/projects').length, 2,
    'only the expansion refetched, not the collapse');
  dom.window.close();
});

test('the calendar "Log time" button refetches the project list (#532)', async () => {
  const { dom, h, document } = setup('timesheet');
  choose(h, document, 'entry-customer');
  await h.fillProjectSelect(pick(document, 'entry-project'), 'c1', null);
  h.projects.c1[1].active = false; // retire P2 after the picker was last rendered

  await h.refreshCalendar('2026-11-02');
  const logTime = [...document.querySelectorAll('#calendar-list button')]
    .find((button) => button.textContent === 'Log time');
  assert.ok(logTime, 'the calendar event renders its Log time button');

  logTime.click();
  await waitFor(() => values(document, 'entry-project').length === 2, {
    message: 'the calendar path to rebuild the picker from the current projects',
  });
  assert.deepEqual(values(document, 'entry-project'), ['', 'P1'],
    'a retired project cannot be picked for a new record from the calendar either');
  assert.equal(pick(document, 'entry-note').value, 'Standup', "and the event's title still fills the note");
  dom.window.close();
});

test('a failed project load is announced and leaves a retry placeholder (#532)', async () => {
  const { dom, h, document } = setup('timesheet');
  choose(h, document, 'entry-customer');
  const realGet = h.api.get;
  h.api.get = async (path) => {
    if (path === '/customers/c1/projects') throw new Error('network down');
    return realGet(path);
  };

  pick(document, 'day-add').click();
  await waitFor(() => document.getElementById('live-region').textContent.includes('Projects could not be loaded'), {
    message: 'the failed project load to be announced instead of dying as an unhandled rejection',
  });
  assert.equal(pick(document, 'entry-dialog').open, true, 'the dialog still opens');
  assert.deepEqual(values(document, 'entry-project'), [''],
    'the previous options are gone even on failure');
  assert.match(texts(document, 'entry-project')[0], /pick the customer again/,
    'and the picker says how to retry');
  dom.window.close();
});

test('saving an entry against an active project still works (#532)', async () => {
  const { dom, h, document } = setup('timesheet');
  choose(h, document, 'entry-customer');
  pick(document, 'day-add').click();
  await waitFor(() => values(document, 'entry-project').includes('P1'), {
    message: 'the picker to offer the active project',
  });
  pick(document, 'entry-project').value = 'P1';
  pick(document, 'entry-hours').value = '2';

  await h.saveEntry({ preventDefault: () => { } });
  assert.deepEqual(posts(h).map((call) => call.path), ['/entries'], 'the entry is saved once');
  assert.equal(posts(h)[0].body.project_code, 'P1', 'with the active project');
  assert.equal(posts(h)[0].body.customer_id, 'c1', 'for the picked customer');
  assert.equal(posts(h)[0].body.hours, 2, 'with the entered hours');
  dom.window.close();
});
