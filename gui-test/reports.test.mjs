// Reports: the shared monthly time report and the registry interface every
// future report plugs into. Offline jsdom against the real index.html and the
// real modules, with the API stubbed at the fixture boundary.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { loadAppSource } from './load-app.mjs';
import { waitFor, yieldToEventLoop } from './wait-for.mjs';

const html = readFileSync(new URL('../web/index.html', import.meta.url), 'utf8');
const app = loadAppSource();

const fixture = (overrides = {}) => ({
  group: 'project',
  from: '2026-10-01',
  to: '2026-11-30',
  months: ['2026-10', '2026-11'],
  rows: [
    {
      key: 'c1:P1', label: 'TatuTime / P1', hours: 3.5, entries: 2,
      months: [
        { month: '2026-10', hours: 2 },
        { month: '2026-11', hours: 1.5 },
      ],
    },
    {
      key: 'c2:G1', label: 'Globex / G1', hours: 1, entries: 1,
      months: [
        { month: '2026-10', hours: 1 },
        { month: '2026-11', hours: 0 },
      ],
    },
  ],
  total_hours: 4.5,
  billable_hours: 3,
  nonbillable_hours: 1.5,
  ...overrides,
});

function setup() {
  const dom = new JSDOM(html, { runScripts: 'outside-only', url: 'http://localhost/reports' });
  const stub = `
window.rp = { api, initReports, runReport, selectReport, REPORTS, state, activeReportKey };
`;
  dom.window.eval(`${app}\n${stub}`);
  dom.window.rp.initReports();
  return { dom, document: dom.window.document, rp: dom.window.rp };
}

const unbilledFixture = (overrides = {}) => ({
  group: 'project',
  from: '2026-10-01',
  to: '2026-11-30',
  rows: [
    {
      key: 'c1:P1|EUR', label: 'TatuTime / P1', currency: 'EUR',
      hours: 2, amount_minor: 12000, entries: 1,
    },
    {
      key: 'c2:G1|USD', label: 'Globex / G1', currency: 'USD',
      hours: 1, amount_minor: 9000, entries: 1,
    },
  ],
  total_hours: 3,
  totals: [
    { currency: 'EUR', amount_minor: 12000 },
    { currency: 'USD', amount_minor: 9000 },
  ],
  ...overrides,
});

// The receivables payload (#637): two (customer, currency) cells, four open
// invoices ordered most-overdue first with the undated one last, and the
// per-currency totals (#186).
const receivablesFixture = (overrides = {}) => ({
  as_of: '2026-12-15',
  rows: [
    {
      customer_id: 'c1', label: 'Late Co', currency: 'EUR',
      not_due_minor: 0, d1_30_minor: 5000, d31_60_minor: 5000,
      d61_90_minor: 0, d90_plus_minor: 5000, undated_minor: 2000,
      outstanding_minor: 17000, invoice_count: 4, oldest_due_date: '2026-09-15',
    },
    {
      customer_id: 'c2', label: 'Upfront Co', currency: 'USD',
      not_due_minor: 10000, d1_30_minor: 0, d31_60_minor: 0,
      d61_90_minor: 0, d90_plus_minor: 0, undated_minor: 0,
      outstanding_minor: 10000, invoice_count: 1, oldest_due_date: '2026-12-15',
    },
  ],
  invoices: [
    {
      id: 'i2', number: 'INV-0002', customer_id: 'c1', label: 'Late Co',
      currency: 'EUR', issued_at: '2026-09-01T10:00:00Z', due_date: '2026-09-15',
      days_overdue: 91, balance_minor: 5000, bucket: 'd90_plus',
    },
    {
      id: 'i1', number: 'INV-0001', customer_id: 'c1', label: 'Late Co',
      currency: 'EUR', issued_at: '2026-10-07T10:00:00Z', due_date: '2026-10-21',
      days_overdue: 55, balance_minor: 5000, bucket: 'd31_60',
    },
    {
      id: 'i5', number: 'INV-0005', customer_id: 'c1', label: 'Late Co',
      currency: 'EUR', issued_at: '2026-12-01T10:00:00Z', due_date: '2026-12-05',
      days_overdue: 10, balance_minor: 5000, bucket: 'd1_30',
    },
    {
      id: 'i3', number: 'INV-0003', customer_id: 'c2', label: 'Upfront Co',
      currency: 'USD', issued_at: '2026-12-15T09:00:00Z', due_date: '2026-12-15',
      days_overdue: 0, balance_minor: 10000, bucket: 'not_due',
    },
    {
      id: 'i4', number: 'INV-0004', customer_id: 'c1', label: 'Late Co',
      currency: 'EUR', issued_at: '2026-08-01T10:00:00Z', due_date: null,
      days_overdue: null, balance_minor: 2000, bucket: 'undated',
    },
  ],
  totals: [
    { currency: 'EUR', amount_minor: 17000 },
    { currency: 'USD', amount_minor: 10000 },
  ],
  ...overrides,
});

