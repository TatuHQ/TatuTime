// reports.js — the Reports section and its report registry.
//
// Every report follows one interface so a new report is an entry here plus a
// render function, never a new view or a fork of the filter plumbing:
//
//   key      stable value in REPORTS (the picker option value)
//   label    what the picker and announcements call it
//   filters  extra controls rendered into the shared filter row
//   load     (range, values) -> JSON from the API
//   render   (data, range, values) -> chart + table
//   csv      optional (range, values) -> export URL for the shared link
//
// The range (From/To) and the rail's report list belong to the shell; a report
// owns only what is genuinely different about it.
import { API_BASE, api } from './api.js';
import { $, announce, el, formatMoney, panelRefresh } from './dom.js';
import { createSeqGuard } from './seq.js';
import { state } from './state.js';
import { MONTH_NAMES } from './timesheet.js';

const SERIES_LIMIT = 8;
const CHART_HEIGHT = 170; // px, the tallest stacked column

const monthLabel = (month) => {
  const [year, number] = String(month).split('-');
  const index = Number(number) - 1;
  return `${MONTH_NAMES[index] || number} ${year}`;
};

const hours = (value) => (Math.round(Number(value || 0) * 100) / 100).toFixed(2);

const groupLabel = (group) => ({
  customer: 'Customer',
  project: 'Project',
  task: 'Task',
})[group] || group;

// Palette classes are 1-based (series-1 … series-8); the combined "Other"
// series stays neutral so it reads as a remainder rather than another customer.
const seriesClass = (row, index) =>
  row.key === '__other__' ? 'series-other' : `series-${index + 1}`;

// ------------------------------------------------------------ time by month --

/// One row per group and one cell per month. Values are already ordered by
/// total hours (the API does that), so the chart's stacking order is stable.
export const REPORTS = {
  'time-by-month': {
    label: 'Time by month',
    icon: 'history',
    filters: [
      {
        id: 'group',
        label: 'Group by',
        value: 'customer',
        options: [
          { value: 'customer', text: 'Customer' },
          { value: 'project', text: 'Project' },
          { value: 'task', text: 'Task' },
        ],
      },
      {
        id: 'billable',
        label: 'Work',
        value: '',
        options: [
          { value: '', text: 'All' },
          { value: 'true', text: 'Billable' },
          { value: 'false', text: 'Non-billable' },
        ],
      },
    ],
    async load({ from, to }, values) {
      const params = new URLSearchParams({ from, to, group: values.group });
      if (values.billable) params.set('billable', values.billable);
      return api.get(`/reports/monthly?${params.toString()}`);
    },
    csv({ from, to }) {
      return `${API_BASE}/reports/export.csv?from=${encodeURIComponent(from)}&to=${encodeURIComponent(to)}`;
    },
    render: renderTimeByMonth,
  },
  unbilled: {
    label: 'Unbilled time',
    icon: 'credit-card',
    amountLabel: 'unbilled',
    filters: [
      {
        id: 'group',
        label: 'Group by',
        value: 'customer',
        options: [
          { value: 'customer', text: 'Customer' },
          { value: 'project', text: 'Project' },
          { value: 'task', text: 'Task' },
        ],
      },
    ],
    async load({ from, to }, values) {
      const params = new URLSearchParams({ from, to, group: values.group });
      return api.get(`/reports/unbilled?${params.toString()}`);
    },
    render: renderUnbilled,
  },
  // Receivables (#637): what is outstanding per customer, aged by due date.
  // Admin-only — the API route sits behind the admin tier — and an aging
  // report answers "what is outstanding right now", so it carries no From/To
  // range: `noRange` hides the shared controls and skips their validation.
  receivables: {
    label: 'Receivables',
    icon: 'contact',
    adminOnly: true,
    noRange: true,
    amountLabel: 'outstanding',
    async load() {
      return api.get('/reports/receivables');
    },
    render: renderReceivables,
  },
  // #638: the admin-tier management reports. `adminOnly` hides them from
  // members (the API is admin-tier too: a member's deep link falls back to
  // the first visible report); `noRange` reports own no From/To bounds. The
  // vendored icon subset has no money/chart glyph, so they take the rail's
  // `file` fallback rather than inventing a class that never renders.
  projects: {
    label: 'Project profitability',
    adminOnly: true,
    async load({ from, to }) {
      const params = new URLSearchParams({ from, to });
      return api.get(`/reports/projects?${params.toString()}`);
    },
    render: renderProjectProfit,
  },
  profitability: {
    label: 'Profitability',
    adminOnly: true,
    async load({ from, to }) {
      const params = new URLSearchParams({ from, to });
      return api.get(`/reports/profitability?${params.toString()}`);
    },
    render: renderProfitability,
  },
  budgets: {
    label: 'Budgets',
    adminOnly: true,
    noRange: true,
    async load() {
      return api.get('/reports/budgets');
    },
    render: renderBudgets,
  },
  invoices: {
    label: 'Invoice report',
    adminOnly: true,
    async load({ from, to }) {
      const params = new URLSearchParams({ from, to });
      return api.get(`/invoices/report?${params.toString()}`);
    },
    render: renderInvoiceReport,
  },
};

