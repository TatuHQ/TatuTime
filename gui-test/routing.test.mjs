// Page routing: every view has a stable URL path (see TAB_ROUTES in app.js and
// spa_page in src/lib.rs). Guards: (1) a deep link selects that view at boot,
// (2) case and trailing slashes are canonicalised, (3) '/' and unknown paths
// fall back to the default view, (4) member visibility wins over the URL,
// (5) user navigation updates the address bar, and (6) popstate switches the
// view back to match the URL.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { loadAppSource } from './load-app.mjs';
import { waitFor } from './wait-for.mjs';

const html = readFileSync(new URL('../web/index.html', import.meta.url), 'utf8');
const app = loadAppSource();

// Member boot stub (same shape as boot.test.mjs): admin-tier panels are hidden,
// every data route answers with empty collections.
const bootStub = `
window.__apiCalls = [];
api.get = async (path) => {
  window.__apiCalls.push(path);
  if (path === '/auth/status') return { initialised: true };
  if (path === '/auth/me') return { id: 'm1', name: 'Mem', email: 'm@x.test', role: 'member' };
  if (path === '/auth/sso/providers') return { providers: [] };
  if (path.startsWith('/reports/monthly')) return {
    group: 'customer', from: '2026-01-01', to: '2026-12-31',
    months: ['2026-01'],
    rows: [{ key: 'c1', label: 'TatuTime', hours: 4, entries: 1, months: [{ month: '2026-01', hours: 4 }] }],
    total_hours: 4, billable_hours: 4, nonbillable_hours: 0,
  };
  if (path.startsWith('/reports/unbilled')) return {
    group: 'project', from: '2026-01-01', to: '2026-12-31',
    rows: [{ key: 'c1:P1|EUR', label: 'TatuTime / P1', currency: 'EUR',
             hours: 2, amount_minor: 12000, entries: 1 }],
    total_hours: 2, totals: [{ currency: 'EUR', amount_minor: 12000 }],
  };
  return { entries: [], customers: [], projects: [], submissions: [], expenses: [],
           claims: [], notifications: [], categories: [], item_types: [],
           invoices: [], users: [], schedules: [], retainers: [], timer: null };
};
api.post = async () => ({});
`;

async function bootAt(url) {
  const dom = new JSDOM(html, { runScripts: 'outside-only', url });
  dom.window.HTMLDialogElement.prototype.showModal = function showModal() { this.open = true; };
  dom.window.HTMLDialogElement.prototype.close = function close() { this.open = false; };
  dom.window.eval(`${app}\n${bootStub}`);
  // Wait for boot to complete (#265) instead of polling a fixed number of ticks.
  // The sentinel is the boot flag, not the footer copy: the footer now names the
  // build the server reports, so the exact text is not a boot signal.
  await waitFor(() => dom.window.document.documentElement.dataset.booted === 'ready', {
    message: 'the app to finish booting at ' + url,
  });
  assert.ok(dom.window.document.getElementById('version').textContent.startsWith('TatuTime'),
    'boot completed');
  return dom;
}

const tabSelected = (document, id) =>
  document.getElementById(id).getAttribute('aria-selected') === 'true';

test('a deep link selects that view at boot', async () => {
  const dom = await bootAt('http://localhost/customers');
  const { document } = dom.window;
  assert.ok(tabSelected(document, 'tab-customers'), 'Customers tab selected');
  assert.equal(document.getElementById('panel-customers').hidden, false);
  assert.equal(document.getElementById('page-title').textContent, 'Customers');
  assert.equal(dom.window.location.pathname, '/customers', 'canonical URL kept');
  dom.window.close();
});

test('case and trailing slash are canonicalised on the way in', async () => {
  const dom = await bootAt('http://localhost/Timesheets/Week/');
  const { document } = dom.window;
  assert.equal(dom.window.location.pathname, '/timesheets/week', 'lower-case canonical path');
  assert.ok(tabSelected(document, 'ts-week'), 'Week segment selected');
  assert.equal(document.getElementById('panel-week').hidden, false);
  dom.window.close();
});

test('the root lands on the default Timesheet day view', async () => {
  const dom = await bootAt('http://localhost/');
  assert.equal(dom.window.location.pathname, '/timesheets/day', '/ normalises to the default');
  assert.ok(tabSelected(dom.window.document, 'tab-timesheet'));
  assert.ok(tabSelected(dom.window.document, 'ts-day'));
  dom.window.close();
});

test('unknown client paths fall back to the default view', async () => {
  const dom = await bootAt('http://localhost/not-a-view');
  assert.equal(dom.window.location.pathname, '/timesheets/day', 'unknown path replaced by default');
  assert.ok(tabSelected(dom.window.document, 'tab-timesheet'));
  dom.window.close();
});