async function submit(document, values = {}) {
  document.getElementById('report-from').value = values.from || '2026-10-01';
  document.getElementById('report-to').value = values.to || '2026-11-30';
  if (values.group) document.getElementById('report-filter-group').value = values.group;
  document.getElementById('report-form')
    .dispatchEvent(new document.defaultView.Event('submit', { bubbles: true, cancelable: true }));
}

test('the monthly report renders a stacked chart above the exact table', async () => {
  const { dom, document, rp } = setup();
  const requested = [];
  rp.api.get = async (path) => { requested.push(path); return fixture(); };

  assert.deepEqual(
    [...document.querySelectorAll('#report-links .report-link')].map((b) => b.textContent),
    ['Time by month', 'Unbilled time'],
    'the rail report list comes from the report registry',
  );
  assert.equal(document.querySelector('#report-links .report-link').getAttribute('aria-current'),
    'page', 'the first report is selected by default');
  assert.deepEqual(
    [...document.querySelectorAll('#report-filter-group option')].map((o) => o.textContent),
    ['Customer', 'Project', 'Task'],
    'the report contributes its own grouping control',
  );

  await submit(document, { group: 'project' });
  await waitFor(() => document.querySelectorAll('#report-table tbody tr').length === 2, {
    message: 'the monthly table to render',
  });

  const reportCall = requested.find((path) => path.startsWith('/reports/monthly?'));
  assert.ok(reportCall, 'the API path is the monthly report');
  assert.match(reportCall, /group=project/, 'the selected grouping reaches the query');

  const columns = document.querySelectorAll('#report-chart .report-month-col');
  assert.equal(columns.length, 2, 'one chart column per month');
  assert.equal(columns[0].querySelectorAll('.report-bar').length, 2, 'October stacks both groups');
  assert.equal(columns[1].querySelectorAll('.report-bar').length, 1, 'November omits a zero segment');
  assert.deepEqual(
    [...columns[0].querySelectorAll('.report-bar')].map((bar) => bar.className),
    ['report-bar series-1', 'report-bar series-2'],
    'each group carries its own palette class (no shared first colour)',
  );
  assert.equal(document.querySelectorAll('#report-legend .report-legend-item').length, 2);
  assert.deepEqual(
    [...document.querySelectorAll('#report-legend .report-swatch')].map((swatch) => swatch.className),
    ['report-swatch series-1', 'report-swatch series-2'],
    'the legend swatches match the bar colours',
  );
  assert.match(document.getElementById('report-chart').getAttribute('aria-label'),
    /Oct 2026: 3\.00 hours/);

  assert.deepEqual(
    [...document.querySelectorAll('#report-table-head th')].map((th) => th.textContent),
    ['Group', 'Oct 2026', 'Nov 2026', 'Total'],
  );
  const body = document.querySelector('#report-table tbody');
  assert.equal(body.rows.length, 2);
  assert.equal(body.rows[0].cells[0].textContent, 'TatuTime / P1');
  assert.equal(body.rows[0].cells[1].textContent, '2.00');
  assert.equal(body.rows[1].cells[2].textContent, '\u2014', 'a zero month reads as a dash');
  assert.deepEqual(
    [...document.querySelectorAll('#report-table tfoot td')].map((td) => td.textContent),
    ['3.00', '1.50', '4.50'],
    'the footer sums every row per month and in total',
  );
  assert.equal(document.getElementById('report-total').textContent,
    '4.50 h total (billable 3.00 / non-billable 1.50)');
  assert.equal(document.getElementById('report-empty').hidden, true);
  dom.window.close();
});