// --------------------------------------------------------------- filter row --

/// Render one report's own filter controls. They live inside the shared
/// `.filter-row`, so a future report's fields line up with From/To without any
/// extra layout code.
function renderFilters(report) {
  const host = $('report-filters');
  host.replaceChildren();
  for (const field of report.filters || []) {
    const id = `report-filter-${field.id}`;
    const select = el('select', { attrs: { id } });
    for (const option of field.options) {
      select.appendChild(el('option', { value: option.value, text: option.text }));
    }
    select.value = field.value ?? field.options[0]?.value ?? '';
    host.appendChild(el('div', { cls: 'filter-field' }, [
      el('label', { text: field.label, attrs: { for: id } }),
      select,
    ]));
  }
}

/// The current values of a report's own controls, keyed by descriptor id.
function filterValues(report) {
  const values = {};
  for (const field of report.filters || []) {
    const select = $(`report-filter-${field.id}`);
    values[field.id] = select ? select.value : (field.value ?? '');
  }
  return values;
}

// The selected report is this module's own state: the Reports section tab is
// static, while the report list beneath it in the rail is built from REPORTS
// and the URL (`/reports/<key>`) resolves back through selectReport().
let activeKey = null;

// An admin-only report (receivables, #637) is invisible to members: the API
// refuses them, so the rail must not offer a link that can only fail and a
// deep link must fall back to the first report they can see.
function reportVisible(report) {
  return !(report.adminOnly && !state.isAdmin);
}

function firstVisibleReportKey() {
  return Object.keys(REPORTS).find((key) => reportVisible(REPORTS[key]))
    ?? Object.keys(REPORTS)[0];
}

export function activeReportKey() {
  const report = REPORTS[activeKey];
  return report && reportVisible(report) ? activeKey : firstVisibleReportKey();
}

function activeReport() {
  return REPORTS[activeReportKey()];
}

/// Select a report by registry key. Unknown keys — and keys the current user
/// may not see — fall back to the first visible report so a stale bookmark or
/// a member deep link never leaves the section blank (and never selects a
/// report whose load would 403). Selecting renders that report's controls;
/// running is the caller's job (`refreshPanel` on the Reports tab, or a report
/// link's click).
export function selectReport(key) {
  const known = !!REPORTS[key] && reportVisible(REPORTS[key]);
  activeKey = known ? key : firstVisibleReportKey();
  // Mark the chosen report; the tab router clears the marker again when the
  // user leaves the Reports section (see `activate` in route.js).
  setReportCurrent(true);
  renderFilters(activeReport());
  syncRangeVisibility();
  return known;
}

/// The rail's report list marks the selected report with `aria-current`. That
/// is a location marker, not a stored preference: it is only truthful while the
/// Reports section itself is the selected view, so the tab router calls this
/// with `false` when the user moves to any other section and `true` when they
/// come back.
export function setReportCurrent(current) {
  for (const link of document.querySelectorAll('#report-links .report-link')) {
    if (current && link.dataset.report === activeKey) link.setAttribute('aria-current', 'page');
    else link.removeAttribute('aria-current');
  }
}

function range() {
  return { from: $('report-from').value, to: $('report-to').value };
}

// A no-range report (Receivables, Budgets) hides the shared From/To controls.
// Their inputs also lose `required`: a hidden required date input still blocks
// form submission in Chromium, which would make the Run button dead.
function syncRangeVisibility() {
  const noRange = !!activeReport().noRange;
  for (const id of ['report-from-field', 'report-to-field']) {
    const field = $(id);
    if (field) field.hidden = noRange;
  }
  for (const id of ['report-from', 'report-to']) {
    const input = $(id);
    if (input) input.required = !noRange;
  }
}

// ---------------------------------------------------------------- rendering --