test('a member deep link into a hidden admin panel falls back inside Settings', async () => {
  const dom = await bootAt('http://localhost/settings/users');
  const { document } = dom.window;
  assert.ok(tabSelected(document, 'tab-settings'), 'Settings section still opens');
  assert.ok(tabSelected(document, 'settings-tab-expenses'),
    'members only see Expense categories, so that panel wins over the URL');
  assert.equal(dom.window.location.pathname, '/settings/expenses',
    'the URL follows the view that actually rendered');
  dom.window.close();
});

test('#638: a member deep link into an admin report falls back to the first visible one', async () => {
  const dom = await bootAt('http://localhost/reports/projects');
  const { window, document } = dom.window;
  assert.ok(tabSelected(document, 'tab-reports'), 'the Reports section still opens');
  assert.equal(dom.window.location.pathname, '/reports/time-by-month',
    'the URL follows the report that actually rendered');
  const current = [...document.querySelectorAll('#report-links .report-link')]
    .find((link) => link.getAttribute('aria-current') === 'page');
  assert.equal(current?.textContent, 'Time by month',
    'the fallback marks the first report the member can see');
  assert.ok(!window.__apiCalls.some((path) => path.startsWith('/reports/projects')),
    'the member session never fetches the admin-tier endpoint');
  dom.window.close();
});

test('the hidden Approvals view falls back to the default route (#16 not yet implemented)', async () => {
  const dom = await bootAt('http://localhost/approvals');
  const { document } = dom.window;
  // The rail entry is hidden until the approval process exists, and a hidden tab
  // is an unavailable view — the deep link must not select a tab nobody can see.
  assert.equal(document.getElementById('tab-submissions').hidden, true,
    'the Approvals rail entry is hidden for now');
  assert.ok(tabSelected(document, 'tab-timesheet'), 'the default view is selected instead');
  assert.equal(document.getElementById('panel-submissions').hidden, true, 'the Approvals panel stays closed');
  assert.equal(dom.window.location.pathname, '/timesheets/day', 'the URL follows the view that rendered');
  dom.window.close();
});

test('the Approvals view returns the moment its rail entry does (#16)', async () => {
  const dom = await bootAt('http://localhost/timesheets/day');
  const { window, document } = dom.window;
  // One attribute — the whole tab, its panel and its route come back with it.
  document.getElementById('tab-submissions').hidden = false;
  window.history.pushState({ path: '/approvals' }, '', '/approvals');
  window.dispatchEvent(new window.PopStateEvent('popstate'));
  assert.ok(tabSelected(document, 'tab-submissions'), 'the unhidden tab is selectable again');
  assert.equal(document.getElementById('panel-submissions').hidden, false);
  assert.equal(window.location.pathname, '/approvals');
  dom.window.close();
});

test('navigation updates the address bar and popstate restores the view', async () => {
  const dom = await bootAt('http://localhost/');
  const { window, document } = dom.window;
  document.getElementById('tab-expenses')
    .dispatchEvent(new window.Event('click', { bubbles: true }));
  assert.equal(window.location.pathname, '/expenses', 'user navigation updates the URL');
  window.history.pushState({ path: '/customers' }, '', '/customers'); // pretend Back/Forward fired
  window.dispatchEvent(new window.PopStateEvent('popstate'));
  assert.ok(tabSelected(document, 'tab-customers'), 'the view is restored from the URL');
  assert.equal(document.getElementById('panel-customers').hidden, false);
  // The Reports section is a real destination: /reports names its first report.
  window.history.pushState({ path: '/reports' }, '', '/reports');
  window.dispatchEvent(new window.PopStateEvent('popstate'));
  assert.ok(tabSelected(document, 'tab-reports'), 'Reports is restored from the URL');
  assert.equal(document.getElementById('panel-reports').hidden, false, 'its panel opens');
  assert.equal(window.location.pathname, '/reports/time-by-month', 'the alias canonicalises');
  await waitFor(() => document.querySelector('#report-table tbody tr th')?.textContent === 'TatuTime', {
    message: 'the monthly report body to paint after Back into Reports',
  });

  // #506: Back into a *different* report must replace link, chart, table and
  // total together — not just move the rail highlight over the old body.
  window.history.pushState({ path: '/reports/unbilled' }, '', '/reports/unbilled');
  window.dispatchEvent(new window.PopStateEvent('popstate'));
  assert.equal(window.location.pathname, '/reports/unbilled');
  await waitFor(
    () => document.querySelector('#report-table tbody tr th')?.textContent === 'TatuTime / P1',
    { message: 'the unbilled body to replace the monthly one on popstate' },
  );
  assert.equal(document.getElementById('report-chart-section').hidden, true,
    'the monthly chart is gone with the monthly report');
  assert.equal(document.getElementById('report-total').textContent,
    '2.00 h unbilled \u00b7 EUR 120.00', 'the total describes the report in the URL');
  // The monthly report owns the CSV export; Unbilled time has none, so the
  // link must disappear with the report it described (#507).
  assert.equal(document.getElementById('csv-link').hidden, true,
    'the CSV link belongs to the report that is on screen');
  assert.equal(document.getElementById('csv-link').getAttribute('href'),
    '/api/reports/export.csv?from=2026-01-01&to=2026-12-31',
    'and it is not rewritten by the report that took over');
  dom.window.close();
});