test('an empty period keeps the table hidden and says so', async () => {
  const { dom, document, rp } = setup();
  rp.api.get = async () => fixture({ rows: [], total_hours: 0, billable_hours: 0, nonbillable_hours: 0 });
  await submit(document);
  await waitFor(() => document.getElementById('report-empty').hidden === false, {
    message: 'the empty state to render',
  });
  assert.equal(document.getElementById('report-table').hidden, true);
  assert.match(document.getElementById('report-chart').textContent, /No hours in this period/);
  assert.equal(document.getElementById('report-empty').textContent,
    'No time recorded in this period for this grouping.');
  dom.window.close();
});

test('the unbilled report lists hours and billable amount per currency', async () => {
  const { dom, document, rp } = setup();
  const requested = [];
  rp.api.get = async (path) => { requested.push(path); return unbilledFixture(); };

  rp.selectReport('unbilled');
  document.getElementById('report-from').value = '2026-10-01';
  document.getElementById('report-to').value = '2026-11-30';
  document.getElementById('report-filter-group').value = 'project';
  await rp.runReport();
  await waitFor(() => document.querySelectorAll('#report-table tbody tr').length === 2, {
    message: 'the unbilled table to render',
  });

  const call = requested.find((path) => path.startsWith('/reports/unbilled?'));
  assert.match(call, /group=project/, 'the grouping reaches the query');
  assert.equal(document.getElementById('report-chart-section').hidden, true,
    'the unbilled report leads with the exact table, not the monthly chart');
  assert.deepEqual(
    [...document.querySelectorAll('#report-table-head th')].map((th) => th.textContent),
    ['Group', 'Currency', 'Hours', 'Billable amount'],
  );
  const body = document.querySelector('#report-table tbody');
  assert.equal(body.rows[0].cells[0].textContent, 'TatuTime / P1');
  assert.equal(body.rows[0].cells[1].textContent, 'EUR');
  assert.equal(body.rows[0].cells[2].textContent, '2.00');
  assert.equal(body.rows[0].cells[3].textContent, '120.00');
  assert.deepEqual(
    [...document.querySelectorAll('#report-table tfoot td')].map((td) => td.textContent),
    ['', '3.00', 'EUR 120.00 \u00b7 USD 90.00'],
    'the footer keeps each currency separate',
  );
  assert.equal(document.getElementById('report-total').textContent,
    '3.00 h unbilled \u00b7 EUR 120.00 \u00b7 USD 90.00');
  assert.equal(document.getElementById('report-empty').hidden, true);

  // Returning to the monthly report restores its chart section.
  rp.api.get = async () => fixture();
  rp.selectReport('time-by-month');
  await rp.runReport();
  await waitFor(() => document.getElementById('report-chart-section').hidden === false, {
    message: 'the monthly chart section to return',
  });
  dom.window.close();
});