/// Draws a stacked monthly chart: one column per month, one segment per group.
/// The segment heights are computed from the same hours the table shows. The
/// chart is `role="img"` with a month-by-month accessible name; the table below
/// carries the exact values, so the bars never need to be read individually.
function drawMonthlyChart(data, shown, months) {
  const chart = $('report-chart');
  chart.textContent = '';
  $('report-legend').replaceChildren();
  const totals = months.map((_, m) => shown.reduce((sum, row) => sum + (row.months[m]?.hours || 0), 0));
  const max = Math.max(...totals, 1);
  const labels = [];
  months.forEach((month, m) => {
    const total = totals[m];
    labels.push(`${monthLabel(month)}: ${hours(total)} hours`);
    const bars = el('div', { cls: 'report-bars' });
    for (const [index, row] of shown.entries()) {
      const value = row.months[m]?.hours || 0;
      if (value <= 0) continue;
      bars.appendChild(el('span', {
        cls: `report-bar ${seriesClass(row, index)}`,
        style: `height:${Math.max(2, Math.round((value / max) * CHART_HEIGHT))}px`,
        attrs: {
          title: `${monthLabel(month)} \u2014 ${row.label}: ${hours(value)} hours`,
        },
      }));
    }
    if (bars.childNodes.length === 0) {
      bars.appendChild(el('span', {
        cls: 'report-bar-zero',
        attrs: { title: `${monthLabel(month)}: no hours` },
      }));
    }
    chart.appendChild(el('div', { cls: 'report-month-col' }, [
      bars,
      el('span', { cls: 'report-month-label', text: monthLabel(month) }),
    ]));
  });
  chart.setAttribute(
    'aria-label',
    `Monthly hours by ${groupLabel(data.group)}. ${labels.join('; ')}. Exact values are in the table below.`,
  );

  const legend = $('report-legend');
  for (const [index, row] of shown.entries()) {
    legend.appendChild(el('span', { cls: 'report-legend-item' }, [
      el('span', { cls: `report-swatch ${seriesClass(row, index)}`, attrs: { 'aria-hidden': 'true' } }),
      el('span', { text: row.label }),
      el('span', { cls: 'report-legend-total', text: `${hours(row.hours)} h` }),
    ]));
  }
}

/// Top groups stay individually coloured; the remainder becomes one "Other"
/// series so a large customer list cannot turn the chart into confetti. The
/// table below still lists every row.
function chartSeries(data) {
  if (data.rows.length <= SERIES_LIMIT) return { shown: data.rows, other: 0 };
  const shown = data.rows.slice(0, SERIES_LIMIT);
  const rest = data.rows.slice(SERIES_LIMIT);
  const other = rest.reduce((sum, row) => sum + row.hours, 0);
  shown.push({
    key: '__other__',
    label: `Other (${rest.length} groups)`,
    hours: other,
    months: data.months.map((month) => ({
      month,
      hours: rest.reduce((sum, row) => sum + (row.months.find((cell) => cell.month === month)?.hours || 0), 0),
    })),
  });
  return { shown, other: rest.length };
}

function renderTable(data) {
  const table = $('report-table');
  const head = $('report-table-head');
  const body = table.querySelector('tbody');
  const foot = table.querySelector('tfoot');
  head.replaceChildren();
  body.replaceChildren();
  foot.replaceChildren();
  head.appendChild(el('th', { attrs: { scope: 'col' }, text: 'Group' }));
  for (const month of data.months) {
    head.appendChild(el('th', { cls: 'num', attrs: { scope: 'col' }, text: monthLabel(month) }));
  }
  head.appendChild(el('th', { cls: 'num', attrs: { scope: 'col' }, text: 'Total' }));

  for (const row of data.rows) {
    body.appendChild(el('tr', {}, [
      el('th', { attrs: { scope: 'row' }, text: row.label }),
      ...data.months.map((month) => {
        const value = row.months.find((cell) => cell.month === month)?.hours || 0;
        return el('td', { cls: 'num', text: value ? hours(value) : '\u2014' });
      }),
      el('td', { cls: 'num', text: hours(row.hours) }),
    ]));
  }

  const totals = data.months.map((month) => data.rows.reduce(
    (sum, row) => sum + (row.months.find((cell) => cell.month === month)?.hours || 0), 0));
  const grand = totals.reduce((sum, value) => sum + value, 0);
  foot.appendChild(el('tr', {}, [
    el('th', { attrs: { scope: 'row' }, text: 'Total' }),
    ...totals.map((value) => el('td', { cls: 'num', text: hours(value) })),
    el('td', { cls: 'num', text: hours(grand) }),
  ]));

  const empty = $('report-empty');
  empty.hidden = data.rows.length !== 0;
  empty.textContent = 'No time recorded in this period for this grouping.';
  table.hidden = data.rows.length === 0;
}