test('a Reports deep link opens the section at boot', async () => {
  const dom = await bootAt('http://localhost/reports');
  const { document } = dom.window;
  assert.ok(tabSelected(document, 'tab-reports'), 'the Reports tab is selected');
  assert.equal(document.getElementById('panel-reports').hidden, false, 'the Reports panel is open');
  assert.equal(document.getElementById('page-title').textContent, 'Reports');
  assert.equal(dom.window.location.pathname, '/reports/time-by-month', 'the canonical URL is kept');
  dom.window.close();
});

test('a report deep link selects and renders the report under the Reports section', async () => {
  const dom = await bootAt('http://localhost/reports/unbilled');
  const { document } = dom.window;
  assert.ok(tabSelected(document, 'tab-reports'), 'the Reports tab is selected');
  const current = [...document.querySelectorAll('#report-links .report-link')]
    .find((link) => link.getAttribute('aria-current') === 'page');
  assert.equal(current?.textContent, 'Unbilled time', 'the report named by the URL is current');
  assert.equal(dom.window.location.pathname, '/reports/unbilled');
  // #506: the panel used to boot with zero rows and never ask for the report.
  await waitFor(() => document.querySelectorAll('#report-table tbody tr').length === 1, {
    message: 'the deep-linked report body to load',
  });
  assert.equal(document.querySelector('#report-table tbody tr th').textContent, 'TatuTime / P1');
  assert.equal(document.getElementById('report-total').textContent,
    '2.00 h unbilled \u00b7 EUR 120.00');
  // `Array.from` re-homes the array into this realm: a jsdom-realm array does
  // not deepEqual an ordinary one, even with identical contents.
  const calls = Array.from(dom.window.__apiCalls).filter((path) => path.startsWith('/reports/'));
  assert.deepEqual(
    calls.map((path) => path.split('?')[0]),
    ['/reports/unbilled'],
    'a deep link makes exactly one report request, for the report in the URL',
  );
  dom.window.close();
});

test('the report highlight belongs to the Reports section, not the rail', async () => {
  const dom = await bootAt('http://localhost/reports/time-by-month');
  const { document } = dom.window;
  const currentReport = () => document.querySelector('#report-links .report-link[aria-current="page"]');
  assert.ok(currentReport(), 'the deep-linked report is marked current while Reports is open');
  document.getElementById('tab-timesheet').click();
  assert.equal(currentReport(), null, 'leaving Reports clears the report highlight');
  assert.ok(tabSelected(document, 'tab-timesheet'));
  document.getElementById('tab-reports').click();
  assert.ok(currentReport(), 'returning to Reports restores the highlight');
  dom.window.close();
});

test('mobile shortcuts open daily time and expenses and follow Back navigation', async () => {
  const dom = await bootAt('http://localhost/timesheets/week');
  const { window, document } = dom.window;
  document.getElementById('mobile-time').click();
  assert.equal(window.location.pathname, '/timesheets/day');
  assert.ok(tabSelected(document, 'ts-day'));
  assert.equal(document.getElementById('mobile-time').getAttribute('aria-current'), 'page');
  document.getElementById('mobile-expenses').click();
  assert.equal(window.location.pathname, '/expenses');
  assert.equal(document.getElementById('mobile-expenses').getAttribute('aria-current'), 'page');
  assert.equal(document.getElementById('mobile-time').hasAttribute('aria-current'), false);
  window.history.pushState({}, '', '/timesheets/week');
  window.dispatchEvent(new window.PopStateEvent('popstate'));
  assert.equal(document.getElementById('mobile-time').hasAttribute('aria-current'), false);
  assert.equal(
    document.querySelectorAll('#mobile-navigation [aria-current]').length,
    0,
    'a view with no shortcut leaves none of them current',
  );
  dom.window.close();
});

test('mobile invoice shortcut preserves member permissions', async () => {
  const dom = await bootAt('http://localhost/');
  assert.equal(dom.window.document.getElementById('mobile-invoices').hidden, true);
  dom.window.close();
});