test('a slow response never paints over the report the user switched to', async () => {
  // #507: two runs raced and the later *completion* won, so the panel could
  // show one report's table under another report's name (and a third report's
  // CSV link). The guard makes the last *request* the one that renders.
  const { dom, document, rp } = setup();
  const pending = [];
  rp.api.get = (path) => new Promise((resolve) => pending.push({ path, resolve }));

  document.getElementById('report-from').value = '2026-10-01';
  document.getElementById('report-to').value = '2026-11-30';
  const slow = rp.runReport();
  await waitFor(() => pending.length === 1, { message: 'the monthly request to start' });

  // Switch reports before the monthly response arrives.
  rp.selectReport('unbilled');
  const fast = rp.runReport();
  await waitFor(() => pending.length === 2, { message: 'the unbilled request to start' });

  pending[1].resolve(unbilledFixture());
  await fast;
  await waitFor(() => document.querySelectorAll('#report-table tbody tr').length === 2, {
    message: 'the unbilled rows to render',
  });
  const unbilledHeader = [...document.querySelectorAll('#report-table-head th')].map((th) => th.textContent);

  // The abandoned monthly response lands last: it must paint nothing.
  pending[0].resolve(fixture());
  await slow;
  await yieldToEventLoop();

  assert.deepEqual(
    [...document.querySelectorAll('#report-table-head th')].map((th) => th.textContent),
    unbilledHeader,
    'the abandoned monthly payload must not replace the unbilled table',
  );
  assert.equal(document.querySelector('#report-table tbody tr th').textContent, 'TatuTime / P1');
  assert.equal(document.getElementById('report-total').textContent,
    '3.00 h unbilled \u00b7 EUR 120.00 \u00b7 USD 90.00');
  assert.equal(document.getElementById('csv-link').hidden, true,
    'the abandoned monthly link must not appear over the unbilled report');
  assert.doesNotMatch(document.getElementById('live-region').textContent, /Time by month/,
    'a stale response is never announced');
  dom.window.close();
});

test('more than eight groups collapse into Other on the chart, never in the table', async () => {
  const { dom, document, rp } = setup();
  const rows = Array.from({ length: 10 }, (_, i) => ({
    key: `c${i}`, label: `Group ${i}`, hours: 1, entries: 1,
    months: [
      { month: '2026-10', hours: 1 },
      { month: '2026-11', hours: 0 },
    ],
  }));
  rp.api.get = async () => fixture({ rows, total_hours: 10, billable_hours: 10, nonbillable_hours: 0 });
  await submit(document);
  await waitFor(() => document.querySelectorAll('#report-table tbody tr').length === 10, {
    message: 'all rows to render in the table',
  });
  assert.equal(document.querySelectorAll('#report-legend .report-legend-item').length, 9,
    'the top eight plus Other');
  assert.match(document.querySelectorAll('#report-legend .report-legend-item')[8].textContent,
    /Other \(2 groups\)/);
  assert.equal(document.querySelectorAll('#report-legend .report-swatch')[8].className,
    'report-swatch series-other', 'the remainder stays neutral, not another series colour');
  assert.match(document.getElementById('report-chart-note').textContent,
    /top 8 groups; 2 more/);
  dom.window.close();
});

test('a report is a registry entry: the shell renders a new one without code changes', async () => {
  const { dom, document, rp } = setup();
  rp.REPORTS.dummy = {
    label: 'Dummy report',
    filters: [{ id: 'mode', label: 'Mode', value: 'a', options: [{ value: 'a', text: 'A' }] }],
    async load() { return { marker: 'loaded' }; },
    render(data) { document.getElementById('report-chart-title').textContent = `Dummy ${data.marker}`; },
  };
  rp.initReports();
  assert.deepEqual(
    [...document.querySelectorAll('#report-links .report-link')].map((b) => b.textContent),
    ['Time by month', 'Unbilled time', 'Dummy report'],
  );
  document.getElementById('report-from').value = '2026-10-01';
  document.getElementById('report-to').value = '2026-11-30';
  rp.selectReport('dummy');
  assert.equal(
    [...document.querySelectorAll('#report-links .report-link')]
      .find((b) => b.textContent === 'Dummy report').getAttribute('aria-current'),
    'page',
    'selecting a report marks its rail entry',
  );
  await rp.runReport();
  await waitFor(() => document.getElementById('report-chart-title').textContent === 'Dummy loaded', {
    message: 'the registry report to load and render',
  });
  assert.equal(document.getElementById('report-filter-mode').value, 'a',
    'the new report receives its declared filter control');
  dom.window.close();
});

// ------------------------------------------------------------ #637 ---