function renderTimeByMonth(data, _range, values) {
  $('report-chart-section').hidden = false;
  $('report-table-title').textContent = 'Monthly detail';
  $('report-table').querySelector('caption').textContent = 'Hours by month';
  const chart = $('report-chart');
  chart.textContent = '';
  $('report-legend').replaceChildren();
  $('report-chart-title').textContent = `Hours by ${data.group}`;
  $('report-chart-subtitle').textContent = `${data.from} to ${data.to}`;
  $('report-total').textContent =
    `${hours(data.total_hours)} h total (billable ${hours(data.billable_hours)} / non-billable ${hours(data.nonbillable_hours)})`;
  renderTable(data);

  const notes = [];
  if (values?.billable) {
    notes.push(`Rows are filtered to ${values.billable === 'true' ? 'billable' : 'non-billable'} work; the header total covers every visible entry.`);
  }
  if (data.rows.length === 0) {
    chart.appendChild(el('p', { cls: 'report-chart-empty', text: 'No hours in this period.' }));
    chart.setAttribute('aria-label', 'No hours in this period.');
    $('report-chart-note').textContent = notes.join(' ');
    return;
  }

  const { shown, other } = chartSeries(data);
  drawMonthlyChart(data, shown, data.months);
  if (other) {
    notes.push(`The chart shows the top ${SERIES_LIMIT} groups; ${other} more are combined in Other. The table lists every group.`);
  }
  $('report-chart-note').textContent = notes.join(' ');
}

// ------------------------------------------------------------ unbilled time --

/// Money totals arrive per currency (#186), so they are rendered as one
/// `CUR amount` fragment each and never summed across currencies.
function moneyTotals(totals) {
  return (totals || [])
    .map((total) => `${total.currency} ${formatMoney(total.amount_minor)}`)
    .join(' \u00b7 ');
}

function renderUnbilledTable(data) {
  const table = $('report-table');
  const head = $('report-table-head');
  const body = table.querySelector('tbody');
  const foot = table.querySelector('tfoot');
  head.replaceChildren();
  body.replaceChildren();
  foot.replaceChildren();
  for (const [label, cls] of [['Group', ''], ['Currency', 'num'], ['Hours', 'num'], ['Billable amount', 'num']]) {
    head.appendChild(el('th', { cls, attrs: { scope: 'col' }, text: label }));
  }

  for (const row of data.rows) {
    body.appendChild(el('tr', {}, [
      el('th', { attrs: { scope: 'row' }, text: row.label }),
      el('td', { cls: 'num', text: row.currency }),
      el('td', { cls: 'num', text: hours(row.hours) }),
      el('td', { cls: 'num', text: formatMoney(row.amount_minor) }),
    ]));
  }

  foot.appendChild(el('tr', {}, [
    el('th', { attrs: { scope: 'row' }, text: 'Total' }),
    el('td', {}),
    el('td', { cls: 'num', text: hours(data.total_hours) }),
    el('td', { cls: 'num', text: moneyTotals(data.totals) || '\u2014' }),
  ]));

  const empty = $('report-empty');
  empty.hidden = data.rows.length !== 0;
  empty.textContent = 'No unbilled time in this period for this grouping.';
  table.hidden = data.rows.length === 0;
}

function renderUnbilled(data, _range, values) {
  // Billable amount is the point of this report, so the table leads: the
  // monthly chart's single-series shape would say less than the exact rows.
  $('report-chart-section').hidden = true;
  $('report-chart-title').textContent = `Unbilled time by ${groupLabel(data.group).toLowerCase()}`;
  $('report-chart-subtitle').textContent = `${data.from} to ${data.to}`;
  $('report-chart-note').textContent = '';
  $('report-table-title').textContent = 'Unbilled detail';
  $('report-table').querySelector('caption').textContent = 'Unbilled time';
  const amounts = moneyTotals(data.totals);
  $('report-total').textContent = amounts
    ? `${hours(data.total_hours)} h unbilled \u00b7 ${amounts}`
    : `${hours(data.total_hours)} h unbilled`;
  renderUnbilledTable(data);
  if (data.rows.length === 0) {
    $('report-chart').textContent = '';
    $('report-legend').replaceChildren();
  }
}

// ------------------------------------------------------------ receivables --

/// The aging buckets in table order, labelled the way the contract names them
/// (#637). The row's bucket fields are `<key>_minor`, so the column order and
/// the drill-down's label map share this one list.
const RECEIVABLES_BUCKETS = [
  ['not_due', 'Not due'],
  ['d1_30', '1\u201330 days'],
  ['d31_60', '31\u201360 days'],
  ['d61_90', '61\u201390 days'],
  ['d90_plus', '90+ days'],
  ['undated', 'No due date'],
];

const bucketLabel = (bucket) =>
  RECEIVABLES_BUCKETS.find(([key]) => key === bucket)?.[1] || bucket;

