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

// A no-range report (receivables, #637) hides the shared From/To controls.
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
  // A no-range report (receivables, #637) answers "right now" and never reads
  // the From/To inputs; every other report still needs both bounds.
  if (!report.noRange && (!bounds.from || !bounds.to)) return;
  const values = filterValues(report);
  const isCurrent = beginReportRun();
  const data = await report.load(bounds, values);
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
  // Hours are announced only when the payload carries them: the aging report
  // (#637) is money-only and must not announce a fabricated "0.00 hours".
  const worked = data.total_hours != null ? `, ${hours(data.total_hours)} hours` : '';
  announce(`${report.label}: ${count} row${count === 1 ? '' : 's'}${worked}${extra}.`);
}

/// Build the report list under the Reports section in the rail and wire the
/// shared form. Every entry in REPORTS becomes one nested nav action; clicking
/// it selects the report and opens the Reports tab, which refreshes through
/// `runReport`. Called once from boot before the router resolves a deep link.
export function initReports() {
  const host = $('report-links');
  host.replaceChildren();
  for (const [key, report] of Object.entries(REPORTS)) {
    // Members never see an admin-only report (#637): the API would refuse its
    // load, so the rail offers no link that can only fail.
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