test('the pinned phone action follows the section and delegates to it', async () => {
  const dom = await bootAt('http://localhost/timesheets/day');
  const { document } = dom.window;
  const bar = document.getElementById('mobile-actions');
  const primary = document.getElementById('mobile-primary');
  const label = document.getElementById('mobile-primary-label');
  assert.equal(bar.hidden, false);
  assert.equal(label.textContent, 'Track time');
  assert.equal(primary.dataset.target, 'day-add');

  let opened = 0;
  document.getElementById('day-add').addEventListener('click', () => { opened += 1; });
  primary.click();
  assert.equal(opened, 1, 'the pinned button opens the section action');

  document.getElementById('mobile-expenses').click();
  assert.equal(label.textContent, 'Expense');
  assert.equal(primary.dataset.target, 'expense-new');

  document.getElementById('tab-customers').click();
  assert.equal(bar.hidden, true, 'a section with no pinned action hides the bar');
  dom.window.close();
});

// #624: selecting an invoice row opens the dedicated `/invoices/{id}` detail
// sub-page (pushing the URL so Back returns to the register), and popstate back
// to `/invoices` restores the register list.
test('an invoice row opens the detail sub-page and Back returns to the register (#624)', async () => {
  const stub = `
api.get = async (path) => {
  if (path === '/auth/status') return { initialised: true };
  if (path === '/auth/me') return { id: 'a1', name: 'Admin', email: 'a@x.test', role: 'admin' };
  if (path === '/auth/sso/providers') return { providers: [] };
  if (path === '/invoices') return { invoices: [
    { id: 'i1', number: 'INV-0001', status: 'issued', customer_id: 'c1', currency: 'EUR',
      period_from: '2026-09-01', period_to: '2026-09-30', total_minor: 1000, payments: [] },
  ] };
  if (path === '/invoices/summary') return { draft: 0, issued: 1, overdue: 0, partly_paid: 0, paid: 0, written_off: 0, outstanding: {} };
  if (path === '/invoices/i1') return { id: 'i1', number: 'INV-0001', status: 'issued', customer_id: 'c1', currency: 'EUR', period_from: '2026-09-01', period_to: '2026-09-30', total_minor: 1000, payments: [] };
  if (path === '/invoices/i1/timeline') return { events: [] };
  if (path === '/invoices/i1/receipts') return { receipts: [] };
  if (path === '/customers') return { customers: [{ id: 'c1', name: 'TatuTime', currency: 'EUR', default_rate_minor: 0, active: true }] };
  if (path === '/admin/config') return { config: [] };
  return { entries: [], customers: [], projects: [], submissions: [], expenses: [],
           claims: [], notifications: [], categories: [], item_types: [],
           invoices: [], users: [], schedules: [], retainers: [], timer: null };
};
api.post = async () => ({});
api.getBlob = async () => new Blob([new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x2d])], { type: 'application/pdf' });
renderPdfDocument = async () => () => {};
`;
  const dom = new JSDOM(html, { runScripts: 'outside-only', url: 'http://localhost/invoices' });
  dom.window.HTMLDialogElement.prototype.showModal = function showModal() { this.open = true; };
  dom.window.HTMLDialogElement.prototype.close = function close() { this.open = false; };
  dom.window.Element.prototype.scrollIntoView = () => { };
  dom.window.URL.createObjectURL = () => 'blob:stub';
  dom.window.URL.revokeObjectURL = () => { };
  dom.window.eval(`${app}\n${stub}`);
  await waitFor(() => dom.window.document.documentElement.dataset.booted === 'ready', {
    message: 'the admin app to boot at /invoices',
  });
  const { window, document } = dom.window;

  await waitFor(() => document.querySelectorAll('#invoice-table tbody tr').length === 1, {
    message: 'the invoice register to render its row',
  });
  const row = document.querySelector('#invoice-table tbody tr');
  row.dispatchEvent(new window.Event('click', { bubbles: true }));
  assert.equal(window.location.pathname, '/invoices/i1',
    'opening a row navigates to /invoices/<id>');
  await waitFor(() => document.getElementById('invoice-preview').hidden === false, {
    message: 'the detail page to open',
  });
  assert.equal(document.getElementById('invoice-detail-page').hidden, false, 'the detail page shows');
  assert.equal(document.getElementById('invoice-list-page').hidden, true, 'the register list hides');

  // Back (popstate) returns to the register list.
  window.history.pushState({ path: '/invoices' }, '', '/invoices');
  window.dispatchEvent(new window.PopStateEvent('popstate'));
  assert.equal(document.getElementById('invoice-detail-page').hidden, true, 'Back hides the detail page');
  assert.equal(document.getElementById('invoice-list-page').hidden, false, 'Back shows the register list');
  assert.equal(window.location.pathname, '/invoices', 'Back keeps the /invoices URL');
  dom.window.close();
});