/// The aging matrix: one row per (customer, currency), one money cell per
/// bucket, then the row's outstanding total. An empty bucket renders as an
/// em-dash — a zero cell would read as "measured zero" where "nothing here"
/// is the truth.
function renderReceivablesTable(data) {
  const table = $('report-table');
  const head = $('report-table-head');
  const body = table.querySelector('tbody');
  const foot = table.querySelector('tfoot');
  head.replaceChildren();
  body.replaceChildren();
  foot.replaceChildren();
  head.appendChild(el('th', { attrs: { scope: 'col' }, text: 'Customer' }));
  head.appendChild(el('th', { cls: 'num', attrs: { scope: 'col' }, text: 'Currency' }));
  for (const [, label] of RECEIVABLES_BUCKETS) {
    head.appendChild(el('th', { cls: 'num', attrs: { scope: 'col' }, text: label }));
  }
  head.appendChild(el('th', { cls: 'num', attrs: { scope: 'col' }, text: 'Outstanding' }));
  head.appendChild(el('th', { cls: 'num', attrs: { scope: 'col' }, text: 'Invoices' }));
  head.appendChild(el('th', { cls: 'num', attrs: { scope: 'col' }, text: 'Oldest due' }));

  for (const row of data.rows) {
    body.appendChild(el('tr', {}, [
      el('th', { attrs: { scope: 'row' }, text: row.label }),
      el('td', { cls: 'num', text: row.currency }),
      ...RECEIVABLES_BUCKETS.map(([key]) => {
        const minor = row[`${key}_minor`];
        return el('td', { cls: 'num', text: minor ? formatMoney(minor) : '\u2014' });
      }),
      el('td', { cls: 'num', text: formatMoney(row.outstanding_minor) }),
      el('td', { cls: 'num', text: String(row.invoice_count) }),
      el('td', { cls: 'num', text: row.oldest_due_date || '\u2014' }),
    ]));
  }

  // The total lives under Outstanding and stays per currency (#186): the
  // buckets are per-customer splits of it, not totals of their own.
  foot.appendChild(el('tr', {}, [
    el('th', { attrs: { scope: 'row' }, text: 'Total' }),
    el('td', {}),
    ...RECEIVABLES_BUCKETS.map(() => el('td', {})),
    el('td', { cls: 'num', text: moneyTotals(data.totals) || '\u2014' }),
    el('td', {}),
    el('td', {}),
  ]));

  const empty = $('report-empty');
  empty.hidden = data.rows.length !== 0;
  empty.textContent = `No outstanding invoices as of ${data.as_of}.`;
  table.hidden = data.rows.length === 0;
}

/// The drill-down: every open invoice behind the matrix, most overdue first
/// (the API's order). Undated invoices have no days-overdue figure, so their
/// cell keeps an em-dash rather than a fabricated zero.
function renderReceivablesInvoices(data) {
  const section = $('report-invoices-section');
  const table = $('report-invoices-table');
  const head = $('report-invoices-head');
  const body = table.querySelector('tbody');
  head.replaceChildren();
  body.replaceChildren();
  for (const [label, cls] of [
    ['Invoice', ''],
    ['Customer', ''],
    ['Currency', 'num'],
    ['Issued', 'num'],
    ['Due', 'num'],
    ['Days overdue', 'num'],
    ['Balance', 'num'],
    ['Bucket', 'num'],
  ]) {
    head.appendChild(el('th', { cls, attrs: { scope: 'col' }, text: label }));
  }
  for (const invoice of data.invoices) {
    body.appendChild(el('tr', {}, [
      el('th', { attrs: { scope: 'row' }, text: invoice.number }),
      el('td', { text: invoice.label }),
      el('td', { cls: 'num', text: invoice.currency }),
      el('td', {
        cls: 'num',
        text: invoice.issued_at ? invoice.issued_at.slice(0, 10) : '\u2014',
      }),
      el('td', { cls: 'num', text: invoice.due_date || '\u2014' }),
      el('td', {
        cls: 'num',
        text: invoice.days_overdue == null ? '\u2014' : String(invoice.days_overdue),
      }),
      el('td', { cls: 'num', text: formatMoney(invoice.balance_minor) }),
      el('td', { cls: 'num', text: bucketLabel(invoice.bucket) }),
    ]));
  }
  const empty = $('report-invoices-empty');
  empty.hidden = data.invoices.length !== 0;
  section.hidden = data.invoices.length === 0;
}

function renderReceivables(data) {
  // The aging matrix leads; the monthly chart has no place here (#637).
  $('report-chart-section').hidden = true;
  $('report-chart-title').textContent = 'Receivables';
  $('report-chart-subtitle').textContent = '';
  $('report-chart-note').textContent = '';
  $('report-table-title').textContent = 'Aging by customer';
  $('report-table').querySelector('caption').textContent = 'Receivables aging by customer';
  const amounts = moneyTotals(data.totals);
  $('report-total').textContent = amounts
    ? `As of ${data.as_of} \u00b7 ${amounts} outstanding`
    : `As of ${data.as_of}`;
  renderReceivablesTable(data);
  renderReceivablesInvoices(data);
  if (data.rows.length === 0) {
    $('report-chart').textContent = '';
    $('report-legend').replaceChildren();
  }
}