test('members never see the admin-only receivables report (#637)', async () => {
  const { dom, document, rp } = setup();
  // jsdom's default is a member: state.isAdmin === false.
  assert.deepEqual(
    [...document.querySelectorAll('#report-links .report-link')].map((b) => b.textContent),
    ['Time by month', 'Unbilled time'],
    'the rail offers no link whose load could only 403',
  );
  // A deep link to /reports/receivables resolves through selectReport(): it
  // must refuse and fall back to the first report the member can see, so the
  // panel never blanks on an admin-only payload.
  assert.equal(rp.selectReport('receivables'), false,
    'selecting an admin-only report as a member is refused');
  assert.equal(rp.activeReportKey(), 'time-by-month',
    'the fallback is the first visible report');
  assert.equal(
    document.querySelector('#report-links .report-link').getAttribute('aria-current'),
    'page', 'the fallback report is marked as current');
  dom.window.close();
});

test('the receivables report ages outstanding balances for admins (#637)', async () => {
  const { dom, document, rp } = setup();
  rp.state.isAdmin = true;
  rp.initReports();
  assert.deepEqual(
    [...document.querySelectorAll('#report-links .report-link')].map((b) => b.textContent),
    ['Time by month', 'Unbilled time', 'Receivables',
      'Project profitability', 'Profitability', 'Budgets', 'Invoice report'],
    'the rail grows the admin-only report',
  );

  const requested = [];
  rp.api.get = async (path) => { requested.push(path); return receivablesFixture(); };

  rp.selectReport('receivables');
  assert.equal(rp.activeReportKey(), 'receivables');
  // An aging report answers "right now": the shared From/To controls hide and
  // lose `required` (a hidden required date input would block Run in Chromium).
  assert.equal(document.getElementById('report-from-field').hidden, true);
  assert.equal(document.getElementById('report-to-field').hidden, true);
  assert.equal(document.getElementById('report-from').required, false);
  assert.equal(document.getElementById('report-to').required, false);

  await rp.runReport();
  await waitFor(() => document.querySelectorAll('#report-table tbody tr').length === 2, {
    message: 'the aging table to render',
  });

  assert.deepEqual(requested, ['/reports/receivables'],
    'the load is a plain GET with no range parameters');
  assert.equal(document.getElementById('csv-link').hidden, true,
    'the aging report has no CSV export');
  assert.equal(document.getElementById('report-chart-section').hidden, true,
    'the aging matrix leads, not the monthly chart');

  assert.deepEqual(
    [...document.querySelectorAll('#report-table-head th')].map((th) => th.textContent),
    ['Customer', 'Currency', 'Not due', '1\u201330 days', '31\u201360 days',
      '61\u201390 days', '90+ days', 'No due date', 'Outstanding', 'Invoices', 'Oldest due'],
  );
  const body = document.querySelector('#report-table tbody');
  assert.equal(body.rows[0].cells[0].textContent, 'Late Co');
  assert.equal(body.rows[0].cells[1].textContent, 'EUR');
  assert.equal(body.rows[0].cells[2].textContent, '\u2014', 'an empty bucket reads as a dash');
  assert.equal(body.rows[0].cells[3].textContent, '50.00');
  assert.equal(body.rows[0].cells[4].textContent, '50.00');
  assert.equal(body.rows[0].cells[7].textContent, '20.00');
  assert.equal(body.rows[0].cells[8].textContent, '170.00');
  assert.equal(body.rows[0].cells[9].textContent, '4');
  assert.equal(body.rows[0].cells[10].textContent, '2026-09-15');
  assert.equal(body.rows[1].cells[0].textContent, 'Upfront Co');
  assert.equal(body.rows[1].cells[2].textContent, '100.00', 'not-due balances still count');

  // The footer total stays per currency (#186) and sits under Outstanding.
  const footCells = [...document.querySelectorAll('#report-table tfoot td')].map((td) => td.textContent);
  assert.equal(footCells[7], 'EUR 170.00 \u00b7 USD 100.00');
  assert.equal(footCells.filter((text) => text !== '').length, 1,
    'only the Outstanding cell carries the total');
  assert.equal(document.getElementById('report-total').textContent,
    'As of 2026-12-15 \u00b7 EUR 170.00 \u00b7 USD 100.00 outstanding');
  assert.equal(document.getElementById('report-empty').hidden, true);

  // The drill-down: most overdue first, the undated invoice last with dashes
  // where a day count would be a fabrication.
  assert.equal(document.getElementById('report-invoices-section').hidden, false);
  const invoices = document.querySelector('#report-invoices-table tbody');
  assert.equal(invoices.rows.length, 5);
  assert.deepEqual(
    [...document.querySelectorAll('#report-invoices-head th')].map((th) => th.textContent),
    ['Invoice', 'Customer', 'Currency', 'Issued', 'Due', 'Days overdue', 'Balance', 'Bucket'],
  );
  assert.equal(invoices.rows[0].cells[0].textContent, 'INV-0002');
  assert.equal(invoices.rows[0].cells[5].textContent, '91');
  assert.equal(invoices.rows[0].cells[7].textContent, '90+ days');
  assert.equal(invoices.rows[3].cells[0].textContent, 'INV-0003');
  assert.equal(invoices.rows[3].cells[5].textContent, '0');
  assert.equal(invoices.rows[3].cells[7].textContent, 'Not due');
  assert.equal(invoices.rows[4].cells[0].textContent, 'INV-0004');
  assert.equal(invoices.rows[4].cells[4].textContent, '\u2014', 'an undated invoice has no due date');
  assert.equal(invoices.rows[4].cells[5].textContent, '\u2014', 'nor a day count');
  assert.equal(invoices.rows[4].cells[7].textContent, 'No due date');

  // The announcement is money-only: no fabricated "0.00 hours".
  assert.match(document.getElementById('live-region').textContent,
    /^Receivables: 2 rows, EUR 170\.00 \u00b7 USD 100\.00 outstanding\.$/);

  // Switching back restores the range fields and hides the drill-down.
  rp.api.get = async () => fixture();
  document.getElementById('report-from').value = '2026-10-01';
  document.getElementById('report-to').value = '2026-11-30';
  rp.selectReport('time-by-month');
  assert.equal(document.getElementById('report-from-field').hidden, false);
  assert.equal(document.getElementById('report-from').required, true);
  await rp.runReport();
  await waitFor(() => document.getElementById('report-chart-section').hidden === false, {
    message: 'the monthly chart section to return',
  });
  assert.equal(document.getElementById('report-invoices-section').hidden, true,
    'the drill-down belongs to the receivables report only');
  dom.window.close();
});