// ------------------------------------------------- admin money reports --
//
// The #638 management reports share one shape: no chart (money tables say
// more than bars), one row per grouping, and per-currency totals — cents are
// never summed across currencies (#186), so every total is one
// `CUR amount` fragment per currency.

/// Per-currency aggregation of the money report rows. `fields` names the
/// numeric row fields to total; each one totals the API's `field_minor`
/// columns (`revenue_minor`, `cost_minor`, `margin_minor`). Hours are NOT
/// totalled here: the budgets report carries decimal `burn_hours` per row and
/// sums those itself, and the project report carries `hours_hundredths` and
/// reduces those itself — a shared helper that guessed the unit would sum the
/// wrong column again.
function perCurrencyTotals(rows, fields) {
  const totals = new Map();
  for (const row of rows) {
    let acc = totals.get(row.currency);
    if (!acc) {
      acc = {};
      for (const field of fields) acc[field] = 0;
      totals.set(row.currency, acc);
    }
    for (const field of fields) {
      acc[field] += Number(row[`${field}_minor`] ?? 0);
    }
  }
  return totals;
}

/// One `CUR value` fragment per currency, ` · `-joined — the honest way to
/// show a total that spans currencies. `format` maps the accumulated value.
function currencyFragments(totals, field, format) {
  return [...totals.entries()]
    .map(([currency, acc]) => `${currency} ${format(acc[field])}`)
    .join(' \u00b7 ');
}

const moneyFormat = (minor) => formatMoney(minor);

/// Shared money-table skeleton: `columns` are `[label, numeric]` pairs,
/// `rows` the API rows mapped to cell text in the same order, `foot` the
/// footer cells (or null). The empty state and table visibility follow the
/// unbilled report's pattern.
function renderReportTable(columns, rows, foot, emptyText) {
  const table = $('report-table');
  const head = $('report-table-head');
  const body = table.querySelector('tbody');
  const footRow = table.querySelector('tfoot');
  head.replaceChildren();
  body.replaceChildren();
  footRow.replaceChildren();
  for (const [label, numeric] of columns) {
    head.appendChild(el('th', {
      cls: numeric ? 'num' : '',
      attrs: { scope: 'col' },
      text: label,
    }));
  }
  for (const cells of rows) {
    body.appendChild(el('tr', {}, cells.map(([text, numeric], index) => el(
      index === 0 ? 'th' : 'td',
      { cls: numeric ? 'num' : '', attrs: index === 0 ? { scope: 'row' } : {}, text },
    ))));
  }
  if (foot) {
    footRow.appendChild(el('tr', {}, foot.map(([text, numeric], index) => el(
      index === 0 ? 'th' : 'td',
      { cls: numeric ? 'num' : '', attrs: index === 0 ? { scope: 'row' } : {}, text },
    ))));
  }
  const empty = $('report-empty');
  empty.hidden = rows.length !== 0;
  empty.textContent = emptyText;
  table.hidden = rows.length === 0;
}

/// Hide the monthly chart section and reset its title slots — every money
/// report leads with the exact table, like the unbilled report.
function leadWithTable(title, subtitle) {
  $('report-chart-section').hidden = true;
  $('report-chart-title').textContent = title;
  $('report-chart-subtitle').textContent = subtitle;
  $('report-chart-note').textContent = '';
  $('report-chart').textContent = '';
  $('report-legend').replaceChildren();
}

function renderProjectProfit(data, range) {
  leadWithTable('Project profitability', `${range.from} to ${range.to}`);
  $('report-table-title').textContent = 'Project detail';
  $('report-table').querySelector('caption').textContent = 'Project profitability';
  const rows = data.rows || [];
  const totals = perCurrencyTotals(rows, ['revenue', 'cost', 'margin']);
  $('report-total').textContent = currencyFragments(totals, 'revenue', moneyFormat);
  const totalHours = rows.reduce((sum, row) => sum + (row.hours_hundredths || 0), 0);
  renderReportTable(
    [
      ['Customer', false], ['Project', false], ['Currency', true],
      ['Revenue', true], ['Cost', true], ['Margin', true], ['Hours', true],
      ['Effective rate', true],
    ],
    rows.map((row) => [
      [row.customer, false],
      [row.project || 'Unassigned', false],
      [row.currency, true],
      [formatMoney(row.revenue_minor), true],
      [formatMoney(row.cost_minor), true],
      [formatMoney(row.margin_minor), true],
      [hours(row.hours_hundredths / 100), true],
      [row.effective_rate_minor == null ? '\u2014' : formatMoney(row.effective_rate_minor), true],
    ]),
    rows.length === 0 ? null : [
      ['Total', false], ['', false], ['', true],
      [currencyFragments(totals, 'revenue', moneyFormat), true],
      [currencyFragments(totals, 'cost', moneyFormat), true],
      [currencyFragments(totals, 'margin', moneyFormat), true],
      [totalHours ? hours(totalHours / 100) : '\u2014', true],
      ['\u2014', true],
    ],
    'No project activity in this period.',
  );
}

function renderProfitability(data, range) {
  leadWithTable('Profitability', `${range.from} to ${range.to}`);
  $('report-table-title').textContent = 'Profitability detail';
  $('report-table').querySelector('caption').textContent = 'Profitability by customer and currency';
  const rows = data.rows || [];
  const totals = perCurrencyTotals(rows, ['revenue', 'cost', 'margin']);
  $('report-total').textContent = currencyFragments(totals, 'revenue', moneyFormat);
  renderReportTable(
    [
      ['Customer', false], ['Currency', true],
      ['Revenue', true], ['Cost', true], ['Margin', true],
    ],
    rows.map((row) => [
      [row.label, false],
      [row.currency, true],
      [formatMoney(row.revenue_minor), true],
      [formatMoney(row.cost_minor), true],
      [formatMoney(row.margin_minor), true],
    ]),
    rows.length === 0 ? null : [
      ['Total', false], ['', true],
      [currencyFragments(totals, 'revenue', moneyFormat), true],
      [currencyFragments(totals, 'cost', moneyFormat), true],
      [currencyFragments(totals, 'margin', moneyFormat), true],
    ],
    'No invoices, expenses or billable time in this period.',
  );
}

function renderBudgets(data) {
  // Lifetime totals: no date range, so the subtitle says what the numbers are.
  leadWithTable('Budget burn', 'lifetime totals');
  $('report-table-title').textContent = 'Budget detail';
  $('report-table').querySelector('caption').textContent = 'Budget burn vs budget per project';
  const rows = data.rows || [];
  const pct = (value) => (value == null ? '\u2014' : `${Math.round(value)}%`);
  // Burn totals come straight off the row fields: BudgetRow carries decimal
  // `burn_hours` (not hundredths) and minor-unit amounts — there is no shared
  // money-field shape here, so both totals aggregate per currency directly.
  const burnHours = new Map();
  const burnAmounts = new Map();
  for (const row of rows) {
    burnHours.set(row.currency, (burnHours.get(row.currency) || 0) + Number(row.burn_hours || 0));
    burnAmounts.set(row.currency, (burnAmounts.get(row.currency) || 0) + (row.burn_amount_minor || 0));
  }
  const burnHoursFragments = [...burnHours.entries()]
    .map(([currency, value]) => `${currency} ${hours(value)}`)
    .join(' \u00b7 ');
  const burnAmountFragments = [...burnAmounts.entries()]
    .map(([currency, minor]) => `${currency} ${formatMoney(minor)}`)
    .join(' \u00b7 ');
  $('report-total').textContent = [...burnAmounts.entries()]
    .map(([currency, minor]) => `${currency} ${formatMoney(minor)} burned`)
    .join(' \u00b7 ');
  renderReportTable(
    [
      ['Customer', false], ['Project', false], ['Currency', true],
      ['Budget hours', true], ['Burn hours', true], ['Hours %', true],
      ['Budget amount', true], ['Burn amount', true], ['Amount %', true],
      ['Over', true],
    ],
    rows.map((row) => [
      [row.customer, false],
      [row.project, false],
      [row.currency, true],
      [row.budget_hours == null ? '\u2014' : hours(row.budget_hours), true],
      [hours(row.burn_hours), true],
      [pct(row.hours_pct), true],
      [row.budget_amount_minor == null ? '\u2014' : formatMoney(row.budget_amount_minor), true],
      [formatMoney(row.burn_amount_minor), true],
      [pct(row.amount_pct), true],
      [row.over ? 'Yes' : 'No', true],
    ]),
    rows.length === 0 ? null : [
      ['Total', false], ['', false], ['', true],
      ['\u2014', true],
      [burnHoursFragments, true],
      ['\u2014', true],
      ['\u2014', true],
      [burnAmountFragments, true],
      ['\u2014', true],
      ['', true],
    ],
    'No project has a budget yet. Set one on the project to track its burn.',
  );
}