test('an empty receivables payload says so and hides every table (#637)', async () => {
  const { dom, document, rp } = setup();
  rp.state.isAdmin = true;
  rp.initReports();
  rp.api.get = async () => receivablesFixture({ rows: [], invoices: [], totals: [] });
  rp.selectReport('receivables');
  await rp.runReport();
  await waitFor(() => document.getElementById('report-empty').hidden === false, {
    message: 'the empty state to render',
  });
  assert.equal(document.getElementById('report-empty').textContent,
    'No outstanding invoices as of 2026-12-15.');
  assert.equal(document.getElementById('report-table').hidden, true);
  assert.equal(document.getElementById('report-invoices-section').hidden, true);
  assert.equal(document.getElementById('report-total').textContent, 'As of 2026-12-15');
  dom.window.close();
});

// ------------------------------------------------- #638 admin money reports --

const adminLabels = ['Time by month', 'Unbilled time', 'Receivables',
  'Project profitability', 'Profitability', 'Budgets', 'Invoice report'];

const projectProfitFixture = (overrides = {}) => ({
  rows: [
    {
      customer_id: 'c1', customer: 'TatuTime', project_code: 'P1', project: 'P1 (Main)',
      currency: 'EUR', revenue_minor: 17000, cost_minor: 9000, margin_minor: 8000,
      hours_hundredths: 200, effective_rate_minor: 8500,
    },
    {
      customer_id: 'c1', customer: 'TatuTime', project_code: null, project: 'Unassigned',
      currency: 'EUR', revenue_minor: 5000, cost_minor: 0, margin_minor: 5000,
      hours_hundredths: 0, effective_rate_minor: null,
    },
  ],
  ...overrides,
});