function renderInvoiceReport(data, range) {
  leadWithTable('Invoice report', `${range.from} to ${range.to}`);
  $('report-table-title').textContent = 'Invoice detail';
  $('report-table').querySelector('caption').textContent = 'Invoice revenue by customer and currency';
  const rows = data.rows || [];
  const revenue = data.revenue_by_currency || {};
  const fragments = Object.entries(revenue)
    .map(([currency, minor]) => `${currency} ${formatMoney(minor)}`)
    .join(' \u00b7 ');
  const counts = `${data.issued} issued \u00b7 ${data.paid} paid \u00b7 ${data.draft} draft \u00b7 ${data.overdue} overdue`;
  $('report-total').textContent = fragments ? `${fragments} \u00b7 ${counts}` : counts;
  const invoiceCount = rows.reduce((sum, row) => sum + (row.invoices || 0), 0);
  renderReportTable(
    [
      ['Customer', false], ['Currency', true], ['Revenue', true],
      ['Invoices', true], ['Paid', true], ['Balance', true],
    ],
    rows.map((row) => [
      [row.label, false],
      [row.currency, true],
      [formatMoney(row.revenue_minor), true],
      [String(row.invoices), true],
      [formatMoney(row.paid_minor ?? 0), true],
      [formatMoney(row.balance_minor ?? 0), true],
    ]),
    rows.length === 0 ? null : [
      ['Total', false], ['', true],
      [fragments || '\u2014', true],
      [String(invoiceCount), true],
      ['', true],
      ['', true],
    ],
    'No invoices in this period.',
  );
}

// --------------------------------------------------------------- the runner --

export async function runReport(evt) {
  evt?.preventDefault();
  return panelRefresh('panel-reports', 'the report', runReportBody).catch(() => { });
}

// Last-call-wins (#507): a slow response must never paint over the report the
// user switched to. `begin()` is taken synchronously, before the first await, so
// the moment a newer run starts the older ticket is dead — even if its payload
// arrives first.
const beginReportRun = createSeqGuard();

async function runReportBody() {
  // The registry key is the report's identity (`REPORTS` itself is keyed by
  // it); the report object carries no key of its own.
  const key = activeReportKey();
  const report = REPORTS[key];
  if (!report) return;
  const bounds = range();
  // A `noRange` report (Receivables, Budgets) answers without From/To
  // bounds; every other report still needs both.
  if (!report.noRange && (!bounds.from || !bounds.to)) return;
  const values = filterValues(report);
  const isCurrent = beginReportRun();
  const data = await report.load(report.noRange ? {} : bounds, values);
  // Stale: a newer report run (or the same one with new filters) owns the
  // panel now. Painting anything here — link, chart, table, total, live
  // region — would describe the wrong report.
  if (!isCurrent() || activeReportKey() !== key) return;
  // The CSV link describes THIS data, so it is assigned only once the payload
  // is known to belong to the report the URL names.
  const csv = $('csv-link');
  if (report.csv) {
    csv.href = report.csv(bounds, values);
    csv.hidden = false;
  } else {
    csv.hidden = true;
  }
  // Every render starts from a clean panel: only the receivables report (#637)
  // owns the invoice drill-down, so every other report hides it here and
  // renderReceivables shows it again when the data belongs to it.
  $('report-invoices-section').hidden = true;
  report.render(data, bounds, values);
  const count = data.rows?.length ?? 0;
  const amounts = moneyTotals(data.totals);
  const extra = amounts ? `, ${amounts} ${report.amountLabel || 'total'}` : '';
  // The hours fragment belongs to the time reports only: money reports
  // have no `total_hours`, and announcing "0.00 hours" for one would be
  // a lie.
  const timePart = typeof data.total_hours === 'number'
    ? `, ${hours(data.total_hours)} hours`
    : '';
  announce(`${report.label}: ${count} row${count === 1 ? '' : 's'}${timePart}${extra}.`);
}

/// Build the report list under the Reports section in the rail and wire the
/// shared form. Every report visible to this user becomes one nested nav
/// action (admin-tier reports are hidden from members, #638); clicking it
/// selects the report and opens the Reports tab, which refreshes through
/// `runReport`. Called once from boot before the router resolves a deep link.
export function initReports() {
  const host = $('report-links');
  host.replaceChildren();
  for (const [key, report] of Object.entries(REPORTS)) {
    // Members never see an admin-only report: the rail offers no link that can only fail.
    if (!reportVisible(report)) continue;
    const link = el('button', {
      type: 'button',
      cls: 'nav-action report-link',
      data: { report: key },
    }, [
      el('i', { cls: `p-icon--${report.icon || 'file'}`, attrs: { 'aria-hidden': 'true' } }),
      el('span', { text: report.label }),
    ]);
    link.addEventListener('click', () => {
      selectReport(key);
      // The Reports tab owns the panel and its refresh; clicking it here keeps
      // the rail selection, page title and URL in step with the report.
      $('tab-reports').click();
    });
    host.appendChild(link);
  }
  // A member must never land on an admin-only report — not from a stale key,
  // not from a deep link: fall back to the first report they can see.
  if (!REPORTS[activeKey] || !reportVisible(REPORTS[activeKey])) {
    activeKey = firstVisibleReportKey();
  }
  selectReport(activeKey);
  const form = $('report-form');
  if (form.dataset.wired !== '1') {
    form.addEventListener('submit', runReport);
    form.dataset.wired = '1';
  }
}