test('#638: the management reports are admin-only in the rail', async () => {
  const { dom, document, rp } = setup();
  const labels = () => [...document.querySelectorAll('#report-links .report-link')]
    .map((b) => b.textContent);

  // Members never see the admin tier, and a deep link into one falls back
  // to the first visible report instead of fetching a tier they cannot read.
  assert.deepEqual(labels(), ['Time by month', 'Unbilled time']);
  assert.equal(rp.selectReport('profitability'), false,
    'a member selecting an admin report is refused');
  assert.equal(rp.selectReport('projects'), false);
  assert.equal(document.querySelector('#report-links .report-link[aria-current="page"]').textContent,
    'Time by month', 'the fallback marks the first visible report');

  // The admin session sees all six, in registry order.
  rp.state.isAdmin = true;
  rp.initReports();
  assert.deepEqual(labels(), adminLabels);
  assert.equal(rp.selectReport('projects'), true,
    'the admin can select the new report');
  assert.equal(document.querySelector('#report-links .report-link[aria-current="page"]').textContent,
    'Project profitability');
  dom.window.close();
});

test('#638: project profitability leads with the exact table and per-currency totals', async () => {
  const { dom, document, rp } = setup();
  const requested = [];
  rp.api.get = async (path) => { requested.push(path); return projectProfitFixture(); };
  rp.state.isAdmin = true;
  rp.initReports();
  rp.selectReport('projects');
  document.getElementById('report-from').value = '2026-10-01';
  document.getElementById('report-to').value = '2026-11-30';
  await rp.runReport();
  await waitFor(() => document.querySelectorAll('#report-table tbody tr').length === 2, {
    message: 'the project rows to render',
  });

  assert.deepEqual(requested, ['/reports/projects?from=2026-10-01&to=2026-11-30']);
  assert.equal(document.getElementById('report-chart-section').hidden, true,
    'the money report leads with the table, not the monthly chart');
  assert.deepEqual(
    [...document.querySelectorAll('#report-table-head th')].map((th) => th.textContent),
    ['Customer', 'Project', 'Currency', 'Revenue', 'Cost', 'Margin', 'Hours', 'Effective rate'],
  );
  const body = document.querySelector('#report-table tbody');
  assert.equal(body.rows[0].cells[0].textContent, 'TatuTime');
  assert.equal(body.rows[0].cells[1].textContent, 'P1 (Main)');
  assert.equal(body.rows[0].cells[3].textContent, '170.00');
  assert.equal(body.rows[0].cells[6].textContent, '2.00');
  assert.equal(body.rows[0].cells[7].textContent, '85.00');
  assert.equal(body.rows[1].cells[1].textContent, 'Unassigned');
  assert.equal(body.rows[1].cells[7].textContent, '\u2014',
    'zero hours has no realized rate, not a zero one');
  assert.deepEqual(
    [...document.querySelectorAll('#report-table tfoot td')].map((td) => td.textContent),
    ['', '', 'EUR 220.00', 'EUR 90.00', 'EUR 130.00', '2.00', '\u2014'],
    'the footer totals stay in one currency per fragment',
  );
  assert.equal(document.getElementById('report-total').textContent, 'EUR 220.00');
  // A money report has no total_hours: the announcement must not claim hours.
  assert.match(document.getElementById('live-region').textContent,
    /Project profitability: 2 rows\.$/);
  dom.window.close();
});

test('#638: budgets owns no date range and renders lifetime burn', async () => {
  const { dom, document, rp } = setup();
  const requested = [];
  rp.api.get = async (path) => {
    requested.push(path);
    return {
      rows: [
        {
          customer: 'TatuTime', project: 'P1', currency: 'EUR',
          budget_hours: 100, burn_hours: 120.5, hours_pct: 121,
          budget_amount_minor: 600000, burn_amount_minor: 723000, amount_pct: 121,
          over: true,
        },
        {
          customer: 'Globex', project: 'G1', currency: 'USD',
          budget_hours: 20, burn_hours: 6.25, hours_pct: 31,
          budget_amount_minor: 100000, burn_amount_minor: 31250, amount_pct: 31,
          over: false,
        },
      ],
    };
  };
  rp.state.isAdmin = true;
  rp.initReports();
  rp.selectReport('budgets');

  // The shared From/To controls hide for a noRange report...
  const fromField = document.getElementById('report-from').closest('.filter-field');
  const toField = document.getElementById('report-to').closest('.filter-field');
  assert.equal(fromField.hidden, true, 'From is hidden for a lifetime report');
  assert.equal(toField.hidden, true, 'To is hidden for a lifetime report');
  // ...and the form still runs without bounds.
  await rp.runReport();
  await waitFor(() => document.querySelectorAll('#report-table tbody tr').length === 2, {
    message: 'the budget rows to render',
  });
  assert.deepEqual(requested, ['/reports/budgets'], 'no bounds reach the budgets call');
  const cells = [...document.querySelector('#report-table tbody tr').cells]
    .map((cell) => cell.textContent);
  assert.deepEqual(cells, ['TatuTime', 'P1', 'EUR', '100.00', '120.50', '121%',
    '6000.00', '7230.00', '121%', 'Yes']);
  assert.equal(document.getElementById('report-total').textContent,
    'EUR 7230.00 burned \u00b7 USD 312.50 burned');

  // The footer totals the burn straight off the rows: decimal `burn_hours`
  // (not hundredths) per currency, and minor amounts — regression #638 review:
  // a totals helper that guessed the wrong column rendered "EUR 0.00" forever.
  const foot = [...document.querySelectorAll('#report-table tfoot td')]
    .map((td) => td.textContent);
  assert.equal(foot[3], 'EUR 120.50 \u00b7 USD 6.25',
    'the burn-hours footer sums row.burn_hours per currency');
  assert.equal(foot[6], 'EUR 7230.00 \u00b7 USD 312.50',
    'the burn-amount footer keeps each currency separate');

  // Coming back to a ranged report restores the bounds.
  rp.selectReport('time-by-month');
  assert.equal(fromField.hidden, false, 'From returns with the monthly report');
  assert.equal(toField.hidden, false);
  dom.window.close();
});

test('#638: profitability and the invoice report render their own tables', async () => {
  const { dom, document, rp } = setup();
  const requested = [];
  rp.api.get = async (path) => {
    requested.push(path);
    if (path.startsWith('/reports/profitability')) {
      return {
        rows: [{
          customer_id: 'c1', label: 'TatuTime', currency: 'EUR',
          revenue_minor: 17000, cost_minor: 9000, margin_minor: 8000,
        }],
      };
    }
    return {
      rows: [{
        customer_id: 'c1', label: 'TatuTime', currency: 'EUR',
        revenue_minor: 17000, invoices: 2, paid_minor: 10000, balance_minor: 7000,
      }],
      draft: 0, issued: 2, paid: 1, overdue: 1,
      revenue_by_currency: { EUR: 17000 }, partly_paid: 1, written_off: 0,
    };
  };
  rp.state.isAdmin = true;
  rp.initReports();
  document.getElementById('report-from').value = '2026-10-01';
  document.getElementById('report-to').value = '2026-11-30';

  rp.selectReport('profitability');
  await rp.runReport();
  await waitFor(() => document.querySelectorAll('#report-table tbody tr').length === 1, {
    message: 'the profitability row to render',
  });
  assert.deepEqual(
    [...document.querySelectorAll('#report-table-head th')].map((th) => th.textContent),
    ['Customer', 'Currency', 'Revenue', 'Cost', 'Margin'],
  );
  assert.deepEqual(
    [...document.querySelector('#report-table tbody tr').cells].map((c) => c.textContent),
    ['TatuTime', 'EUR', '170.00', '90.00', '80.00'],
  );

  rp.selectReport('invoices');
  await rp.runReport();
  await waitFor(() => requested.some((p) => p.startsWith('/invoices/report?')), {
    message: 'the invoice report to load',
  });
  assert.equal(document.getElementById('report-chart-section').hidden, true);
  assert.deepEqual(
    [...document.querySelector('#report-table tbody tr').cells].map((c) => c.textContent),
    ['TatuTime', 'EUR', '170.00', '2', '100.00', '70.00'],
  );
  assert.match(document.getElementById('report-total').textContent,
    /EUR 170\.00 \u00b7 2 issued \u00b7 1 paid \u00b7 0 draft \u00b7 1 overdue/);
  dom.window.close();
});
