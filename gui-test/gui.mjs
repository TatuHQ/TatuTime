// Headless GUI smoke test: load the real index.html + app.js into jsdom,
// wire fetch to the live server, run boot(), then simulate adding an entry
// and creating a customer through the actual forms. Verifies the presentation
// layer drives the API and renders results.
//
// Waiting convention (#265): never assert against wall-clock. Either waitFor()
// the condition the next check depends on, or settle() the requests the
// previous interaction started — see gui-test/README.md.

import { JSDOM, VirtualConsole } from 'jsdom';
import fs from 'node:fs';
import { loadAppSource } from './load-app.mjs';
import { waitFor } from './wait-for.mjs';

// CI serves on :8099; local runs can point elsewhere (TT_GUI_BASE) so a
// dev's harness server can never shadow the runner's own container.
const BASE = process.env.TT_GUI_BASE || 'http://localhost:8099';

const html = fs.readFileSync('../web/index.html', 'utf8');
const appJs = loadAppSource();

const vc = new VirtualConsole();
vc.on('jsdomError', (e) => console.error('[jsdom error]', e.message));
vc.on('error', (m) => console.error('[console.error]', m));

// jsdom 31.3 evaluates media queries against its fixed 1024px viewport, which
// matches the app's `width < 1036px` mobile breakpoint and would put the
// sidebar in the closed drawer. Pin every harness window to desktop/light.
function stubMatchMedia(win) {
  win.matchMedia = (query) => ({
    matches: false,
    media: query,
    onchange: null,
    addEventListener() { },
    removeEventListener() { },
    addListener() { },
    removeListener() { },
    dispatchEvent() { return false; },
  });
}

const dom = new JSDOM(html, { runScripts: 'outside-only', pretendToBeVisual: true, url: BASE + '/', virtualConsole: vc });
const { window } = dom;
stubMatchMedia(window);

// jsdom does not implement the native dialog open/close methods. Preserve the
// reflected `open` state so popup flows can be asserted without changing app code.
if (window.HTMLDialogElement && !window.HTMLDialogElement.prototype.showModal) {
  window.HTMLDialogElement.prototype.showModal = function showModal() {
    this.setAttribute('open', '');
  };
  window.HTMLDialogElement.prototype.close = function close() {
    this.removeAttribute('open');
  };
}

// Cookie-aware fetch for the whole harness: attaches the session once logged in.
// Requests are counted so settle() can wait for the UI's own work to drain
// instead of sleeping a fixed tick (#265).
const _fetch = globalThis.fetch.bind(globalThis);
let SESSION_COOKIE = '';
let inFlight = 0;
function fetch(url, init = {}) {
  const headers = { ...(init.headers || {}) };
  if (SESSION_COOKIE && !('Cookie' in headers)) headers.Cookie = SESSION_COOKIE;
  headers['X-CSRF-Protection'] = '1';
  inFlight += 1;
  const done = () => { inFlight -= 1; };
  return _fetch(url, { ...init, headers }).then(
    (response) => { done(); return response; },
    (error) => { done(); throw error; },
  );
}

// window.fetch resolves root-relative paths against BASE and uses the wrapper.
window.fetch = (input, init = {}) => {
  const url = typeof input === 'string' && input.startsWith('/') ? BASE + input : input;
  return fetch(url, init);
};
// No window.confirm/prompt/alert stubs: the app drives one inline <dialog>
// (#102) and the checks below exercise it like a user would.
if (!window.Element.prototype.scrollIntoView) window.Element.prototype.scrollIntoView = () => { };
// jsdom has no blob URLs; the #113 download check stubs these and captures
// the transient <a download> instead of letting jsdom attempt a navigation.
window.URL.createObjectURL = () => 'blob:jsdom-stub';
window.URL.revokeObjectURL = () => { };

// --- authenticate + seed against the live server (fresh data dir) ---
const postJson = (path, body) =>
  fetch(path.startsWith('http') ? path : BASE + path, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
  });
await postJson(BASE + '/api/auth/bootstrap', { name: 'Admin', email: 'admin@test.local', password: 'supersecret1' });
const loginRes = await postJson(BASE + '/api/auth/login', { email: 'admin@test.local', password: 'supersecret1' });
SESSION_COOKIE = (loginRes.headers.get('set-cookie') || '').split(';')[0];
// NOTE: no API seeding of customers/projects here — the first-run setup
// wizard (#111) creates TatuTime + P-9 through the real UI below, exercising the
// trigger, the steps and the prefill rule end-to-end.

// Helpers for the waiting convention (#265).
const byId = (id) => window.document.getElementById(id);
const dialogOpen = (el) => el.open === true || el.hasAttribute('open');

// Wait until the work the interactions so far started has drained: no request
// the UI opened is still in flight, and a two-poll quiet window gives the
// re-render that follows the last one a turn to run. Used where the next check
// reads server-fed data (a table, a total, a live announcement); a purely local
// DOM state is waited for directly with waitFor().
async function settle(message = 'the UI to finish its outstanding work') {
  let quietPolls = 0;
  await waitFor(() => {
    if (inFlight > 0) {
      quietPolls = 0;
      return false;
    }
    quietPolls += 1;
    return quietPolls >= 2;
  }, { message });
}

// Inject and run the real app, then fire DOMContentLoaded.
window.eval(`${appJs}\nrenderPdfDocument = async host => { host.textContent = 'Rendered PDF'; return () => {}; };`);
window.document.dispatchEvent(new window.Event('DOMContentLoaded', { bubbles: true }));
// The boot flag, not the footer copy: the footer names the build /healthz
// reported (this harness talks to a live server).
await waitFor(() => window.document.documentElement.dataset.booted === 'ready', {
  message: 'the app to finish booting after DOMContentLoaded',
});

let failures = 0;
function check(name, cond) {
  console.log(`${cond ? 'PASS' : 'FAIL'}  ${name}`);
  if (!cond) failures++;
}

// #135: the invoice table defaults to the Open tab; row checks that need
// drafts/paid go through the All tab first.
const showAllInvoices = async () => {
  window.document.getElementById('inv-tab-all').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the invoice table to reload for the All tab');
};

// #624: the register row's lifecycle actions moved onto the dedicated detail
// page. These helpers open the detail for an invoice number and read the
// relocated action buttons there.
const detailBtns = () => [...window.document.querySelectorAll('#ip-row-actions button')]
  .map((b) => b.textContent);

async function openDetailFor(number) {
  const row = [...window.document.querySelectorAll('#invoice-table tbody tr')]
    .find((r) => r.textContent.includes(number));
  row.dispatchEvent(new window.Event('click', { bubbles: true }));
  // Wait for the *invoice* to render, not just the shell: the heading names the
  // invoice, so a stale detail page (a previous invoice's actions still in the
  // DOM) never satisfies this.
  await waitFor(() => !byId('invoice-detail-page').hidden
    && byId('ip-title').textContent === `Invoice ${number}`, {
    message: `the detail page to render ${number}`,
  });
}


// ---- FIRST-RUN WIZARD (#111): auto-open on zero customers ----
const wzDlg = window.document.getElementById('wizard-dialog');
const wzOpen = () => wzDlg.open === true || wzDlg.hasAttribute('open');
check('wizard auto-opens as a modal on first login with no customers', wzOpen());
check('wizard starts on the welcome step', !window.document.getElementById('wz-step-0').hidden);
window.document.getElementById('wz-later').dispatchEvent(new window.Event('click', { bubbles: true }));
check('"Cancel" dismisses the wizard cleanly', !wzOpen());
// The setup wizard is a utility action inside the Setup section it bootstraps
// (#191: a utility action, never a tab).
check('the setup wizard sits under Setup, not in a tools drawer',
  window.document.getElementById('wizard-open').closest('.nav-group')
    ?.querySelector('.nav-label')?.textContent.trim() === 'Setup'
  && window.document.getElementById('wizard-open').matches('[role="tab"]') === false);

// Sections are collapsible; Setup starts folded so the rail leads with work.
const setupToggle = window.document.querySelector('[aria-controls="nav-items-setup"]');
const setupItems = byId('nav-items-setup');
check('Setup starts collapsed',
  setupItems.hidden === true && setupToggle.getAttribute('aria-expanded') === 'false');
setupToggle.dispatchEvent(new window.Event('click', { bubbles: true }));
check('the Setup heading expands its items',
  setupItems.hidden === false && setupToggle.getAttribute('aria-expanded') === 'true');
setupToggle.dispatchEvent(new window.Event('click', { bubbles: true }));
check('the Setup heading collapses its items again',
  setupItems.hidden === true && setupToggle.getAttribute('aria-expanded') === 'false');
const reportsToggle = window.document.querySelector('[aria-controls="report-links"]');
const reportLinks = byId('report-links');
check('the Reports heading is collapsible and starts open',
  reportsToggle.getAttribute('aria-expanded') === 'true' && reportLinks.hidden === false);
reportsToggle.dispatchEvent(new window.Event('click', { bubbles: true }));
check('the Reports heading folds the report list',
  reportsToggle.getAttribute('aria-expanded') === 'false' && reportLinks.hidden === true);
reportsToggle.dispatchEvent(new window.Event('click', { bubbles: true }));

// #142: grouped rail + shortcuts.
check('core navigation comes first, then Billing, Reports and Setup',
  [...window.document.querySelectorAll('#tabs [role="tab"]')]
    .filter((t) => !t.hidden).map((t) => t.id).join(',') ===
  'tab-timesheet,tab-invoices,tab-expenses,tab-reports,tab-customers,tab-projects,tab-tasks,tab-settings');
check('the rail names its four sections',
  [...window.document.querySelectorAll('#tabs .nav-label')].map((n) => n.textContent.trim()).join(',') ===
  'Track time,Billing,Reports,Setup');
const railTabs = [...window.document.querySelectorAll('#tabs [role="tab"]')]
  .filter((t) => !t.hidden).map((t) => t.id);
check('the Approvals rail entry is hidden until its process exists (#16)',
  window.document.getElementById('tab-submissions').hidden === true
  && !railTabs.includes('tab-submissions'));
check('Reports is a real section with its reports listed beneath it',
  window.document.getElementById('tab-reports').hidden === false
  && window.document.getElementById('tab-reports').closest('.nav-group')
    ?.querySelector('.nav-label')?.textContent.trim() === 'Reports'
  && [...window.document.querySelectorAll('#report-links .report-link')]
    .map((b) => b.textContent).join(',') ===
  'Time by month,Unbilled time,Receivables,Project profitability,Profitability,Budgets,Invoice report');
check('each report entry carries an icon',
  [...window.document.querySelectorAll('#report-links .report-link')]
    .every((link) => !!link.querySelector('i[class*="p-icon--"]')));
check('Expenses is a Billing destination, not a separate tool',
  window.document.getElementById('tab-expenses').closest('.nav-group')
    ?.querySelector('.nav-label')?.textContent.trim() === 'Billing'
  && window.document.getElementById('tab-expenses').closest('details') === null);
check('Settings is pinned last, at the rail bottom, above the account block',
  window.document.getElementById('tab-settings').closest('.nav-group')
    ?.classList.contains('nav-bottom')
  && railTabs[railTabs.length - 1] === 'tab-settings'
  && window.document.getElementById('tab-settings').closest('details') === null);
window.document.getElementById('report-links').querySelector('.report-link')
  .dispatchEvent(new window.Event('click', { bubbles: true }));
check('a report entry selects the Reports tab',
  window.document.getElementById('tab-reports').getAttribute('aria-selected') === 'true');
window.document.getElementById('tab-timesheet').dispatchEvent(new window.Event('click', { bubbles: true }));
check('redundant Invoice and Timer shortcut buttons are absent',
  !window.document.getElementById('shortcut-invoices') && !window.document.getElementById('shortcut-timer'));
const timerOpen = window.document.getElementById('timer-open');
const timerSetup = window.document.getElementById('timerbar');
// Heading-slot layout: Track time lives in .ts-head beside the Day|Week|
// Calendar segments (one button for the whole section); the bars keep the
// timer cluster, centered navigation and quiet links.
check('Track time sits in the timesheet heading row beside the segments',
  window.document.getElementById('day-add').parentElement.className.includes('ts-head')
  && window.document.getElementById('day-add').nextElementSibling.id === 'ts-seg');
check('bars hold timer/nav/links only',
  window.document.getElementById('timer-open').parentElement.className.includes('day-actions')
  && window.document.getElementById('week-today').parentElement.className.includes('day-end')
  && !window.document.getElementById('week-track'));
check('timer selections are hidden until requested', timerSetup.hidden);
timerOpen.click();
check('Start timer reveals setup and focuses customer',
  !timerSetup.hidden && timerOpen.getAttribute('aria-expanded') === 'true'
  && window.document.activeElement.id === 'timer-customer');
window.document.getElementById('timer-cancel').click();
check('Cancel hides timer setup and returns focus to its action',
  timerSetup.hidden && timerOpen.getAttribute('aria-expanded') === 'false'
  && window.document.activeElement === timerOpen);
window.document.getElementById('wizard-open').dispatchEvent(new window.Event('click', { bubbles: true }));
check('the icon reopens the wizard fresh', wzOpen() && !window.document.getElementById('wz-step-0').hidden);
window.document.getElementById('wz-next').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => !byId('wz-step-1').hidden && byId('wz-step-0').hidden, {
  message: 'the wizard to advance to the customer step',
});
check('Next advances to the customer step', !window.document.getElementById('wz-step-1').hidden && window.document.getElementById('wz-step-0').hidden);
// #229: the first-customer field is prefilled with the example name, so a
// fresh setup needs no typing (still editable).
check('customer name is prefilled with the TatuTime example',
  window.document.getElementById('wz-cust-name').value === 'TatuTime');
// Clear the prefill and submit: an empty name must refuse to save.
window.document.getElementById('wz-cust-name').value = '';
window.document.getElementById('wz-next').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => !byId('wz-error').hidden && !byId('wz-step-1').hidden, {
  message: 'the wizard to show its inline customer-name error',
});
check('empty customer name shows an inline error (no silent partial save)',
  !window.document.getElementById('wz-error').hidden
  && !window.document.getElementById('wz-step-1').hidden);
window.document.getElementById('wz-cust-name').value = 'TatuTime';
window.document.getElementById('wz-cust-currency').value = 'eur';
window.document.getElementById('wz-cust-rate').value = '60.00';
window.document.getElementById('wz-next').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => !byId('wz-step-2').hidden && byId('wz-project-currency').value === 'EUR', {
  message: 'the wizard to save TatuTime and prefill the project step',
});
check('wizard advanced to the project step', !window.document.getElementById('wz-step-2').hidden);
check('project currency/rate prefilled from the customer default (#11)',
  window.document.getElementById('wz-project-currency').value === 'EUR'
  && window.document.getElementById('wz-project-rate').value === '60.00');
window.document.getElementById('wz-project-code').value = 'p-9';
window.document.getElementById('wz-project-name').value = 'Portal';
window.document.getElementById('wz-next').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => !byId('wz-step-3').hidden && byId('wz-done-text').textContent.includes('TatuTime'), {
  message: 'the wizard to create the project and reach the done step',
});
const custs111 = (await (await fetch(BASE + '/api/customers', { headers: { Cookie: SESSION_COOKIE } })).json()).customers;
const cust111 = custs111.find((c) => c.name === 'TatuTime');
const projs111 = cust111
  ? (await (await fetch(`${BASE}/api/customers/${cust111.id}/projects`, { headers: { Cookie: SESSION_COOKIE } })).json()).projects
  : [];
check('wizard created customer + project through the real routes',
  !!cust111 && cust111.default_rate_minor === 6000
  && projs111.some((p) => p.code === 'P-9' && p.currency === 'EUR' && p.rate_minor === 6000));
check('done step names what was set up',
  !window.document.getElementById('wz-step-3').hidden
  && window.document.getElementById('wz-done-text').textContent.includes('TatuTime'));
// #141: the last step used to hide the wizard's only dismiss button.
check('the wizard keeps a visible Cancel on its last step (#141)',
  (() => {
    const b = window.document.getElementById('wz-later');
    return !b.hidden && /^cancel$/i.test(b.textContent.trim());
  })());
// Finish: dialog closes, Day view with the pair preselected.
window.document.getElementById('wz-next').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => !wzOpen() && byId('entry-project').value === 'P-9', {
  message: 'the wizard to close and preselect the new customer and project',
});
check('wizard closed on finish', !wzOpen());
check('lands on the Timesheets (Day) view',
  window.document.getElementById('tab-timesheet').getAttribute('aria-selected') === 'true');
check('new customer + project preselected in the entry form',
  window.document.getElementById('entry-customer').value === cust111.id
  && window.document.getElementById('entry-project').value === 'P-9');
// Reopen with customers present jumps straight to the project step.
window.document.getElementById('wizard-open').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => wzOpen() && !byId('wz-step-2').hidden && byId('wz-step-0').hidden, {
  message: 'the reopened wizard to jump to the project step',
});
check('reopen with existing customers skips straight to the project step',
  wzOpen() && !window.document.getElementById('wz-step-2').hidden && window.document.getElementById('wz-step-0').hidden);
window.document.getElementById('wz-later').dispatchEvent(new window.Event('click', { bubbles: true }));
// Never auto-opens again once a customer exists: boot a second app instance
// against the same (now non-empty) server.
const dom2 = new JSDOM(html, { runScripts: 'outside-only', pretendToBeVisual: true, url: BASE + '/', virtualConsole: vc });
stubMatchMedia(dom2.window);
dom2.window.fetch = window.fetch;
if (!dom2.window.Element.prototype.scrollIntoView) dom2.window.Element.prototype.scrollIntoView = () => { };
dom2.window.URL.createObjectURL = () => 'blob:jsdom-stub';
dom2.window.URL.revokeObjectURL = () => { };
dom2.window.eval(appJs);
dom2.window.document.dispatchEvent(new window.Event('DOMContentLoaded', { bubbles: true }));
await waitFor(() => dom2.window.document.documentElement.dataset.booted === 'ready', {
  message: 'the second app instance to finish booting',
});
check('wizard never auto-opens again once a customer exists',
  !(dom2.window.document.getElementById('wizard-dialog').open === true
    || dom2.window.document.getElementById('wizard-dialog').hasAttribute('open')));
dom2.window.close();

// ---- picker shows the TatuTime the wizard just created ----
const customerSelect = window.document.getElementById('entry-customer');
check('customer picker populated', [...customerSelect.options].some((o) => o.textContent.includes('TatuTime')));

// ---- pick TatuTime, load its project, fill the entry form and submit ----
const custOpt = [...customerSelect.options].find((o) => o.textContent.includes('TatuTime'));
customerSelect.value = custOpt.value;
customerSelect.dispatchEvent(new window.Event('change', { bubbles: true }));
await waitFor(() => [...byId('entry-project').options].some((o) => o.value === 'P-9'), {
  message: 'the project picker to load the TatuTime projects',
});

const projectSelect = window.document.getElementById('entry-project');
const p9 = [...projectSelect.options].find((o) => o.value === 'P-9');
check('project picker loaded P-9 from API', !!p9);
projectSelect.value = 'P-9';

window.document.getElementById('entry-date').value = '2026-11-11';
window.document.getElementById('entry-hours').value = '4.25';
window.document.getElementById('entry-note').value = 'gui-test entry';

const entryForm = window.document.getElementById('entry-form');
entryForm.dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await waitFor(() => byId('day-total').textContent.trim() === '4:15', {
  message: 'the day table to re-render with the new 4.25h entry',
});
// saveEntry clears its single-flight guard (`entrySaving`) and the save
// button's busy state in its `finally`, *after* the dialog closes and the day
// re-renders. Wait for that, otherwise the reopened dialog's invalid submit
// below can be dropped by the in-flight guard and the error never appears.
await waitFor(() => {
  const save = byId('entry-save');
  return save.disabled === false && !save.hasAttribute('aria-busy');
}, { message: 'the entry save to leave its busy state' });

// ---- verify the entry actually reached the server through the form ----
const day = await (await fetch(BASE + '/api/entries?date=2026-11-11')).json();
const made = day.entries.find((e) => e.hours === 4.25 && e.project_code === 'P-9');
check('form submit created the entry via API', !!made);
check('entry note stored as typed', made && made.note === 'gui-test entry');

// ---- day table re-rendered and shows the new row ----
const rows = window.document.querySelectorAll('#day-table tbody tr');
check('day table renders the new entry row', rows.length >= 1);
const totals = window.document.getElementById('day-total').textContent;
check('day total reflects 4.25h as H:MM', totals.trim() === '4:15');

// ---- live region announced the success (accessibility) ----
const live = window.document.getElementById('live-region').textContent;
check('aria-live region announced an add', /added|updated/i.test(live));

// ---- DAY-ENTRY DIALOG (#145) ----
{
  const edlg = window.document.getElementById('entry-dialog');
  const isOpen = () => edlg.open === true || edlg.hasAttribute('open');
  check('adding an entry closes the Day popup', !isOpen());
  check('successful save returns focus to Track time',
    window.document.activeElement.id === 'day-add');
  check('dialog kept the day just logged (#145)', window.document.getElementById('entry-date').value === '2026-11-11');
  window.document.getElementById('day-add').click();
  window.document.getElementById('entry-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await waitFor(() => isOpen() && !byId('entry-error').hidden, {
    message: 'the invalid entry to keep the dialog open with its error',
  });
  check('invalid entry keeps the popup open with its error',
    isOpen() && !window.document.getElementById('entry-error').hidden);
  edlg.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  await waitFor(
    () => !isOpen() && /Entry cancelled . nothing was saved/i.test(byId('live-region').textContent),
    { message: 'Escape to close the entry dialog and announce the cancel' },
  );
  check('Escape cancels and closes the dialog (#145)', !isOpen());
  check('cancel announces nothing was saved (#145)',
    /Entry cancelled . nothing was saved/i.test(window.document.getElementById('live-region').textContent));
  const before = (await (await fetch(BASE + '/api/entries?date=2026-11-11', { headers: { Cookie: SESSION_COOKIE } })).json()).entries.length;
  window.document.getElementById('entry-hours').value = '7';
  window.document.getElementById('entry-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await settle('the ignored submit to leave the app idle');
  const after = (await (await fetch(BASE + '/api/entries?date=2026-11-11', { headers: { Cookie: SESSION_COOKIE } })).json()).entries.length;
  check('cancelling then not submitting saved nothing (#145)', after === before);
  // Edit opens the dialog pre-filled with the Update label.
  const editBtn = [...window.document.querySelectorAll('#day-table tbody button')].find((b) => /edit/i.test(b.textContent));
  if (editBtn) {
    editBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
    await waitFor(() => isOpen() && byId('entry-save').textContent === 'Update entry' && byId('entry-hours').value !== '', {
      message: 'the edit action to open the dialog pre-filled',
    });
    check('edit opens the dialog pre-filled (#145)',
      isOpen() && window.document.getElementById('entry-save').textContent === 'Update entry'
      && window.document.getElementById('entry-hours').value !== '');
    window.document.getElementById('entry-cancel').dispatchEvent(new window.Event('click', { bubbles: true }));
    await waitFor(() => !isOpen(), { message: 'the cancelled edit to close the dialog' });
    check('cancel edit returns to the timesheet (#145)', !isOpen());
  }
}


// ---- inline <dialog> (#102): delete confirms through it, cancel keeps ----
const dlgNode = window.document.getElementById('app-dialog');
const isOpen = () => dlgNode.open === true || dlgNode.hasAttribute('open');
const dayRow0 = window.document.querySelector('#day-table tbody tr');
const dlgDel = [...dayRow0.querySelectorAll('button')].find((b) => b.textContent === 'Delete');
dlgDel.dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => isOpen(), { message: 'the delete action to open the inline dialog' });
check('delete click opens the inline dialog', isOpen());
check(
  'dialog message names the entry being deleted',
  /Delete this entry \(4\.25h on P-9\)/.test(window.document.getElementById('dlg-message').textContent),
);
window.document.getElementById('dlg-cancel').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => !isOpen(), { message: 'the confirm dialog to close on cancel' });
check('dialog closes on cancel', !isOpen());
const kept = await (await fetch(BASE + '/api/entries?date=2026-11-11')).json();
check('cancel keeps the entry (nothing deleted)', kept.entries.some((e) => e.id === made.id));
// Confirm path: same flow, OK accepts and the entry disappears.
dlgDel.dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => isOpen(), { message: 'the confirm dialog to reopen for the delete' });
window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
await settle('the confirmed delete to reach the server and re-render the day');
const gone = await (await fetch(BASE + '/api/entries?date=2026-11-11')).json();
check('confirming in the dialog deletes the entry', !gone.entries.some((e) => e.id === made.id));
// Restore the entry (later checks assert the 4.25h day) and re-render.
await postJson('/api/entries', {
  date: '2026-11-11',
  customer_id: custOpt.value,
  project_code: 'P-9',
  hours: 4.25,
  note: 'gui-test entry',
  billable: true,
});
window.document.getElementById('day-prev').dispatchEvent(new window.Event('click', { bubbles: true }));
await settle('the previous-day render');
window.document.getElementById('day-next').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => {
  const selected = window.document.querySelector('#week-strip .ws-day.selected');
  return byId('day-date').value === '2026-11-11'
    && !!selected && selected.dataset.date === '2026-11-11' && selected.textContent.includes('4:15');
}, { message: 'the day navigator to return to 2026-11-11 with its week-strip total' });

// ---- DAY REDESIGN (#12): row structure, week strip, navigator, copy-forward ----
const mainCell = rows[0].querySelector('.entry-main');
// The work cell combines project/customer, task and notes so a day reads like
// a diary entry instead of two parallel columns.
check(
  'entry row combines project / customer, task and notes in one cell',
  mainCell.textContent.includes('P-9') && mainCell.textContent.includes('TatuTime')
  && mainCell.textContent.includes('gui-test entry'),
);
const stripDays = window.document.querySelectorAll('#week-strip .ws-day');
check('week strip renders seven days', stripDays.length === 7);
const selDay = window.document.querySelector('#week-strip .ws-day.selected');
check('selected day emphasised with H:MM total', selDay && selDay.dataset.date === '2026-11-11' && selDay.textContent.includes('4:15'));
check('week strip shows week total', window.document.querySelector('.ws-week').textContent.trim() === 'Week total: 4:15');

window.document.getElementById('day-next').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => {
  const selected = window.document.querySelector('#week-strip .ws-day.selected');
  return byId('day-date').value === '2026-11-12'
    && !!selected && selected.dataset.date === '2026-11-12';
}, { message: 'the day navigator to move forward to 2026-11-12' });
check('day navigator moves forward', window.document.getElementById('day-date').value === '2026-11-12');

const copyButton = window.document.getElementById('copy-previous');
check('copy previous day is a button rather than a dropdown',
  copyButton.tagName === 'BUTTON' && !window.document.getElementById('copy-days'));
copyButton.click();
await waitFor(() => {
  const row = window.document.querySelector('#copy-rows .copy-row');
  return !!row && row.textContent.includes('P-9');
}, { message: 'copy previous day to list the P-9 row' });
const copyRow = window.document.querySelector('#copy-rows .copy-row');
check('copy previous day lists the P-9 row', !!copyRow && copyRow.textContent.includes('P-9'));
check(
  'copy previous day previews the note that will be copied',
  !!copyRow && copyRow.textContent.includes('gui-test entry'),
);
copyRow.querySelector('input').value = '3';
copyRow.querySelector('button').dispatchEvent(new window.Event('click', { bubbles: true }));
await settle('the copied row to save through the API');
const day12 = await (await fetch(BASE + '/api/entries?date=2026-11-12')).json();
const copied = day12.entries.find((e) => e.project_code === 'P-9' && e.hours === 3);
check('copied row saved through the API', !!copied);
check(
  'copied row carries the previous day\'s note',
  !!copied && copied.note === 'gui-test entry',
);
// Clean up so later week-view assertions stay at 4.25h.
await fetch(`${BASE}/api/entries/${copied.id}`, { method: 'DELETE', headers: { Cookie: SESSION_COOKIE } });

// ---- create a brand-new customer through the customers form ----
// jsdom 30.1.2 implements the spec "being rendered" focusability rule: an
// element under a display:none ancestor is no longer focusable, like every
// real browser. The other sections already navigate to their panel before
// driving its forms; do the same here instead of relying on the old lenient
// no-op-free focus into the hidden customers panel.
window.document.getElementById('tab-customers').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => !byId('panel-customers').hidden, { message: 'the Customers section to show' });
const custForm = window.document.getElementById('customer-form');
const customerDialog = window.document.getElementById('customer-dialog');
check('customer form is in a closed popup initially',
  custForm.closest('dialog') === customerDialog && !customerDialog.open);
window.document.getElementById('customer-new').click();
check('+ Customer opens a blank popup and focuses Name',
  customerDialog.open && window.document.activeElement.id === 'customer-name'
  && window.document.getElementById('customer-id').value === '');
window.document.getElementById('customer-cancel').click();
check('Cancel closes the customer popup', !customerDialog.open);
window.document.getElementById('customer-new').click();
customerDialog.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
check('Escape closes the customer popup', !customerDialog.open);
window.document.getElementById('customer-new').click();
window.document.getElementById('customer-name').value = 'Globex';
window.document.getElementById('customer-currency').value = 'usd';
window.document.getElementById('customer-rate').value = '45.50';
custForm.dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the customer form to save Globex and refresh every picker');

const customers = (await (await fetch(BASE + '/api/customers')).json()).customers;
const globex = customers.find((c) => c.name === 'Globex');
check('customer form created Globex', !!globex);
check('customer save closes the popup and restores focus',
  !customerDialog.open && window.document.activeElement.id === 'customer-new');
// C7 regression: every customer picker refreshes immediately (used to need a
// page reload, so a new customer could not be invoiced/expensed/timed).
const optHas = (id, name) => [...window.document.getElementById(id).options].some((o) => o.textContent.includes(name));
check('invoice wizard picker sees the new customer', optHas('iw-customer', 'Globex'));
check('expense picker sees the new customer', optHas('expense-customer', 'Globex'));
check('timer picker sees the new customer', optHas('timer-customer', 'Globex'));
check('currency normalised to USD', globex && globex.currency === 'USD');
check('rate stored as 4550 minor units', globex && globex.default_rate_minor === 4550);

// ---- reports tab runs a monthly query and renders the chart + table ----
const reportForm = window.document.getElementById('report-form');
window.document.getElementById('report-from').value = '2026-11-01';
window.document.getElementById('report-to').value = '2026-11-30';
window.document.getElementById('report-filter-group').value = 'project';
reportForm.dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await waitFor(() => window.document.querySelectorAll('#report-table tbody tr').length >= 1
  && window.document.querySelectorAll('#report-chart .report-month-col').length >= 1, {
  message: 'the report query to render the monthly chart and grouped rows',
});
const reportRows = window.document.querySelectorAll('#report-table tbody tr');
check('report renders grouped rows', reportRows.length >= 1);
check('report renders a monthly chart above the table',
  window.document.querySelectorAll('#report-chart .report-month-col').length === 1);
const csvHref = window.document.getElementById('csv-link').getAttribute('href');
check('CSV download link wired', csvHref && csvHref.includes('export.csv'));

// ---- tab keyboard nav moves selection ----
const tabDay = window.document.getElementById('ts-day');
tabDay.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
await waitFor(() => byId('ts-week').getAttribute('aria-selected') === 'true', {
  message: 'the arrow key to move the Day|Week tab selection',
});
check('arrow key switches tab', window.document.getElementById('ts-week').getAttribute('aria-selected') === 'true');

// ---- WEEK GRID VIEW (#13): inline editable cells ----
const tabWeek = window.document.getElementById('ts-week');
tabWeek.dispatchEvent(new window.Event('click', { bubbles: true }));
window.document.getElementById('week-date').value = '2026-11-11';
window.document.getElementById('week-date').dispatchEvent(new window.Event('change', { bubbles: true }));
await waitFor(() => {
  const row = window.document.querySelector('#week-table tbody tr');
  return !!row && row.textContent.includes('TatuTime') && row.textContent.includes('P-9');
}, { message: 'the week grid to render the TatuTime / P-9 row' });
const wkRows = window.document.querySelectorAll('#week-table tbody tr');
const wkRowText = wkRows[0] ? wkRows[0].textContent : '';
check('week grid renders the TatuTime / P-9 row', wkRowText.includes('TatuTime') && wkRowText.includes('P-9'));
const cellOf = (date) => window.document.querySelector(`#week-table input.cell-input[data-date="${date}"]`);
const filledCell = cellOf('2026-11-11');
check('filled cell is an editable input holding 4.25', filledCell && filledCell.value === '4.25');
check('week row total is H:MM', wkRows[0].querySelector('.row-total').textContent.trim() === '4:15');
const dayTotals = [...window.document.querySelectorAll('#week-table tfoot .day-total')].map((t) => t.textContent.trim());
check('day totals row renders H:MM per day', dayTotals.length === 7 && dayTotals[2] === '4:15' && dayTotals.filter((t) => t !== '4:15').every((t) => t === '0'));
check('week total footer is H:MM', window.document.querySelector('#week-table tfoot .week-total').textContent.trim() === '4:15');

// Inline save: type into the empty 2026-11-09 cell and blur -> POST.
const emptyCell = cellOf('2026-11-09');
emptyCell.value = '2.5';
emptyCell.dispatchEvent(new window.Event('focusout', { bubbles: true }));
await waitFor(() => window.document.querySelector('#week-table tbody tr .row-total').textContent.trim() === '6:45', {
  message: 'the inline cell save to update the week row total to 6:45',
});
const sep9 = await (await fetch(BASE + '/api/entries?date=2026-11-09')).json();
check('inline cell save created an entry via POST', sep9.entries.some((e) => e.hours === 2.5 && e.project_code === 'P-9'));
check('row total updated to 6:45 after inline save', window.document.querySelector('#week-table tbody tr .row-total').textContent.trim() === '6:45');

// Clear-to-delete: blank the same cell and blur -> confirm + DELETE.
const savedCell = cellOf('2026-11-09');
check('cleared cell re-rendered with the saved value', savedCell && savedCell.value === '2.50');
savedCell.value = '';
savedCell.dispatchEvent(new window.Event('focusout', { bubbles: true }));
await waitFor(() => byId('app-dialog').open === true || byId('app-dialog').hasAttribute('open'), {
  message: 'clearing a cell to ask for confirmation in the dialog',
});
check(
  'clearing a cell asks for confirmation in the dialog',
  window.document.getElementById('app-dialog').open === true
  || window.document.getElementById('app-dialog').hasAttribute('open'),
);
window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
await settle('the cleared cell to delete through the API');
const sep9b = await (await fetch(BASE + '/api/entries?date=2026-11-09')).json();
check('clearing the cell deleted the entry', sep9b.entries.every((e) => e.hours !== 2.5));

// #126: the note affordance edits IN the grid — dialog opens, cancel is safe.
const flag = window.document.querySelector('#week-table .note-flag');
check('note affordance shown on entry cells', !!flag);
flag.dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => byId('app-dialog').open === true || byId('app-dialog').hasAttribute('open'), {
  message: 'the note editor to open in the grid',
});
const noteDlgOpen = window.document.getElementById('app-dialog').open === true
  || window.document.getElementById('app-dialog').hasAttribute('open');
check('note editor opens in the grid (#126)', noteDlgOpen);
window.document.getElementById('dlg-cancel').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => /Note unchanged/i.test(byId('live-region').textContent), {
  message: 'the cancelled note edit to announce the note is unchanged',
});
check('cancel leaves the note unchanged (#126)',
  /Note unchanged/i.test(window.document.getElementById('live-region').textContent));
window.document.getElementById('ts-week').dispatchEvent(new window.Event('click', { bubbles: true }));

// #172 follow-up: "+ Add row" is back as a BUTTON that opens the
// customer/project/task dialog — the old inline pickers stay deleted.
check('Week + Add row is a dialog button with no inline pickers (#172 follow-up)',
  window.document.getElementById('week-add-row')?.tagName === 'BUTTON'
  && window.document.getElementById('week-row-dialog')?.classList.contains('p-modal')
  && ['week-add-project', 'week-add-task', 'week-add-confirm', 'week-add-cancel']
    .every((id) => !window.document.getElementById(id)));
check('copy previous week is a button rather than a dropdown',
  window.document.getElementById('week-copy-previous').tagName === 'BUTTON'
  && !window.document.getElementById('week-copy-weeks'));

// ---- PROJECT FORM: prefill from customer + required currency/rate (#11) ----
const tabCust = window.document.getElementById('tab-customers');
tabCust.dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => !byId('panel-customers').hidden, { message: 'the Customers section to show' });
// #182: three Setup sections replace the combined workspace.
check('Setup nav exposes Customers, Projects and Tasks sections',
  ['tab-customers', 'tab-projects', 'tab-tasks'].every((id) => window.document.getElementById(id)));
check('projects section explains how to begin with an accessible empty state',
  !window.document.getElementById('projects-empty-state').hidden);
check('each section carries its own creation toolbar',
  window.document.querySelectorAll('#panel-customers .hierarchy-actions button').length === 1
  && window.document.querySelectorAll('#panel-projects .hierarchy-actions button').length === 1
  && window.document.querySelectorAll('#panel-tasks .hierarchy-actions button').length === 1);
// #182 follow-up: the create action leads the section (top-left, alone in the
// header) and the customer filter sits below the header where the old
// "Projects - all customers" caption was, still naming the select.
check('Projects leads with + Project and puts the customer/status filters under the header',
  window.document.querySelector('#panel-projects .ts-head button')?.id === 'project-new'
  && !window.document.querySelector('#panel-projects .hierarchy-actions .filter-field')
  && window.document.querySelectorAll('#panel-projects .hierarchy-filters .filter-field').length === 2
  && window.document.querySelector('#panel-projects .hierarchy-filters')?.nextElementSibling?.id === 'projects-empty-state'
  && /customer/i.test(window.document.querySelector('#panel-projects label[for="proj-filter-customer"]')?.textContent || '')
  && /status/i.test(window.document.querySelector('#panel-projects label[for="proj-filter-active"]')?.textContent || '')
  && window.document.getElementById('project-scope-label') === null);
// #182 follow-up: Tasks gets the same treatment - the action leads the header
// and its dependent filters sit below it in place of the old scope caption.
check('Tasks leads with + Task and puts its dependent filters under the header',
  window.document.querySelector('#panel-tasks .ts-head button')?.id === 'task-new'
  && !window.document.querySelector('#panel-tasks .hierarchy-actions .filter-field')
  && window.document.querySelectorAll('#panel-tasks .hierarchy-filters .filter-field').length === 3
  && window.document.querySelector('#panel-tasks .hierarchy-filters')?.nextElementSibling?.id === 'tasks-empty-state'
  && /customer/i.test(window.document.querySelector('#panel-tasks label[for="task-filter-customer"]')?.textContent || '')
  && /project/i.test(window.document.querySelector('#panel-tasks label[for="task-filter-project"]')?.textContent || '')
  && /status/i.test(window.document.querySelector('#panel-tasks label[for="task-filter-active"]')?.textContent || '')
  && window.document.getElementById('task-scope-label') === null);
check('Customers offers a status filter above its register',
  window.document.querySelectorAll('#panel-customers .hierarchy-filters .filter-field').length === 1
  && window.document.querySelector('#panel-customers .hierarchy-filters')?.nextElementSibling?.id === 'customers-empty-state'
  && /status/i.test(window.document.querySelector('#panel-customers label[for="customer-filter-active"]')?.textContent || ''));
// Every register's creation action sits ABOVE its card, in the same heading
// slot Timesheets gives Track time — not inside the card background.
check('register actions sit above the card, like Timesheets',
  ['#panel-customers', '#panel-projects', '#panel-tasks', '#panel-expenses'].every((panel) => {
    const row = window.document.querySelector(`${panel} .ts-head`);
    const button = row && row.querySelector('button');
    return !!button && !button.closest('.p-card')
      && row.nextElementSibling?.classList.contains('p-card');
  }));
// Heading-slot cleanup: no duplicate section H2 under the masthead H1, and
// the create action is the panel's first interactive element.
check('panels lead with their action, not a duplicate H2',
  window.document.querySelector('#panel-customers h2') === null
  && [...window.document.querySelectorAll('#panel-reports h2')]
    .every((h) => h.closest('.report-card-head')) // report card titles, not a masthead duplicate
  && window.document.querySelector('#panel-expenses .ts-head button').id === 'expense-new'
  && window.document.querySelector('#panel-settings > .settings-head h2') === null);
// Click "Projects" on the TatuTime row: cross-navigation filters the Projects
// section (#182) — no shared selection state anymore. Scope the button to that
// row: the table is sorted by name and Globex comes first, so a document-wide
// first match would open Globex's projects instead.
const tatuRow = [...window.document.querySelectorAll('#customer-table tbody tr')]
  .find((row) => row.textContent.includes('TatuTime'));
const projBtn = [...tatuRow.querySelectorAll('button')].find((b) => b.textContent === 'Projects');
projBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
// The checks below read the *rendered* scoped list (scope label, empty state and
// rows). Waiting only for the panel and the picker raced the table re-render the
// click starts — the recurring gui-test flake (#265), green only when the runner
// happened to be fast. Await the post-condition the checks actually read.
const scopedProjectRows = () => [...window.document.querySelectorAll('#project-table tbody tr')];
// #182: the filter select's value IS the scope - the old scope caption is gone,
// so its reappearance would be a regression.
const projectsScopedToCustomer = () => !byId('panel-projects').hidden
  && byId('proj-filter-customer').value === custOpt.value
  && byId('project-scope-label') === null
  && byId('projects-empty-state').hidden
  && scopedProjectRows().length >= 1
  && scopedProjectRows().every((r) => r.cells[1].textContent === 'TatuTime');
await waitFor(projectsScopedToCustomer, {
  message: 'the Projects section to render rows scoped to TatuTime',
});
check('row action opens the Projects section scoped to that customer',
  !window.document.getElementById('panel-projects').hidden
  && window.document.getElementById('proj-filter-customer').value === custOpt.value
  && window.document.getElementById('project-scope-label') === null);
check('scoped list renders that customer only (empty state replaced by rows)',
  window.document.getElementById('projects-empty-state').hidden
  && [...window.document.querySelectorAll('#project-table tbody tr')].every((r) => r.cells[1].textContent === 'TatuTime'));
const projectDialog = window.document.getElementById('project-dialog');
window.document.getElementById('project-new').click();
check('+ Project opens its popup with selected customer context',
  projectDialog.open && window.document.getElementById('project-dialog-parent').textContent === 'TatuTime'
  && window.document.activeElement.id === 'project-code');
const projectParent = window.document.getElementById('project-parent-customer');
check('project popup preselects its customer dropdown', projectParent.value === custOpt.value && !projectParent.disabled);
projectParent.value = globex.id;
projectParent.dispatchEvent(new window.Event('change', { bubbles: true }));
check('changing project customer prefills its currency and rate',
  window.document.getElementById('project-currency').value === 'USD'
  && window.document.getElementById('project-rate').value === '45.50');
projectParent.value = custOpt.value;
projectParent.dispatchEvent(new window.Event('change', { bubbles: true }));
check('project currency prefilled from customer', window.document.getElementById('project-currency').value === 'EUR');
check('project rate prefilled from customer default', window.document.getElementById('project-rate').value === '60.00');
window.document.getElementById('project-currency').value = '';
window.document.getElementById('project-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
check('invalid project keeps its popup open with an error',
  projectDialog.open && !window.document.getElementById('project-error').hidden);
window.document.getElementById('project-cancel').click();
check('project Cancel closes without saving', !projectDialog.open);
window.document.getElementById('project-new').click();
// Create a project through the form with an override rate.
window.document.getElementById('project-code').value = 'mkt-2';
window.document.getElementById('project-rate').value = '95.00';
window.document.getElementById('project-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the project form to save MKT-2');
const projs = (await (await fetch(BASE + `/api/customers/${custOpt.value}/projects`)).json()).projects;
const mkt = projs.find((p) => p.code === 'MKT-2');
check('project form created MKT-2 with prefilled EUR + override rate', mkt && mkt.currency === 'EUR' && mkt.rate_minor === 9500);
check('project save closes popup and restores toolbar focus',
  !projectDialog.open && window.document.activeElement.id === 'project-new');

// ---- TASK MANAGER (#38): add a task to MKT-2, then log time against it ----
// settle() drains the POST the form started, but the table rebuild is the *next*
// request: await the row this block edits, not merely a quiet moment (#265).
await waitFor(() => [...window.document.querySelectorAll('#project-table tbody tr')]
  .some((r) => r.cells[0].textContent === 'MKT-2'), {
  message: 'the Projects table to render the saved MKT-2 row',
});
const projRows = [...window.document.querySelectorAll('#project-table tbody tr')];
const mktRow = projRows.find((r) => r.cells[0].textContent === 'MKT-2');
const projectEdit = [...mktRow.querySelectorAll('button')].find((button) => button.textContent === 'Edit');
projectEdit.click();
check('project Edit opens its populated popup',
  projectDialog.open && window.document.getElementById('project-code').value === 'MKT-2'
  && window.document.getElementById('project-dialog-title').textContent === 'Edit project');
check('editing a project locks its parent customer', projectParent.disabled && projectParent.value === custOpt.value);
projectDialog.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
check('project Escape closes its popup', !projectDialog.open);
const tasksBtn = [...mktRow.querySelectorAll('button')].find((b) => b.textContent === 'Tasks');
tasksBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
// Same weak-predicate shape as the Projects action above: the checks read the
// rendered scoped state (both pickers, the scope label, the empty state), so
// await that render rather than the panel plus one picker.
const tasksScopedToMkt2 = () => !byId('panel-tasks').hidden
  && byId('task-filter-customer').value === custOpt.value
  && byId('task-filter-project').value === 'MKT-2'
  && byId('task-scope-label') === null
  && !byId('tasks-empty-state').hidden;
await waitFor(tasksScopedToMkt2, {
  message: 'the Tasks section to render scoped to TatuTime / MKT-2',
});
check('project row Tasks action opens the Tasks section with both filters set',
  !window.document.getElementById('panel-tasks').hidden
  && window.document.getElementById('task-filter-customer').value === custOpt.value
  && window.document.getElementById('task-filter-project').value === 'MKT-2'
  && window.document.getElementById('task-scope-label') === null);
{ // #182-follow-up: both task filters offer an "all" scope, so clearing the
  // customer widens the list instead of blocking it.
  const custSel = window.document.getElementById('task-filter-customer');
  custSel.value = '';
  custSel.dispatchEvent(new window.Event('change', { bubbles: true }));
  const projSel = window.document.getElementById('task-filter-project');
  await waitFor(() => projSel.value === '' && projSel.options[0].textContent === 'All projects'
    && /all customers and projects/i.test(byId('live-region').textContent), {
    message: 'clearing the customer to widen the task list to every customer',
  });
  check('clearing the customer widens the list and keeps the project pick usable',
    projSel.value === '' && projSel.disabled === false
    && custSel.options[0].textContent === 'All customers'
    && projSel.options[0].textContent === 'All projects'
    && /all customers and projects/i.test(byId('live-region').textContent)
    && !byId('tasks-empty-state').hidden
    && /No tasks yet/.test(byId('tasks-empty-state').textContent));
  custSel.value = custOpt.value;
  custSel.dispatchEvent(new window.Event('change', { bubbles: true }));
  await waitFor(() => [...byId('task-filter-project').options].some((o) => o.value === 'MKT-2'), {
    message: 're-selecting the customer to repopulate its project choices',
  });
  projSel.value = 'MKT-2';
  projSel.dispatchEvent(new window.Event('change', { bubbles: true }));
  await waitFor(() => /No tasks on this project yet/.test(byId('tasks-empty-state').textContent), {
    message: 'the scoped task list to render its empty state',
  });
  check('re-selecting the scoped project restores its scoped state',
    !window.document.getElementById('tasks-empty-state').hidden
    && /No tasks on this project yet/.test(window.document.getElementById('tasks-empty-state').textContent)
    && window.document.getElementById('task-scope-label') === null);
}
const taskDialog = window.document.getElementById('task-dialog');
window.document.getElementById('task-new').click();
await waitFor(() => dialogOpen(taskDialog) && byId('task-dialog-parent').textContent === 'TatuTime / MKT-2', {
  message: 'the task popup to open with its customer and project path',
});
check('+ Task opens its popup with the customer/project path',
  taskDialog.open && window.document.getElementById('task-dialog-parent').textContent === 'TatuTime / MKT-2'
  && window.document.activeElement.id === 'task-code');
const taskCustomer = window.document.getElementById('task-parent-customer');
const taskProject = window.document.getElementById('task-parent-project');
check('task popup preselects customer and project dropdowns',
  taskCustomer.value === custOpt.value && taskProject.value === 'MKT-2');
taskCustomer.value = globex.id;
taskCustomer.dispatchEvent(new window.Event('change', { bubbles: true }));
await waitFor(() => ![...taskProject.options].some((option) => option.value === 'MKT-2'), {
  message: 'changing the task customer to drop the unrelated project option',
});
check('changing task customer clears unrelated project options',
  ![...taskProject.options].some((option) => option.value === 'MKT-2'));
taskCustomer.value = custOpt.value;
taskCustomer.dispatchEvent(new window.Event('change', { bubbles: true }));
await waitFor(() => [...taskProject.options].some((option) => option.value === 'MKT-2'), {
  message: 're-selecting TatuTime to restore the MKT-2 project option',
});
taskProject.value = 'MKT-2';
window.document.getElementById('task-code').value = 't1';
window.document.getElementById('task-name').value = 'Sprint';
check('task popup has no rate or currency override controls',
  !window.document.getElementById('task-rate') && !window.document.getElementById('task-currency'));
window.document.getElementById('task-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the task form to save T1');
const tasks = (await (await fetch(BASE + `/api/customers/${custOpt.value}/projects/MKT-2/tasks`)).json()).tasks;
const t1 = tasks.find((t) => t.code === 'T1');
check('task created without billing override fields',
  t1 && !('rate_minor' in t1) && !('currency' in t1));
check('task save closes its popup', !taskDialog.open);
const taskEdit = [...window.document.querySelectorAll('#task-table tbody button')].find((button) => button.textContent === 'Edit');
taskEdit.click();
await waitFor(() => taskDialog.open && byId('task-code').value === 'T1', {
  message: 'task Edit to open its populated popup',
});
check('task Edit opens its populated popup',
  taskDialog.open && window.document.getElementById('task-code').value === 'T1');
check('editing a task locks its parent dropdowns', taskCustomer.disabled && taskProject.disabled);
taskDialog.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
check('task Escape closes its popup', !taskDialog.open);

// Entry form: choose MKT-2 -> task picker loads T1 -> log 1h against it.
const custSel2 = window.document.getElementById('entry-customer');
custSel2.value = custOpt.value;
custSel2.dispatchEvent(new window.Event('change', { bubbles: true }));
await waitFor(() => [...byId('entry-project').options].some((o) => o.value === 'MKT-2'), {
  message: 'the entry project picker to load MKT-2',
});
const projSel = window.document.getElementById('entry-project');
projSel.value = 'MKT-2';
projSel.dispatchEvent(new window.Event('change', { bubbles: true }));
await waitFor(() => [...byId('entry-task').options].some((o) => o.value === 'T1'), {
  message: 'the entry task picker to load T1',
});
const taskSel = window.document.getElementById('entry-task');
check('entry task picker loaded T1', [...taskSel.options].some((o) => o.value === 'T1'));
taskSel.value = 'T1';
window.document.getElementById('entry-date').value = '2026-12-01';
window.document.getElementById('entry-hours').value = '1';
window.document.getElementById('entry-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the task-based entry to save');
const dec = (await (await fetch(BASE + '/api/entries?date=2026-12-01')).json()).entries;
check('entry logged against task T1', dec.some((e) => e.task_code === 'T1'));

// ---- INVOICES (#8): create a draft for TatuTime's billable work with the
// tracked-work wizard -- the legacy direct draft generator is gone (#349) --
// then issue it and confirm the invoiced entry is locked.
const tabInv = window.document.getElementById('tab-invoices');
tabInv.dispatchEvent(new window.Event('click', { bubbles: true }));
await settle('the Invoices section to load before opening the wizard');
window.eval('iwOpen()');
await waitFor(() => dialogOpen(byId('invoice-wizard')), {
  message: 'the + Invoice action to open the tracked-work wizard modal',
});
byId('iw-customer').value = custOpt.value;
byId('iw-next').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => !byId('iw-step2').hidden, { message: 'the wizard to advance to step 2' });
byId('iw-preset').value = 'custom';
byId('iw-preset').dispatchEvent(new window.Event('change', { bubbles: true }));
byId('iw-from').value = '2026-12-01';
byId('iw-from').dispatchEvent(new window.Event('change', { bubbles: true }));
await settle('the wizard period to reload from the new start date');
byId('iw-to').value = '2026-12-31';
byId('iw-to').dispatchEvent(new window.Event('change', { bubbles: true }));
await waitFor(() => !!byId('iw-p-MKT-2'), {
  message: 'the wizard to list the MKT-2 project with its December work',
});
byId('iw-p-MKT-2').checked = true;
byId('iw-next').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => !byId('iw-step3').hidden, { message: 'the wizard to reach the review step' });
byId('iw-save').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => !dialogOpen(byId('invoice-wizard')), {
  message: 'the wizard to close after saving the TatuTime draft',
});
await settle('the saved draft to reach the invoice register');
const invs = (await (await fetch(BASE + '/api/invoices')).json()).invoices;
const custInv = invs.find((i) => i.customer_id === custOpt.value);
check('draft invoice generated', !!custInv && custInv.status === 'draft');
check('invoice total reflects billable work (MKT-2 1h x 95 = 95.00)', custInv && custInv.total_minor === 9500);
// Issue it via the API and confirm the invoiced entry is now locked.
const issueRes = await fetch(`${BASE}/api/invoices/${custInv.id}/issue`, { method: 'POST', headers: { Cookie: SESSION_COOKIE } });
check('invoice issues', issueRes.status === 200);
const invoicedEntryId = custInv.lines[0].entry_id;
const editRes = await fetch(`${BASE}/api/entries/${invoicedEntryId}`, {
  method: 'PUT',
  headers: { 'content-type': 'application/json', Cookie: SESSION_COOKIE },
  body: JSON.stringify({ date: '2026-12-01', customer_id: custOpt.value, project_code: 'MKT-2', hours: 1 }),
});
check('issuing locks the invoiced entry (edit -> 409)', editRes.status === 409);

// ---- INVOICED TIME IN THE TIMESHEET VIEWS: the row loses its actions and
// carries a lock that links to the invoice (permanent freeze). The lock
// index has a 5s TTL and the issue happened over fetch, so the predicate
// keeps bouncing renders until the fresh locks arrive. ----
{
  window.document.getElementById('tab-timesheet').dispatchEvent(new window.Event('click', { bubbles: true }));
  window.document.getElementById('ts-day').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the day view to render');
  // Walk the hidden day cursor to the invoiced date by real button clicks
  // (date arithmetic on the inputs' own values — no wall-clock races).
  const diffDays = Math.round(
    (Date.parse('2026-12-01T00:00:00Z') - Date.parse(`${byId('day-date').value}T00:00:00Z`)) / 86400000,
  );
  const fwd = diffDays >= 0;
  const btn = window.document.getElementById(fwd ? 'day-next' : 'day-prev');
  const back = window.document.getElementById(fwd ? 'day-prev' : 'day-next');
  for (let i = 0; i < Math.abs(diffDays); i += 1) btn.dispatchEvent(new window.Event('click', { bubbles: true }));
  let lockLink = null;
  await waitFor(() => {
    // bounce one render per poll so the expiring lock TTL gets re-read
    btn.dispatchEvent(new window.Event('click', { bubbles: true }));
    back.dispatchEvent(new window.Event('click', { bubbles: true }));
    const row = [...window.document.querySelectorAll('#day-table tbody tr')]
      .find((r) => (r.querySelector('.entry-project') || {}).textContent?.includes('MKT-2'));
    lockLink = row && [...row.querySelectorAll('button')]
      .find((b) => b.textContent === custInv.number && b.getAttribute('data-icon') === 'lock-locked');
    return !!lockLink;
  }, { timeoutMs: 15000, message: 'the invoiced day row to swap its actions for the invoice lock link' });
  const dayRow = lockLink.closest('tr');
  check('invoiced day row hides Edit/Delete',
    ![...dayRow.querySelectorAll('button')].some((b) => ['Edit', 'Delete'].includes(b.textContent)));
  check('invoiced day row shows a lock naming its invoice',
    lockLink.getAttribute('title').includes(custInv.number));
  // The day table and the week strip are rendered by separate async paths, so
  // wait for the strip to catch up instead of asserting on the first pass --
  // this is the race that intermittently failed the gui-test job.
  await waitFor(
    () => !!window.document.querySelector(
      '#week-strip .ws-day[data-date="2026-12-01"] .p-icon--lock-locked'),
    { timeoutMs: 15000, message: 'the week strip day box to wear the invoice lock' },
  );
  check('week strip day box wears the lock',
    !!window.document.querySelector('#week-strip .ws-day[data-date="2026-12-01"] .p-icon--lock-locked'));
  // The lock jumps to the Invoices panel and opens exactly that invoice.
  lockLink.dispatchEvent(new window.Event('click', { bubbles: true }));
  // #349: the preview region is PDF-only, so the invoice's identity is carried
  // by the framed document's accessible name (the iframe title), not a facts list.
  const previewFrameTitle = () => {
    const f = byId('ip-frame');
    return f ? String(f.getAttribute('title') || '') : '';
  };
  await waitFor(() => byId('invoice-preview').hidden === false
    && previewFrameTitle().includes(custInv.number), {
    timeoutMs: 15000, message: 'the lock link to open the invoice preview',
  });
  check('the lock opens its invoice (#133 preview)',
    byId('invoice-preview').hidden === false && previewFrameTitle().includes(custInv.number));
  window.document.getElementById('ip-close').dispatchEvent(new window.Event('click', { bubbles: true }));
  // Week grid: the invoiced row carries the same invoice link by its total.
  // week-date has a real change listener (boot.js), so aim it at the week.
  window.document.getElementById('ts-week').dispatchEvent(new window.Event('click', { bubbles: true }));
  let weekLock = null;
  await waitFor(() => {
    const wd = byId('week-date');
    wd.value = '2026-12-01';
    wd.dispatchEvent(new window.Event('change', { bubbles: true }));
    const row = [...window.document.querySelectorAll('#week-table tbody tr')]
      .find((r) => (r.querySelector('.entry-project') || {}).textContent?.includes('MKT-2'));
    weekLock = row && [...row.querySelectorAll('button')].find((b) => b.textContent === custInv.number);
    return !!weekLock;
  }, { timeoutMs: 15000, message: 'the week grid to link its invoiced row' });
  check('week grid invoiced row links its lock to the invoice', !!weekLock);
  // Calendar: step toward December 2026 from whatever month is shown (the
  // first click initialises from the day cursor, so walk by comparison).
  window.document.getElementById('ts-cal').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the calendar to render');
  const monthIdx = (label) => {
    const m = /([A-Za-z]{3}) (\d{4})/.exec(label || '');
    if (!m) return null;
    const i = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec']
      .indexOf(m[1]);
    return i < 0 ? null : i + 1 + 12 * Number(m[2]);
  };
  const wantMonth = 12 + 12 * 2026;
  for (let i = 0; i < 30; i += 1) {
    const cur = monthIdx(byId('cal-label').textContent);
    if (cur === wantMonth) break;
    const back = cur !== null && cur > wantMonth;
    window.document.getElementById(back ? 'cal-prev' : 'cal-next')
      .dispatchEvent(new window.Event('click', { bubbles: true }));
    await settle('the calendar to step a month');
  }
  check('calendar reached Dec 2026', /Dec 2026/.test(byId('cal-label').textContent));
  await waitFor(() => !!window.document.querySelector('#cal-grid .p-icon--lock-locked'), {
    timeoutMs: 15000, message: 'the invoiced calendar day to wear the lock',
  });
  check('calendar day cell shows the lock for invoiced time',
    !!window.document.querySelector('#cal-grid .p-icon--lock-locked'));
  window.document.getElementById('ts-day').dispatchEvent(new window.Event('click', { bubbles: true }));
}

// ---- INVOICE PDF (#113): archived at issue, downloadable, hinted in JSON ----
const issuedBody = await issueRes.clone().json();
check('issue persists the pdf hint', issuedBody.pdf && /^INV-\d+\.pdf$/.test(issuedBody.pdf.filename) && issuedBody.pdf.sha256.length === 64 && issuedBody.pdf.bytes > 100);
const pdfRes = await fetch(`${BASE}/api/invoices/${custInv.id}/pdf`, { headers: { Cookie: SESSION_COOKIE } });
const pdfHead = new Uint8Array(await pdfRes.arrayBuffer().then((b) => b.slice(0, 8)));
check(
  'GET /invoices/{id}/pdf serves the archived PDF',
  pdfRes.status === 200
  && (pdfRes.headers.get('content-type') || '').includes('application/pdf')
  && String.fromCharCode(...pdfHead) === '%PDF-1.4',
);
check('PDF download names the file by invoice number', /filename="INV-\d+\.pdf"/.test(pdfRes.headers.get('content-disposition') || ''));

// ---- GET PAID: the customer's own payment details, set through the
// ---- customer edit dialog, drive the invoice's Get paid box. No
// ---- hosted-checkout provider exists anywhere by design. ----
{
  window.document.getElementById('tab-customers').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => [...window.document.querySelectorAll('#customer-table tbody button')]
    .some((b) => b.textContent === 'Edit' && b.closest('tr').textContent.includes('TatuTime')), {
    message: 'the customer table to render TatuTime with its Edit button',
  });
  const custEdit = [...window.document.querySelectorAll('#customer-table tbody button')]
    .find((b) => b.textContent === 'Edit' && b.closest('tr').textContent.includes('TatuTime'));
  custEdit.dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => dialogOpen(byId('customer-dialog')), { message: 'the customer edit dialog to open' });
  window.document.getElementById('pay-bank-name').value = 'Tatu Bank';
  window.document.getElementById('pay-bank-address').value = '1 Bank Street';
  window.document.getElementById('pay-account-name').value = 'TatuTime';
  window.document.getElementById('pay-account-number').value = '000000000000';
  window.document.getElementById('pay-account-type').value = 'Checking';
  window.document.getElementById('pay-routing-number').value = '000000000';
  window.document.getElementById('pay-iban').value = 'EX000000000000000000';
  window.document.getElementById('pay-reference').value = 'Invoice number';
  window.document.getElementById('pay-instructions').value = 'Bank transfer in EUR, please.';
  window.document.getElementById('customer-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await settle('the payment details on TatuTime to save');
  const custAfter = (await (await fetch(BASE + '/api/customers', { headers: { Cookie: SESSION_COOKIE } })).json()).customers.find((c) => c.name === 'TatuTime');
  check('customer form saved payment details',
    !!custAfter && !!custAfter.payment_details && custAfter.payment_details.iban === 'EX000000000000000000'
    && custAfter.payment_details.bank_address === '1 Bank Street'
    && custAfter.payment_details.account_type === 'Checking'
    && custAfter.payment_details.routing_number === '000000000');
}

// ---- INVOICE DETAIL (#133/#349): a rendered PDF, the Get paid box and the activity history ----
{
  // Re-pull the table so the rows reflect the API-side issue (the invoice was
  // issued over fetch, not through the UI).
  window.document.getElementById('tab-invoices').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => [...window.document.querySelectorAll('#invoice-table tbody button')]
    .some((b) => b.textContent === 'Open' && b.closest('tr').textContent.includes(custInv.number)), {
    message: 'the issued invoice row to offer Open',
  });
  check('invoice rows offer an Open action (#624)',
    [...window.document.querySelectorAll('#invoice-table tbody button')]
      .some((b) => b.textContent === 'Open' && b.closest('tr').textContent.includes(custInv.number)));
  await openDetailFor(custInv.number);
  // #349: the preview region frames the rendered PDF -- fetched from
  // /invoices/{id}/pdf/preview and framed from a client-side blob: URL (the
  // global X-Frame-Options DENY is why the API path is not framed directly).
  // jsdom's URL stub mints "blob:jsdom-stub", enough to assert the frame; the
  // real render is covered by the Firefox gate.
  await waitFor(() => byId('invoice-preview').hidden === false
    && byId('ip-frame') !== null, {
    message: 'the detail panel to frame the rendered invoice PDF',
  });
  const panel = window.document.getElementById('invoice-preview');
  check('preview panel opens on selection (#133)', panel.hidden === false);
  check('the preview is PDF-only: no facts readout beside the document (#349)',
    !window.document.getElementById('ip-facts'));
  check('the framed document names its invoice (#133/#349)',
    String(byId('ip-frame').getAttribute('title')).includes(custInv.number));
  const frame = window.document.getElementById('ip-frame');
  check('the preview region frames only the rendered PDF, from a blob: URL (#349)',
    !!frame && String(byId('ip-open-pdf').getAttribute('href')).startsWith('blob:')
    && byId('ip-pdf').children.length === 1 && byId('ip-preview-actions').children.length === 2
    && byId('ip-pdf-state').hidden === true);
  check('the panel heading names the invoice via its accessible name (#349/#624)',
    panel.getAttribute('aria-labelledby') === 'ip-title'
    && panel.querySelector('.ip-title').textContent === `Invoice ${custInv.number}`);
  // #354 adds the invoice's frozen subject as a plain-text subtitle; the old
  // letter HTML preview is still gone. Assert the exact frozen text (never
  // injected markup) rather than only the element's presence.
  check('the frozen subject is a plain-text subtitle and no letter HTML preview remains (#354)',
    !!byId('ip-subject')
    && byId('ip-subject').querySelectorAll('*').length === 0
    && byId('ip-subject').hidden === false
    && byId('ip-subject').textContent === String(issuedBody.subject || '').trim()
    && !byId('ip-letter'));
  // The history is GET /invoices/{id}/timeline, newest-first, appended as text:
  // the description, the actor, then "on <Mon D, YYYY> at <h:mm AM/PM>".
  await waitFor(() => byId('ip-timeline').querySelectorAll('li').length > 0, {
    message: 'the invoice history to render',
  });
  const first = byId('ip-timeline').querySelector('li');
  const when = first.querySelector('.ip-tl-when time');
  check('history renders the description, actor and the human timestamp (#349)',
    first.querySelector('.ip-tl-desc').textContent.length > 0
    && first.querySelector('.ip-tl-actor').textContent.length > 0
    && /^on [A-Z][a-z]{2} \d{1,2}, \d{4} at \d{1,2}:\d{2} (AM|PM)$/.test(when.textContent));
  check('each timestamp keeps its machine-readable RFC 3339 value (#349)',
    /^\d{4}-\d{2}-\d{2}T/.test(when.getAttribute('datetime') || ''));
  check('history text is never injected markup (#349)',
    first.querySelector('.ip-tl-desc').children.length === 0
    && first.querySelector('.ip-tl-actor').children.length === 0);
  check('issued invoice offers Download (the archived PDF) from the preview (#113)',
    window.document.getElementById('ip-download').hidden === false);
  const getpaid = window.document.getElementById('ip-getpaid');
  check('issued invoice preview shows the Get paid box',
    getpaid.hidden === false && getpaid.textContent.includes('Get paid'));
  check('Get paid box states the outstanding balance',
    window.document.getElementById('ip-getpaid-facts').textContent.includes('Outstanding'));
  const payBox = window.document.getElementById('ip-getpaid-pay').textContent;
  check('Get paid box pulls in the customer payment details',
    payBox.includes('Tatu Bank') && payBox.includes('IBAN') && payBox.includes('EX000000000000000000')
    && payBox.includes('1 Bank Street') && payBox.includes('Checking')
    && payBox.includes('000000000')
    && window.document.getElementById('ip-getpaid-instr').textContent.includes('Bank transfer in EUR'));
  check('Get paid box offers manual settlement, never a provider button',
    window.document.getElementById('ip-record-payment').hidden === false
    && window.document.getElementById('ip-record-payment').textContent === 'Record payment'
    && !/stripe|paypal|pay now|checkout/i.test(getpaid.textContent));
  panel.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  await waitFor(() => panel.hidden === true, { message: 'Escape to close the preview' });
  check('Escape closes the preview (#133)', panel.hidden === true);
  check('closing the panel releases the frame and the history (#349)',
    byId('ip-pdf').querySelectorAll('*').length === 0 && byId('ip-timeline').querySelectorAll('li').length === 0);
  await showAllInvoices(); // #135 default Open tab hides drafts
  // A draft now has a real preview: the endpoint renders on demand, so the old
  // "no PDF for a draft" dead end is gone and only the *archived*-PDF download
  // stays hidden.
  await fetch(BASE + '/api/entries', {
    method: 'POST',
    headers: { 'content-type': 'application/json', Cookie: SESSION_COOKIE, 'X-CSRF-Protection': '1' },
    body: JSON.stringify({ date: '2029-01-05', customer_id: custOpt.value, project_code: 'P-9', hours: 1 }),
  });
  const draft = await (await fetch(BASE + '/api/invoices', {
    method: 'POST',
    headers: { 'content-type': 'application/json', Cookie: SESSION_COOKIE, 'X-CSRF-Protection': '1' },
    body: JSON.stringify({ customer_id: custOpt.value, from: '2029-01-01', to: '2029-01-31' }),
  })).json();
  window.document.getElementById('tab-invoices').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => [...window.document.querySelectorAll('#invoice-table tbody button')]
    .some((b) => b.textContent === 'Open' && b.closest('tr').textContent.includes(draft.number)), {
    message: 'the draft invoice row to offer Open',
  });
  await openDetailFor(draft.number);
  await waitFor(() => byId('ip-download').hidden === true
    && byId('ip-frame') !== null, {
    message: 'the draft preview to render the live PDF and hide the archived-PDF download',
  });
  check('a draft has a real rendered preview (#349)',
    byId('ip-download').hidden === true
    && String(byId('ip-open-pdf').getAttribute('href')).startsWith('blob:')
    && byId('ip-pdf-state').hidden === true);
  check('draft invoice hides the Get paid box (#357)', byId('ip-getpaid').hidden === true);
  // The detail panel renders the PDF and the timeline as two concurrent
  // fetches; wait for the entry this check reads instead of racing the fetch
  // that may not have resolved with the PDF yet (#265).
  await waitFor(() => /Invoice created\./.test(byId('ip-timeline').textContent), {
    message: 'the draft history to render its creation entry',
  });
  check('a draft history renders its creation entry (#349)',
    /Invoice created\./.test(byId('ip-timeline').textContent));
  // Mark as sent on a draft is refused (409) and reported plainly (#349).
  byId('ip-mark-sent').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => /Cannot mark as sent/.test(byId('live-region').textContent), {
    message: 'the draft refusal of Mark as sent to be announced',
  });
  check('Mark as sent reports the draft 409 honestly (#349)',
    /issue the invoice before marking it as sent/.test(byId('live-region').textContent));
  // cleanup: delete the draft so later checks see the expected list
  await fetch(BASE + `/api/invoices/${draft.id}`, { method: 'DELETE', headers: { Cookie: SESSION_COOKIE, 'X-CSRF-Protection': '1' } });
}


// ---- CALENDAR VIEW (#140): month grid of logged time ----
{
  await fetch(BASE + '/api/entries', {
    method: 'POST',
    headers: { 'content-type': 'application/json', Cookie: SESSION_COOKIE, 'X-CSRF-Protection': '1' },
    body: JSON.stringify({ date: '2026-12-25', customer_id: custOpt.value, project_code: 'P-9', hours: 3.5, note: 'xmas call' }),
  });
  window.document.getElementById('ts-cal').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => byId('panel-calendar').hidden === false, { message: 'the calendar month grid to show' });
  const calPanel = window.document.getElementById('panel-calendar');
  check('calendar tab shows the month grid (#140)', calPanel.hidden === false);
  // Navigate to Dec 2026 (initial month follows the displayed day; walk forward).
  let guard = 0;
  while (!window.document.getElementById('cal-label').textContent.includes('Dec 2026') && guard < 24) {
    const label = window.document.getElementById('cal-label').textContent;
    window.document.getElementById('cal-next').dispatchEvent(new window.Event('click', { bubbles: true }));
    await waitFor(() => window.document.getElementById('cal-label').textContent !== label, {
      message: 'the calendar to render the next month',
    });
    guard += 1;
  }
  check('month navigation reaches Dec 2026 (#140)',
    window.document.getElementById('cal-label').textContent.includes('Dec 2026'));
  await waitFor(() => [...calPanel.querySelectorAll('td.cal-cell.has button')]
    .some((b) => (b.getAttribute('aria-label') || '').includes('25 Dec 2026')), {
    message: 'the Dec 2026 grid to render the 25 Dec entry',
  });
  const xmas = [...calPanel.querySelectorAll('td.cal-cell.has button')]
    .find((b) => (b.getAttribute('aria-label') || '').includes('25 Dec 2026'));
  check('day cell shows the day total, not the entries (#140)',
    !!xmas && xmas.querySelector('.cal-hours')?.textContent.trim() === '3:30'
    && xmas.querySelectorAll('.cal-chip, .cal-entry').length === 0);
  check('the month readout is a labelled "Total hours" value (#140)',
    /^\d+:\d{2}$/.test(window.document.getElementById('cal-total').textContent)
    && window.document.querySelector('.cal-total-label')?.textContent.trim() === 'Total hours');
  if (xmas) {
    xmas.dispatchEvent(new window.Event('click', { bubbles: true }));
    await waitFor(() => byId('ts-day').getAttribute('aria-selected') === 'true'
      && byId('day-date').value === '2026-12-25'
      && /Opened 2026-12-25/.test(byId('live-region').textContent), {
      message: 'the clicked calendar day to hand over to the Day view',
    });
    check('clicking a day hands over to the Day view (#140)',
      window.document.getElementById('ts-day').getAttribute('aria-selected') === 'true'
      && window.document.getElementById('day-date').value === '2026-12-25'
      && /Opened 2026-12-25/.test(window.document.getElementById('live-region').textContent));
  }
  const empty = [...calPanel.querySelectorAll('td.cal-cell:not(.has) .cal-plain')].length;
  check('entry-less days render plain (#140)', empty > 20);
  const curMonth = new Date().toISOString().slice(0, 7);
  const curMonthName = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'][Number(curMonth.slice(5, 7)) - 1];
  check('the month bar mirrors the Day/Week bar and the Today button is gone (#140)',
    window.document.getElementById('cal-month').parentElement.className.includes('day-end')
    && window.document.getElementById('cal-label').parentElement.className.includes('day-nav')
    && !window.document.getElementById('cal-today'));
  window.document.getElementById('cal-month').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => byId('cal-label').textContent.includes(curMonthName), {
    message: `Return to this month to jump back to the current month (${curMonthName})`,
  });
  check('Return to this month jumps to the current month (#140)',
    window.document.getElementById('cal-label').textContent.includes(curMonthName));
  // #231: with the Calendar segment active, leave Timesheets via the sidebar rail.
  // The panel sat *outside* panel-timesheet once, so nothing hid it and the month
  // grid stayed visible on every section. jsdom's `hidden` does not inherit, so
  // assert both halves: the panel nests inside the section, and navigation hides
  // the section.
  window.document.getElementById('ts-cal').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => !byId('panel-calendar').hidden && byId('panel-calendar').closest('#panel-timesheet') !== null, {
    message: 'the calendar segment panel to nest inside the timesheet section',
  });
  check('calendar segment panel nests inside the timesheet section (#231)',
    window.document.getElementById('panel-calendar').closest('#panel-timesheet') !== null
    && window.document.getElementById('panel-calendar').hidden === false);
  window.document.getElementById('tab-invoices').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => byId('panel-timesheet').hidden === true, {
    message: 'navigating away to hide the timesheet section',
  });
  check('navigating away hides the timesheet section that contains the calendar (#231)',
    window.document.getElementById('panel-timesheet').hidden === true);
  window.document.getElementById('tab-timesheet').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => !byId('panel-timesheet').hidden && !byId('panel-calendar').hidden
    && byId('ts-cal').getAttribute('aria-selected') === 'true', {
    message: 'returning to Timesheets to keep the calendar segment selected',
  });
  check('returning to Timesheets keeps the calendar segment selected and shown (#231)',
    window.document.getElementById('panel-timesheet').hidden === false
    && window.document.getElementById('panel-calendar').hidden === false
    && window.document.getElementById('ts-cal').getAttribute('aria-selected') === 'true');
  window.document.getElementById('ts-week').dispatchEvent(new window.Event('click', { bubbles: true }));
}

// ---- FIELD LABELS + CATALOG (#147) ----
{
  window.document.getElementById('tab-settings').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => [...window.document.querySelectorAll('#settings-tabs [role="tab"]')].map((tab) => tab.id).join(',') ===
    'settings-tab-users,settings-tab-company,settings-tab-backup,settings-tab-invoice-template,settings-tab-catalog,settings-tab-expenses,settings-tab-email,settings-tab-import,settings-tab-security', {
    message: 'the Settings section to render its tab bar',
  });
  check('Settings tab bar lists the nine focused sections in order',
    [...window.document.querySelectorAll('#settings-tabs [role="tab"]')].map((tab) => tab.id).join(',') ===
    'settings-tab-users,settings-tab-company,settings-tab-backup,settings-tab-invoice-template,settings-tab-catalog,settings-tab-expenses,settings-tab-email,settings-tab-import,settings-tab-security');
  check('Settings opens on Users by default',
    window.document.getElementById('settings-tab-users').getAttribute('aria-selected') === 'true'
    && !window.document.getElementById('settings-panel-users').hidden
    && window.document.getElementById('settings-panel-security').hidden);
  window.document.getElementById('settings-tab-users').dispatchEvent(new window.Event('click', { bubbles: true }));
  check('Users tab shows the admin-management table',
    window.document.getElementById('settings-tab-users').getAttribute('aria-selected') === 'true'
    && !window.document.getElementById('settings-panel-users').hidden
    && window.document.querySelector('#user-table tbody tr') !== null);
  const userDialog = window.document.getElementById('user-dialog');
  window.document.getElementById('user-new').click();
  check('+ User opens a popup and focuses Name', userDialog.open && window.document.activeElement.id === 'user-name');
  userDialog.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  check('user Escape closes without saving', !userDialog.open);
  window.document.getElementById('user-new').click();
  window.document.getElementById('user-name').value = 'Managed QA';
  window.document.getElementById('user-email').value = 'managed-qa@test.local';
  window.document.getElementById('user-password').value = 'managed-password1';
  window.document.getElementById('user-default-rate').value = '45.67';
  window.document.getElementById('user-cost-rate').value = '12.34';
  window.document.getElementById('user-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await settle('the user form to save the new user');
  const usersResult = await (await fetch(BASE + '/api/users')).json();
  const managed = usersResult.users.find((user) => user.email === 'managed-qa@test.local');
  check('user popup creates exact minor-unit rates and closes',
    managed && managed.default_rate_minor === 4567 && managed.cost_rate_minor === 1234 && !userDialog.open);
  check('user responses never expose password fields', !JSON.stringify(usersResult).includes('password'));
  const userSearch = window.document.getElementById('user-search');
  userSearch.value = 'managed-qa';
  userSearch.dispatchEvent(new window.Event('input', { bubbles: true }));
  check('user name/email search narrows the list', window.document.querySelectorAll('#user-table tbody tr').length === 1);
  const userRoleFilter = window.document.getElementById('user-filter-role');
  userRoleFilter.value = 'admin';
  userRoleFilter.dispatchEvent(new window.Event('change', { bubbles: true }));
  check('user role filter has an honest empty state', !window.document.getElementById('user-empty').hidden);
  userRoleFilter.value = '';
  userRoleFilter.dispatchEvent(new window.Event('change', { bubbles: true }));
  const userAction = (text) => [...window.document.querySelectorAll('#user-table tbody button')].find((button) => button.textContent === text);
  userAction('Edit').click();
  check('user Edit hides and clears the password field', userDialog.open && window.document.getElementById('user-password-field').hidden && !window.document.getElementById('user-password').value);
  window.document.getElementById('user-name').value = 'Managed Updated';
  window.document.getElementById('user-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await waitFor(() => !userDialog.open && window.document.querySelector('#user-table tbody').textContent.includes('Managed Updated'), {
    message: 'the user edit to save, close the popup and re-render the table',
  });
  check('user edit saves and closes', !userDialog.open && window.document.querySelector('#user-table tbody').textContent.includes('Managed Updated'));
  userAction('Change password').click();
  const passwordDialog = window.document.getElementById('user-password-dialog');
  const newPassword = window.document.getElementById('user-new-password');
  check('password change uses an empty masked popup', passwordDialog.open && newPassword.type === 'password' && !newPassword.value);
  newPassword.value = 'short';
  window.document.getElementById('user-password-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await waitFor(() => passwordDialog.open && !byId('user-password-error').hidden, {
    message: 'the short password to keep the popup open with its error',
  });
  check('invalid password stays open with an error', passwordDialog.open && !window.document.getElementById('user-password-error').hidden);
  newPassword.value = 'managed-new-password1';
  window.document.getElementById('user-password-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await waitFor(() => !passwordDialog.open && !newPassword.value, {
    message: 'the successful password change to close and clear the secret',
  });
  check('successful password change closes and clears secret', !passwordDialog.open && !newPassword.value);
  userAction('Deactivate').click();
  await settle('the deactivation to reach the server and re-render the user table');
  const userStatusFilter = window.document.getElementById('user-filter-active');
  userStatusFilter.value = 'false';
  userStatusFilter.dispatchEvent(new window.Event('change', { bubbles: true }));
  // The filter re-renders asynchronously (#265): wait for the deactivated user
  // to appear instead of reading the pre-deactivation DOM, which passed only by
  // luck and crashed (userAction('Activate') undefined) on a loaded runner.
  await waitFor(() => !!userAction('Activate'), {
    message: 'the inactive filter to re-render with the deactivated user',
  });
  check('inactive filter shows deactivated user', !!userAction('Activate'));
  userAction('Activate').click();
  await waitFor(() => !window.document.getElementById('user-empty').hidden, {
    message: 'the inactive results to empty after reactivation',
  });
  check('reactivation removes user from inactive results', !window.document.getElementById('user-empty').hidden);
  userStatusFilter.value = '';
  userStatusFilter.dispatchEvent(new window.Event('change', { bubbles: true }));
  // Same race (#265): the all-status re-render must land before Delete acts.
  await waitFor(() => !!userAction('Delete'), {
    message: 'the all-status re-render to offer the Delete action',
  });
  userAction('Delete').click();
  await waitFor(() => dialogOpen(byId('app-dialog')), { message: 'the delete-user confirm dialog to open' });
  window.document.getElementById('dlg-ok').click();
  await waitFor(() => !window.document.getElementById('user-empty').hidden, {
    message: 'the confirmed deletion to remove the unused user',
  });
  check('confirmed deletion removes unused user', !window.document.getElementById('user-empty').hidden);
  userSearch.value = '';
  userSearch.dispatchEvent(new window.Event('input', { bubbles: true }));
  window.document.getElementById('settings-tab-catalog').dispatchEvent(new window.Event('click', { bubbles: true }));
  check('Catalog tab shows the catalog only',
    window.document.getElementById('settings-tab-catalog').getAttribute('aria-selected') === 'true'
    && !window.document.getElementById('settings-panel-catalog').hidden
    && window.document.getElementById('settings-panel-invoice-template').hidden);
  window.document.getElementById('item-name').value = 'Site visit';
  window.document.getElementById('item-desc').value = 'On-site engineering visit';
  window.document.getElementById('item-price').value = '120.00';
  window.document.getElementById('item-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await settle('the catalog item form to save Site visit');
  const cat = (await (await fetch(BASE + '/api/admin/item-types', { headers: { Cookie: SESSION_COOKIE } })).json()).item_types;
  check('catalog item created via the form (#147)', cat.length === 1 && cat[0].name === 'Site visit' && cat[0].default_price_minor === 12000);
  check('catalog row uses labelled icon actions (#633)',
    window.document.querySelector('#item-table tbody tr td[data-icon-actions="1"] button.btn-icon[aria-label="Edit"]')
    && window.document.querySelector('#item-table tbody tr td[data-icon-actions="1"] button.btn-icon[aria-label="Archive"]')
    && window.document.querySelector('#item-table tbody tr td[data-icon-actions="1"] button.btn-icon[aria-label="Delete"]'));
  window.document.getElementById('settings-tab-invoice-template').dispatchEvent(new window.Event('click', { bubbles: true }));
  check('Invoice template tab shows template and field-label settings',
    window.document.getElementById('settings-tab-invoice-template').getAttribute('aria-selected') === 'true'
    && !window.document.getElementById('settings-panel-invoice-template').hidden
    && window.document.getElementById('settings-panel-catalog').hidden);
  window.document.getElementById('lb-total').value = 'Amount due';
  window.document.getElementById('lb-description').value = 'Work performed';
  window.document.getElementById('template-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await settle('the invoice template to save its field labels');
  const tpl = (await (await fetch(BASE + '/api/admin/invoice-template', { headers: { Cookie: SESSION_COOKIE } })).json()).template;
  check('field labels persist with the template (#147)',
    tpl.labels.total === 'Amount due' && tpl.labels.description === 'Work performed');
  window.document.getElementById('tab-invoices').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => !byId('panel-invoices').hidden, { message: 'the Invoices section to show' });
  window.document.getElementById('manual-new').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => dialogOpen(byId('invoice-editor'))
    && window.document.querySelector('#ed-lines tbody tr') !== null, {
    message: 'the manual invoice modal to open with a line row',
  });
  const edRow = window.document.querySelector('#ed-lines tbody tr');
  const itemSel = edRow.querySelector('select');
  check('editor row offers catalog items (#147)', [...itemSel.options].some((o) => o.textContent.includes('Site visit')));
  itemSel.value = [...itemSel.options].find((o) => o.textContent.includes('Site visit')).value;
  itemSel.dispatchEvent(new window.Event('change', { bubbles: true }));
  await waitFor(() => edRow.querySelectorAll('input[type=number]')[1].value === '120.00', {
    message: 'the catalog selection to prefill the line price',
  });
  const nums = edRow.querySelectorAll('input[type=number]');
  check('catalog selection prefills description and price (#147)',
    edRow.querySelector('input[type=text]').value.includes('On-site') && nums[1].value === '120.00');
  // #349: the editor is a p-modal popup with an explicit Save and Cancel, not an
  // inline p-card whose only way out was a Close link.
  const edDlg = byId('invoice-editor');
  check('manual editor is a p-modal popup with explicit Save and Cancel (#349)',
    edDlg.classList.contains('p-modal') && edDlg.getAttribute('aria-modal') === 'true'
    && byId('ed-save').textContent === 'Save draft' && byId('ed-cancel').textContent === 'Cancel'
    && !byId('ed-save').hasAttribute('hidden') && !byId('ed-cancel').hasAttribute('hidden'));
  const invsPreCancel = (await (await fetch(BASE + '/api/invoices', { headers: { Cookie: SESSION_COOKIE } })).json()).invoices.length;
  byId('ed-cancel').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => dialogOpen(byId('app-dialog')), { message: 'unsaved invoice confirmation' });
  byId('dlg-ok').click();
  await waitFor(() => !dialogOpen(edDlg), { message: 'Cancel to close the manual editor popup' });
  check('Cancel discards the manual draft with no request (#349)',
    (await (await fetch(BASE + '/api/invoices', { headers: { Cookie: SESSION_COOKIE } })).json()).invoices.length === invsPreCancel
    && /nothing was saved/i.test(byId('live-region').textContent));
}

// ---- MANUAL LINES + DRAFT EDITOR (#143) ----
{
  window.document.getElementById('tab-invoices').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the Invoices section to reload before opening the manual editor');
  // #349: the legacy generator that used to prefill this value is gone; the
  // editor's own customer picker carries the choice.
  byId('ed-customer').value = custOpt.value;
  byId('manual-new').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => dialogOpen(byId('invoice-editor')) && byId('invoice-editor').querySelectorAll('tbody tr').length === 1, {
    message: 'the manual editor modal to open with one line row',
  });
  const edPanel = window.document.getElementById('invoice-editor');
  check('manual editor opens as a modal with a line row and Save/Cancel (#143/#349)', dialogOpen(edPanel)
    && edPanel.classList.contains('p-modal')
    && !!edPanel.querySelector('.p-modal__footer #ed-save')
    && !!edPanel.querySelector('.p-modal__footer #ed-cancel')
    && edPanel.querySelectorAll('tbody tr').length === 1);
  const fill = (row, desc, qty, price) => {
    row.querySelector('input[type=text]').value = desc;
    const nums = row.querySelectorAll('input[type=number]');
    nums[0].value = qty;
    nums[1].value = price;
    for (const elx of row.querySelectorAll('input, select')) elx.dispatchEvent(new window.Event('input', { bubbles: true }));
  };
  fill(edPanel.querySelector('tbody tr'), 'Office seat', '2.50', '40.00');
  window.document.getElementById('ed-add').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => edPanel.querySelectorAll('tbody tr').length === 2, {
    message: 'the editor to append a second line row',
  });
  fill([...edPanel.querySelectorAll('tbody tr')][1], 'Setup service', '1.00', '50.00');
  window.document.getElementById('ed-discount').value = '10';
  window.document.getElementById('ed-discount').dispatchEvent(new window.Event('input', { bubbles: true }));
  window.document.getElementById('ed-tax').value = '21';
  window.document.getElementById('ed-tax').dispatchEvent(new window.Event('input', { bubbles: true }));
  await waitFor(() => byId('ed-totals').textContent.includes('163.35'), {
    message: 'the editor totals to recompute with tax and discount',
  });
  const totalsTxt = window.document.getElementById('ed-totals').textContent;
  check('live totals use exact integer math (#143)',
    totalsTxt.includes('150.00') && totalsTxt.includes('-15.00') && totalsTxt.includes('28.35') && totalsTxt.includes('163.35'),
    totalsTxt);
  window.document.getElementById('ed-save').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the manual draft to save');
  const mInvs = (await (await fetch(BASE + '/api/invoices', { headers: { Cookie: SESSION_COOKIE } })).json()).invoices;
  const manual = mInvs.find((i) => i.total_minor === 16335 && i.status === 'draft');
  check('manual draft saved with server-computed totals (#143)', !!manual && manual.lines.length === 2
    && manual.lines[0].amount_minor === 10000 && manual.lines[1].item_kind === 'service');
  check('manual save announced and closed the editor (#143)',
    !dialogOpen(edPanel) && /Draft INV-\d+ saved \(total 163\.35 EUR\)/.test(window.document.getElementById('live-region').textContent));
  check('manual draft locks nothing (entries untouched) (#143)',
    !(await (await fetch(BASE + `/api/invoices/${manual.id}/pdf`, { headers: { Cookie: SESSION_COOKIE } }))).ok);
  // Re-edit the draft through the Edit action and save unchanged.
  window.document.getElementById('tab-invoices').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the invoice table to reload for the draft Edit action');
  await openDetailFor(manual.number);
  const editBtn = [...window.document.querySelectorAll('#ip-row-actions button')]
    .find((b) => b.textContent === 'Edit');
  check('draft detail offers Edit (#143)', !!editBtn);
  editBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => byId('ed-lines').querySelectorAll('tbody tr').length === 2, {
    message: 'the editor to reopen with the stored manual lines',
  });
  check('editor reopens with stored manual lines (#143)',
    window.document.getElementById('ed-lines').querySelectorAll('tbody tr').length === 2
    && [...window.document.querySelectorAll('#ed-lines tbody input[type=text]')].some((x) => x.value === 'Office seat'));
  window.document.getElementById('ed-save').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the idempotent re-save to finish');
  const after = await (await fetch(BASE + `/api/invoices/${manual.id}`, { headers: { Cookie: SESSION_COOKIE } })).json();
  check('idempotent re-save keeps totals (#143)', after.total_minor === 16335 && after.lines.length === 2);
}

// ---- TRACKED-WORK INVOICE WIZARD (#134) ----
{
  for (const [date, hours] of [['2027-03-03', 2], ['2027-03-04', 1]]) {
    await fetch(BASE + '/api/entries', {
      method: 'POST',
      headers: { 'content-type': 'application/json', Cookie: SESSION_COOKIE, 'X-CSRF-Protection': '1' },
      body: JSON.stringify({ date, customer_id: custOpt.value, project_code: 'MKT-2', hours }),
    });
  }
  const invsBefore = (await (await fetch(BASE + '/api/invoices', { headers: { Cookie: SESSION_COOKIE } })).json()).invoices.length;
  // #349: the wizard is opened by the `+ Invoice` action instead of rendering
  // open at boot; the #134 sequence below is otherwise unchanged.
  window.eval('iwOpen()');
  await waitFor(() => dialogOpen(byId('invoice-wizard')), {
    message: 'the + Invoice action to open the tracked-work wizard modal',
  });
  check('+ Invoice opens the tracked-work wizard modal at step 1 (#349)',
    dialogOpen(byId('invoice-wizard'))
    && byId('invoice-wizard').classList.contains('p-modal')
    && byId('iw-step1').hidden === false
    && window.document.activeElement === byId('iw-customer'));
  window.document.getElementById('iw-customer').value = custOpt.value;
  window.document.getElementById('iw-next').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => byId('iw-step2').hidden === false, {
    message: 'the invoice wizard to advance to step 2',
  });
  check('wizard advances to step 2 with period controls (#134)',
    window.document.getElementById('iw-step2').hidden === false
    && !!window.document.getElementById('iw-preset')
    && !!window.document.getElementById('iw-from'));
  window.document.getElementById('iw-preset').value = 'custom';
  window.document.getElementById('iw-preset').dispatchEvent(new window.Event('change', { bubbles: true }));
  window.document.getElementById('iw-from').value = '2027-03-01';
  window.document.getElementById('iw-from').dispatchEvent(new window.Event('change', { bubbles: true }));
  await settle('the wizard period to reload from the new start date');
  window.document.getElementById('iw-to').value = '2027-03-31';
  window.document.getElementById('iw-to').dispatchEvent(new window.Event('change', { bubbles: true }));
  await waitFor(() => !!byId('iw-p-MKT-2'), {
    message: 'the wizard to list the MKT-2 project for the period',
  });
  const cb = window.document.getElementById('iw-p-MKT-2');
  check('wizard finds the March work for MKT-2 (#134)', !!cb && /3\.00/.test(cb.closest('label').textContent));
  cb.checked = true;
  window.document.getElementById('iw-next').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => byId('iw-step3').hidden === false && byId('iw-summary').textContent.includes('285.00'), {
    message: 'the wizard review step to show the grouped 285.00 total',
  });
  const review = window.document.getElementById('iw-summary').textContent + ' | ' + window.document.getElementById('iw-lines').textContent;
  check('review shows grouped lines and the 285.00 total (#134)',
    review.includes('285.00') && /MKT-2/.test(review));
  check('review is step 3 of the wizard (#134)',
    window.document.getElementById('iw-step3').hidden === false
    && window.document.getElementById('iw-save').hidden === false);
  const invsMid = (await (await fetch(BASE + '/api/invoices', { headers: { Cookie: SESSION_COOKIE } })).json()).invoices.length;
  check('preview persisted nothing before Save (#134)', invsMid === invsBefore);
  window.document.getElementById('iw-save').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => byId('iw-step1').hidden === false && !dialogOpen(byId('invoice-wizard')), {
    message: 'the wizard to save the draft, close and reset to step 1',
  });
  const invsAfter = (await (await fetch(BASE + '/api/invoices', { headers: { Cookie: SESSION_COOKIE } })).json()).invoices;
  const wizardDraft = invsAfter.find((i) => i.total_minor === 28500 && i.status === 'draft');
  check('Save creates exactly one draft from the selection (#134)',
    invsAfter.length === invsBefore + 1 && !!wizardDraft && wizardDraft.lines.length === 2);
  await waitFor(() => byId('live-region').textContent.includes(`Draft ${wizardDraft.number} created`)
    && byId('live-region').textContent.includes('Issue'), {
    message: 'the imported draft to finish opening in the editor and announce its identity',
  });
  check('draft save announced without issuing (#134)',
    /Draft INV-\d+ created.*Issue/.test(window.document.getElementById('live-region').textContent));
  // the wizard closed and reset back to step 1
  check('wizard closes and returns to step 1 after save (#134)',
    window.document.getElementById('iw-step1').hidden === false && !dialogOpen(byId('invoice-wizard'))
    && window.document.getElementById('iw-title').textContent.includes('1 of 3'));
}

// ---- RETAINERS (#144): create, add, draw, history, guards ----
{
  window.document.getElementById('tab-invoices').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the Invoices section to reload before creating the retainer');
  // The tools are not offered while unfinished: web/index.html's single
  // `data-advanced-billing="off"` gate hides the whole block. These journeys
  // drive the retained DOM and the API directly, so the #144/#136 logic stays
  // covered without pretending the UI is reachable.
  check('advanced billing tools are hidden from users (#144/#136)',
    window.document.getElementById('advanced-billing').hidden === true
    && window.document.documentElement.getAttribute('data-advanced-billing') === 'off');
  window.document.getElementById('ret-customer').value = custOpt.value;
  window.document.getElementById('ret-customer').dispatchEvent(new window.Event('change', { bubbles: true }));
  await waitFor(() => window.document.getElementById('ret-project').options.length > 1, {
    message: 'the retainer project picker to load the customer projects',
  });
  const projSel = window.document.getElementById('ret-project');
  projSel.value = projSel.options[projSel.options.length - 1].value; // P-9 (seeded by wizard earlier)
  window.document.getElementById('ret-opening').value = '500.00';
  window.document.getElementById('ret-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await waitFor(() => window.document.querySelector('#ret-table tbody tr') !== null, {
    message: 'the created retainer to render in the table',
  });
  let rets = (await (await fetch(BASE + '/api/retainers', { headers: { Cookie: SESSION_COOKIE } })).json()).retainers;
  check('retainer created with opening funds (#144)', rets.length === 1 && rets[0].balance_minor === 50000 && rets[0].status === 'open');
  const row = window.document.querySelector('#ret-table tbody tr');
  check('balance and status render from the ledger (#144)',
    row.textContent.includes('500.00') && /open/i.test(row.textContent));
  check('retainer row uses labelled icon actions (#633)',
    row.querySelector('td[data-icon-actions="1"] button.btn-icon[aria-label="History"]')
    && row.querySelector('td[data-icon-actions="1"] button.btn-icon[aria-label="Add funds"]')
    && row.querySelector('td[data-icon-actions="1"] button.btn-icon[aria-label="Draw funds"]')
    && row.querySelector('td[data-icon-actions="1"] button.btn-icon[aria-label="Close"]'));
  // Draw without a reason must cancel cleanly (no ledger growth).
  row.querySelectorAll('button').forEach((b) => {
    if (b.getAttribute('aria-label') === 'History') b.dispatchEvent(new window.Event('click', { bubbles: true }));
  });
  await waitFor(() => byId('ret-detail').hidden === false && /opening\s\+500\.00/.test(byId('ret-history').textContent), {
    message: 'the retainer history panel to show the opening entry',
  });
  check('history panel shows the opening entry (#144)',
    window.document.getElementById('ret-detail').hidden === false
    && /opening\s\+500\.00/.test(window.document.getElementById('ret-history').textContent));
  window.document.getElementById('ret-detail-close').dispatchEvent(new window.Event('click', { bubbles: true }));
  // Add funds via the dialog flow (amount step then confirm step of draw tested separately).
  row.querySelectorAll('button').forEach((b) => {
    if (b.getAttribute('aria-label') === 'Add funds') b.dispatchEvent(new window.Event('click', { bubbles: true }));
  });
  await waitFor(() => dialogOpen(byId('app-dialog')), { message: 'the add-funds prompt to open' });
  window.document.getElementById('dlg-input').value = '100.00';
  window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the add-funds dialog to commit its ledger entry');
  rets = (await (await fetch(BASE + '/api/retainers', { headers: { Cookie: SESSION_COOKIE } })).json()).retainers;
  check('add funds credits the ledger (#144)', rets[0].balance_minor === 60000);
  // Draw with a reason.
  const row2 = window.document.querySelector('#ret-table tbody tr');
  row2.querySelectorAll('button').forEach((b) => {
    if (b.getAttribute('aria-label') === 'Draw funds') b.dispatchEvent(new window.Event('click', { bubbles: true }));
  });
  await waitFor(() => dialogOpen(byId('app-dialog')), { message: 'the draw-funds prompt to open' });
  window.document.getElementById('dlg-input').value = '25.00';
  window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the draw-funds reason step to open');
  window.document.getElementById('dlg-input').value = 'advance against March work';
  window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the draw to commit and reduce the ledger balance');
  rets = (await (await fetch(BASE + '/api/retainers', { headers: { Cookie: SESSION_COOKIE } })).json()).retainers;
  check('draw reduces balance with reason (#144)', rets[0].balance_minor === 57500
    && /draw recorded/i.test(window.document.getElementById('live-region').textContent));
  // Over-draw is refused by the API and announced.
  row2.querySelectorAll('button').forEach((b) => {
    if (b.getAttribute('aria-label') === 'Draw funds') b.dispatchEvent(new window.Event('click', { bubbles: true }));
  });
  await waitFor(() => dialogOpen(byId('app-dialog')), { message: 'the over-draw prompt to open' });
  window.document.getElementById('dlg-input').value = '999.00';
  window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the over-draw reason step to open');
  window.document.getElementById('dlg-input').value = 'greed';
  window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the refused over-draw to settle');
  rets = (await (await fetch(BASE + '/api/retainers', { headers: { Cookie: SESSION_COOKIE } })).json()).retainers;
  check('overdraw refused, balance intact (#144)', rets[0].balance_minor === 57500
    && /Draw failed/i.test(window.document.getElementById('live-region').textContent));
}

// ---- RECURRING SCHEDULE MANAGEMENT (#136) ----
{
  window.document.getElementById('tab-invoices').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the Invoices section to reload before creating the schedule');
  window.document.getElementById('rec-customer').value = custOpt.value;
  window.document.getElementById('rec-mode').value = 'retainer';
  window.document.getElementById('rec-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await waitFor(() => !byId('rec-error').hidden, {
    message: 'the amount-less retainer schedule to show its inline error',
  });
  check('retainer schedule with 0 amount shows inline error (#136)',
    !window.document.getElementById('rec-error').hidden
    && /retainer/i.test(window.document.getElementById('rec-error').textContent));
  check('rejected schedule persisted nothing (#136)',
    (await (await fetch(BASE + '/api/schedules', { headers: { Cookie: SESSION_COOKIE } })).json()).schedules.length === 0);
  window.document.getElementById('rec-mode').value = 'time';
  window.document.getElementById('rec-cadence').value = 'quarterly';
  window.document.getElementById('rec-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await waitFor(() => [...window.document.querySelectorAll('#rec-table tbody button')].some((b) => b.getAttribute('aria-label') === 'Pause'), {
    message: 'the created schedule to render with its Pause action',
  });
  const recs = (await (await fetch(BASE + '/api/schedules', { headers: { Cookie: SESSION_COOKIE } })).json()).schedules;
  check('schedule created via the form (#136)', recs.length === 1 && recs[0].cadence === 'quarterly' && recs[0].active === true);
  const pauseBtn = [...window.document.querySelectorAll('#rec-table tbody button')].find((b) => b.getAttribute('aria-label') === 'Pause');
  check('active schedule offers Pause (#136)', !!pauseBtn);
  check('schedule row uses labelled icon actions (#633)',
    window.document.querySelector('#rec-table tbody tr td[data-icon-actions="1"] button.btn-icon[aria-label="Pause"]')
    && window.document.querySelector('#rec-table tbody tr td[data-icon-actions="1"] button.btn-icon[aria-label="Delete"]'));
  pauseBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => {
    const row = window.document.querySelector('#rec-table tbody tr');
    return !!row && [...row.querySelectorAll('button')].some((b) => b.getAttribute('aria-label') === 'Resume');
  }, { message: 'the paused schedule row to re-render and offer Resume' });
  check('pause persists and announces (#136)',
    (await (await fetch(BASE + '/api/schedules', { headers: { Cookie: SESSION_COOKIE } })).json()).schedules[0].active === false
    && /paused/i.test(window.document.getElementById('live-region').textContent));
  const row = window.document.querySelector('#rec-table tbody tr');
  check('paused badge + Last billed cursor render (#136)',
    /paused/i.test(row.textContent) && /never/i.test(row.textContent));
  const resumeBtn = [...row.querySelectorAll('button')].find((b) => b.getAttribute('aria-label') === 'Resume');
  resumeBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => {
    const row = window.document.querySelector('#rec-table tbody tr');
    return !!row && [...row.querySelectorAll('button')].some((b) => b.getAttribute('aria-label') === 'Pause');
  }, { message: 'the resumed schedule row to re-render and offer Pause again' });
  check('resume works (#136)',
    (await (await fetch(BASE + '/api/schedules', { headers: { Cookie: SESSION_COOKIE } })).json()).schedules[0].active === true);
  const delBtn = [...window.document.querySelectorAll('#rec-table tbody button')].find((b) => b.getAttribute('aria-label') === 'Delete');
  delBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => dialogOpen(byId('app-dialog')), { message: 'the delete-schedule confirm dialog to open' });
  window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => !window.document.getElementById('rec-empty').hidden, {
    message: 'the deleted schedule to leave the empty state visible',
  });
  check('delete removes the schedule (#136)',
    (await (await fetch(BASE + '/api/schedules', { headers: { Cookie: SESSION_COOKIE } })).json()).schedules.length === 0
    && !window.document.getElementById('rec-empty').hidden);
}


// ---- INVOICE OVERVIEW (#135): tabs, search, sort, columns, tiles, keyboard ----
{
  window.document.getElementById('tab-invoices').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => window.document.getElementById('inv-chart').querySelectorAll('.inv-bar').length === 48, {
    message: 'the promoted invoice-trends chart to render',
  });
  // #349: the Total open / Paid in tiles are retired; the promoted Trends
  // section is the page's topmost content block, carries the chart, and hosts
  // the relocated #inv-year-label. #623: four stacked status segments per month.
  check('promoted Trends chart renders 48 stacked segments with the relocated year label (#135/#349/#623)',
    window.document.getElementById('inv-chart').querySelectorAll('.inv-bar').length === 48
    && window.document.getElementById('inv-chart').querySelectorAll('.inv-col-chart').length === 12
    && /^\d{4}$/.test(window.document.getElementById('inv-year-label').textContent)
    && !!window.document.querySelector('#invoice-trends .p-card #inv-chart'));
  // #F: the year stepper is the app's own date bar — the same markup and skin as
  // the Day/Week/Calendar bars, not bare arrows.
  const yearNav = byId('inv-year-prev').parentElement;
  check('the period stepper is a .day-nav of chevron buttons (#F)',
    yearNav.tagName === 'NAV' && yearNav.className.includes('day-nav')
    && !!byId('inv-year-prev').querySelector('.p-icon--chevron-left')
    && !!byId('inv-year-next').querySelector('.p-icon--chevron-right')
    && !!yearNav.querySelector('#inv-chart-title'));
  // #F: the month axis is a word (Jan…Dec) with a one-letter variant the media
  // query swaps in below 480px; the short one is never announced.
  const monthLabels = [...window.document.querySelectorAll('#inv-chart .inv-clabel-full')].map((s) => s.textContent);
  const shortLabels = [...window.document.querySelectorAll('#inv-chart .inv-clabel-short')];
  check('the month axis reads Jan\u2026Dec with an aria-hidden one-letter variant (#F)',
    monthLabels.join(',') === 'Jan,Feb,Mar,Apr,May,Jun,Jul,Aug,Sep,Oct,Nov,Dec'
    && shortLabels.length === 12
    && shortLabels.every((s) => s.getAttribute('aria-hidden') === 'true' && s.textContent.length === 1));
  // #623 review: the fills are named in text right under the chart, so the
  // stack never depends on hue alone.
  const legendLabels = [...window.document.querySelectorAll('#inv-chart + .inv-legend li')]
    .map((li) => li.textContent.trim());
  check('the chart legend names Draft, Sent, Late and Paid in text (#623)',
    legendLabels.join(',') === 'Draft,Sent,Late,Paid');
  // #623: hovering a segment names the month, the year and that one status.
  const firstBarTitle = (window.document.querySelector('#inv-chart .inv-bar')?.getAttribute('title')) || '';
  check('hovering a segment names the month, the year and its status (#623)',
    /^(January|February|March|April|May|June|July|August|September|October|November|December) \d{4} \u2014 (Draft|Sent|Late|Paid) .+$/.test(firstBarTitle));
  // No base_currency is set for the harness data dir, so nothing may be
  // converted and no rate may be invented: the note never mentions a rate, and
  // it does state the unit basis and the written-off exclusion (#623).
  const chartNote = byId('inv-chart-note');
  check('no rate is invented when no base currency is configured (#F)',
    !!chartNote && !/=/.test(chartNote.textContent));
  check('the note states the unit basis and the written-off exclusion (#623)',
    !!chartNote && /By invoice period end in [A-Z]{3}\./.test(chartNote.textContent)
    && /Written-off invoices are excluded\./.test(chartNote.textContent));
  const countRows = () => window.document.querySelectorAll('#invoice-table tbody tr').length;
  const openRows = countRows();
  window.document.getElementById('inv-tab-all').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the invoice table to reload for the All tab');
  check('All tab shows at least the Open rows (#135)', countRows() >= openRows);
  const sBox = window.document.getElementById('invoice-search');
  sBox.value = 'ZZZ-no-match';
  sBox.dispatchEvent(new window.Event('input', { bubbles: true }));
  await waitFor(() => window.document.getElementById('invoice-empty').hidden === false, {
    message: 'the unmatched invoice search to show its empty state',
  });
  check('search empty-state is explicit (#135)',
    window.document.getElementById('invoice-empty').hidden === false
    && /match the current filters/i.test(window.document.getElementById('invoice-empty').textContent));
  sBox.value = 'INV';
  sBox.dispatchEvent(new window.Event('input', { bubbles: true }));
  await waitFor(() => countRows() >= 1, { message: 'the INV search to match rows again' });
  check('search matches by number (#135)', countRows() >= 1);
  sBox.value = '';
  sBox.dispatchEvent(new window.Event('input', { bubbles: true }));
  await settle('the cleared invoice search to re-render before switching tabs');
  window.document.getElementById('inv-tab-all').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => countRows() > 1, { message: 'the All tab to list the invoices to sort' });
  // sort by total desc then asc
  const totalBtn = window.document.querySelector('.p-table__sort-button[data-col="total"]');
  const sortedTotals = () => [...window.document.querySelectorAll('#invoice-table tbody tr')].map((r) => r.children[3].textContent);
  totalBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => totalBtn.closest('th').getAttribute('aria-sort') === 'ascending', {
    message: 'sorting by total to render ascending',
  });
  const asc = sortedTotals();
  totalBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => JSON.stringify(sortedTotals()) !== JSON.stringify(asc)
    && totalBtn.closest('th').getAttribute('aria-sort') === 'descending', {
    message: 'sorting by total again to re-render the rows in the opposite order',
  });
  const desc = sortedTotals();
  const headerSorts = () => [...window.document.querySelectorAll('#invoice-table thead th')].map((th) => th.getAttribute('aria-sort'));
  check('sorting by total toggles direction (#135)', asc.length > 1 && JSON.stringify(asc) !== JSON.stringify(desc)
    && totalBtn.closest('th').getAttribute('aria-sort') === 'descending'
    && headerSorts().filter((a) => a === 'ascending' || a === 'descending').length === 1
    && headerSorts().filter((a) => a === 'none').length === 5);
  // #232 phase 2d: sorting another column moves aria-sort off the previous one
  const custBtn = window.document.querySelector('.p-table__sort-button[data-col="customer"]');
  custBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => custBtn.closest('th').getAttribute('aria-sort') === 'ascending'
    && totalBtn.closest('th').getAttribute('aria-sort') === 'none', {
    message: 'sorting by customer to move aria-sort off the total column',
  });
  check('sorting another column moves and resets aria-sort (#232 phase 2d)',
    custBtn.closest('th').getAttribute('aria-sort') === 'ascending'
    && totalBtn.closest('th').getAttribute('aria-sort') === 'none'
    && headerSorts().filter((a) => a === 'ascending' || a === 'descending').length === 1);
  check('invoice columns remain visible without a Columns control',
    !window.document.querySelector('.cols-pop')
    && [...window.document.querySelectorAll('#invoice-table th, #invoice-table td')].every(cell => !cell.hidden));
  // keyboard selection opens the #133 preview
  const kbRow = window.document.querySelector('#invoice-table tbody tr');
  kbRow.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  await waitFor(() => byId('invoice-preview').hidden === false
    && /Previewing invoice/.test(byId('live-region').textContent), {
    message: 'keyboard Enter on a row to open the preview',
  });
  check('keyboard Enter on a row opens the preview (#135/#133)',
    window.document.getElementById('invoice-preview').hidden === false
    && /Previewing invoice/.test(window.document.getElementById('live-region').textContent));
  window.document.getElementById('ip-close').dispatchEvent(new window.Event('click', { bubbles: true }));
  // leave the All tab on: downstream checks (paid rows etc.) need every status
}

// ---- EMAIL (#35): set a billing contact, then email the issued invoice ----
// Seed the address the way the app itself publishes it: a billing contact
// (#139) on the customer, saved through the API. The register the dialog reads
// is a cache refreshed when the Customers view is shown, so an out-of-band PUT
// alone is invisible to it; showing the Customers tab re-pulls it, exactly what
// saving the customer form does. Seeding only the legacy `email` and never
// re-pulling left `state.customers` without any address, so the dialog opened
// with no candidates and this smoke failed.
const custObj = (await (await fetch(BASE + `/api/customers/${custOpt.value}`, { headers: { Cookie: SESSION_COOKIE } })).json());
custObj.email = 'billing@tatutime.test';
const putC = await fetch(`${BASE}/api/customers/${custOpt.value}`, {
  method: 'PUT',
  headers: { 'content-type': 'application/json', Cookie: SESSION_COOKIE },
  body: JSON.stringify({
    name: custObj.name,
    currency: custObj.currency,
    default_rate_minor: custObj.default_rate_minor,
    active: custObj.active,
    email: 'billing@tatutime.test',
    contacts: [{ name: 'Accounts', role: 'Billing', email: 'billing@tatutime.test', billing: true }],
  }),
});
const putBody = await putC.json();
check('customer email round-trips via API', putC.status === 200 && putBody.email === 'billing@tatutime.test');
check('the email smoke seeds a billing contact (#139)',
  putBody.contacts.length === 1 && putBody.contacts[0].billing === true
  && putBody.contacts[0].email === 'billing@tatutime.test');
const emailRes = await fetch(`${BASE}/api/invoices/${custInv.id}/email`, { method: 'POST', headers: { Cookie: SESSION_COOKIE } });
const emailBody = await emailRes.json();
check('invoice email endpoint sends to the billing address', emailRes.status === 200 && emailBody.sent_to === 'billing@tatutime.test');

// The GUI shows an Email button on the issued invoice. It is now a two-step
// flow (#139): the row action opens the recipient dialog with the customer's
// on-file address pre-ticked and sends nothing; the dialog's own Send is what
// posts. Opening + cancelling, then, must leave the live region and the history
// exactly as they were.
// Re-pull the customer register first: the dialog resolves the invoice's
// customer from `state.customers`, which only a view change refreshes.
window.document.getElementById('tab-customers').dispatchEvent(new window.Event('click', { bubbles: true }));
await settle('the customer register to re-pull the saved billing contact');
window.document.getElementById('tab-invoices').dispatchEvent(new window.Event('click', { bubbles: true }));
// Tab is shown -> refreshInvoices() re-pulls; wait for the issued row, then
// open its detail page and read the relocated Email action there (#265).
await waitFor(() => [...window.document.querySelectorAll('#invoice-table tbody tr')]
  .some((r) => r.textContent.includes(custInv.number)), {
  message: 'the invoice table to re-pull the issued row',
});
await openDetailFor(custInv.number);
// #624: the duplicate "Email" row action is gone — delivery is the single
// "Send email" primary on the detail page (its flow is exercised below).
check('the detail page has no duplicate Email row action',
  ![...window.document.querySelectorAll('#ip-row-actions button')].some((b) => b.textContent === 'Email'));
check('the detail page renders the Send email primary', !byId('ip-send').hidden);


// ---- INVOICE DETAIL (#349): the retained delivery record + idempotency ----
{
  // The emails above recorded deliveries, so reopening the detail panel must
  // show them in the history, each with a working View message button.
  window.document.getElementById('tab-invoices').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => [...window.document.querySelectorAll('#invoice-table tbody button')]
    .some((b) => b.textContent === 'Open' && b.closest('tr').textContent.includes(custInv.number)), {
    message: 'the issued invoice row to offer Open again',
  });
  // The tab click's refresh is still in flight when the row appears. Opening
  // the preview before it settles lets both renders run: the second clears the
  // history while the first appends, duplicating the list and breaking the
  // idempotency count below. Drain the refresh first (#265).
  await settle('the invoice register to finish refreshing before the preview opens');
  await openDetailFor(custInv.number);
  await waitFor(() => /Sent invoice to/.test(byId('ip-timeline').textContent), {
    message: 'the emailed invoice history to show its email_sent entry',
  });
  const sentItem = [...byId('ip-timeline').querySelectorAll('li')]
    .find((li) => /^Sent invoice to/.test(li.querySelector('.ip-tl-desc').textContent));
  check('history renders the email_sent entry with actor and timestamp (#349)',
    !!sentItem
    && sentItem.querySelector('.ip-tl-actor').textContent.length > 0
    && /^on [A-Z][a-z]{2} \d{1,2}, \d{4} at \d{1,2}:\d{2} (AM|PM)$/.test(sentItem.querySelector('.ip-tl-when time').textContent));
  const viewBtn = [...byId('ip-timeline').querySelectorAll('button')].find((b) => b.textContent === 'View message');
  check('an email_sent entry offers View message (#349)', !!viewBtn);
  check('View message is a button, never a navigating link (#349)',
    !!viewBtn && viewBtn.tagName === 'BUTTON');
  if (viewBtn) {
    viewBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
    await waitFor(() => dialogOpen(byId('message-dialog')), { message: 'the delivery-record popup to open' });
    const rec = byId('message-fields').textContent;
    check('View message shows the retained recipient, subject and From (#349)',
      rec.includes('billing@tatutime.test') && rec.includes('Subject') && rec.includes('From'));
    check('View message never pretends to show the message body (#349)',
      /message body is not retained/.test(byId('message-note').textContent));
    check('the delivery record is text only, never injected markup (#349)',
      [...byId('message-fields').children].every((n) => n.children.length === 0));
    byId('message-close').dispatchEvent(new window.Event('click', { bubbles: true }));
    await waitFor(() => !dialogOpen(byId('message-dialog')), { message: 'Close to dismiss the delivery record' });
    check('Close dismisses the delivery record (#349)', !dialogOpen(byId('message-dialog')));
  }
  // The panel's own Send email action is the same two-step flow (#139): it
  // opens the recipient dialog rather than posting immediately. The harness
  // configures no SMTP, so the dialog must carry the guidance notice and keep
  // Send disabled; nothing is delivered and the history does not move.
  const sentCount = () => [...byId('ip-timeline').querySelectorAll('li')]
    .filter((li) => /^Sent invoice to/.test(li.querySelector('.ip-tl-desc').textContent)).length;
  const emailsBefore = sentCount();
  byId('ip-send').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => dialogOpen(byId('send-email-dialog')), {
    message: 'the panel Send email action to open the recipient dialog',
  });
  await waitFor(() => byId('send-email-notice').hidden === false, {
    message: 'the SMTP guidance to appear in the recipient dialog',
  });
  check('Send email from the panel opens the recipient dialog (#139)',
    dialogOpen(byId('send-email-dialog'))
    && byId('send-email-send').disabled === true
    && /not\s+configured/i.test(byId('send-email-notice').textContent)
    && byId('send-email-settings').dataset.route === '/settings/email');
  check('the panel email flow sends nothing while SMTP is unconfigured (#139)',
    sentCount() === emailsBefore
    && !!byId('ip-frame') && String(byId('ip-open-pdf').getAttribute('href')).startsWith('blob:'));
  byId('send-email-close').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => !dialogOpen(byId('send-email-dialog')), {
    message: 'Cancel to dismiss the recipient dialog',
  });
  check('Cancel returns focus to the panel action (#139)',
    window.document.activeElement === byId('ip-send'));
  check('opening the recipient dialog leaves the history untouched (#139)',
    sentCount() === emailsBefore);
  // Mark as sent is idempotent: this invoice already has a delivery, so the
  // repeat must report the original timestamp and append no second entry.
  const before = byId('ip-timeline').querySelectorAll('li').length;
  byId('ip-mark-sent').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => /marked as sent/.test(byId('live-region').textContent), {
    message: 'Mark as sent to resolve against the existing delivery',
  });
  check('Mark as sent is idempotent - no failure, no duplicate entry (#349)',
    /Already marked as sent .* no duplicate history entry/.test(byId('live-region').textContent)
    && byId('ip-timeline').querySelectorAll('li').length === before);
  check('the preview frame is re-rendered, never cached, after the actions (#349)',
    !!byId('ip-frame') && String(byId('ip-open-pdf').getAttribute('href')).startsWith('blob:'));
}

// ---- PDF DOWNLOAD (#113): GUI button fetches the blob and saves it ----
const pdfBtn = window.document.getElementById('ip-download');
check('issued invoice renders a PDF download button', !!pdfBtn && pdfBtn.hidden === false);
if (pdfBtn && pdfBtn.hidden === false) {
  // Capture the transient <a download> instead of letting jsdom navigate:
  // the app's contract is "blob fetch (cookie intact) -> object URL -> a.click".
  let savedName = null;
  const origCreate = window.document.createElement.bind(window.document);
  window.document.createElement = (tag) => {
    const node = origCreate(tag);
    if (tag === 'a') node.addEventListener('click', (e) => { e.preventDefault(); savedName = node.download; });
    return node;
  };
  pdfBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => savedName !== null && /Invoice PDF downloaded/i.test(byId('live-region').textContent), {
    message: 'the PDF download to click its numbered blob link',
  });
  window.document.createElement = origCreate;
  check('PDF button saves the numbered file', !!savedName && /^INV-\d+\.pdf$/.test(savedName));
  check('PDF download announces success', /Invoice PDF downloaded/i.test(window.document.getElementById('live-region').textContent));

  // ---- EMAIL COPY (#112): the GUI prompts for a recipient, then audited ----
  const copyBtn = [...window.document.querySelectorAll('#ip-row-actions button')].find((b) => b.textContent === 'Email copy');
  check('issued invoice renders an Email copy button', !!copyBtn);
  if (copyBtn) {
    copyBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
    await waitFor(() => dialogOpen(byId('app-dialog')), { message: 'the Email copy prompt to open' });
    const dlg = window.document.getElementById('app-dialog');
    check('Email copy prompts for a recipient address', dlg.open === true || dlg.hasAttribute('open'));
    window.document.getElementById('dlg-input').value = 'accountant@gui.test';
    window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
    await waitFor(() => /accountant@gui.test/.test(byId('live-region').textContent), {
      message: 'the Email copy to announce its recipient',
    });
    check('Email copy announces honestly', /accountant@gui.test/.test(window.document.getElementById('live-region').textContent));
    const audit = await (await fetch(BASE + '/api/audit', { headers: { Cookie: SESSION_COOKIE } })).json();
    check(
      'Email copy lands in the audit log with the recipient',
      audit.events.some((e) => e.event === 'invoice_email_copy' && e.subject.includes('accountant@gui.test')),
    );
  }
}

// ---- PAYMENTS: no hosted-checkout providers exist by design; settlement ----
// ---- runs through the row's Record payment dialog, then via #129 trim. ----
const rowBtns = () => [...window.document.querySelectorAll('#invoice-table tbody button')].map((b) => b.textContent);
check('invoice rows no longer render a Pay link button (#129)', !rowBtns().includes('Pay link'));
check('invoice rows no longer render a Sync button (#129)', !rowBtns().includes('Sync'));
check('invoice rows offer no checkout/provider affordance', !rowBtns().some((t) => /pay now|checkout|card|stripe/i.test(t)));
{
  // The GUI drives the whole settlement: amount prompt, then reference prompt.
  const payBtn = window.document.getElementById('ip-record-payment');
  check('issued invoice renders a Record payment action', !!payBtn && payBtn.hidden === false);
  payBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => /Amount to record/.test(byId('dlg-message').textContent), { message: 'the amount prompt to open' });
  window.document.getElementById('dlg-input').value = '95.00';
  window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => /Payment reference/.test(byId('dlg-message').textContent), { message: 'the reference prompt to open' });
  window.document.getElementById('dlg-input').value = 'wire-9001';
  window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
  // #639: the payment-date prompt follows, prefilled with today; accepting
  // the default records today's date on the ledger.
  await waitFor(() => /Payment date/.test(byId('dlg-message').textContent), { message: 'the payment date prompt to open' });
  check('payment date prompt defaults to today (#639)',
    /^\d{4}-\d{2}-\d{2}$/.test(window.document.getElementById('dlg-input').value));
  window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => /Invoice marked paid/.test(byId('live-region').textContent), {
    message: 'the record-payment announce',
  });
  check('Record payment announces the settlement', /Invoice marked paid/.test(window.document.getElementById('live-region').textContent));
  const afterInv = (await (await fetch(BASE + '/api/invoices', { headers: { Cookie: SESSION_COOKIE } })).json()).invoices.find((i) => i.id === custInv.id);
  check(
    'invoice now paid via the manual ledger entry',
    afterInv.status === 'paid' && afterInv.payments.some((p) => p.reference === 'wire-9001' && p.method === 'manual'),
  );
  const guiToday = new Date().toISOString().slice(0, 10);
  check('the ledger records the actual payment date (#639)',
    afterInv.payments.some((p) => p.reference === 'wire-9001' && p.received_at.startsWith(guiToday)),
    `payments=${JSON.stringify(afterInv.payments)}`);
  check('the GUI never renders a provider/checkout affordance',
    !/\bstripe\b|\bpaypal\b|pay now|\bcheckout\b/i.test(window.document.body.textContent));

  // ---- ACCOUNTING SYNC (#33): the status endpoint stays live (API-only now) ----
  const stRes = await fetch(BASE + '/api/sync/accounting', { headers: { Cookie: SESSION_COOKIE } });
  const stJson = await stRes.json();
  check('accounting status endpoint responds', stRes.status === 200 && Array.isArray(stJson.records));
  // #624: the payment re-rendered the open detail page in place; the Paid status
  // chip is the discriminator (Record payment / Write off leave the page).
  await waitFor(() => byId('ip-status').textContent.includes('Paid'), {
    message: 'the paid detail page to re-render with its Paid status',
  });
  check('paid detail shows the Paid status after the trim (#129/#624)',
    byId('ip-status').textContent.includes('Paid'));

  // ---- SSO (#32): provider discovery endpoint (login screen advertises them) ----
  const ssoRes = await fetch(BASE + '/api/auth/sso/providers');
  const ssoJson = await ssoRes.json();
  check('SSO providers endpoint responds pre-session', ssoRes.status === 200 && Array.isArray(ssoJson.providers));
  check('login screen hides SSO box with none configured', window.document.getElementById('sso-box').hidden === true);
}

// ---- EXPENSES (#23): popup entry, seeded categories, and Settings CRUD ----
const tabExp = window.document.getElementById('tab-expenses');
tabExp.dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => !byId('panel-expenses').hidden, { message: 'the Expenses section to show' });
let cats = (await (await fetch(BASE + '/api/categories')).json()).categories;
check('fresh installation seeds five common expense categories',
  ['Food', 'Travel', 'Lodging', 'Supplies', 'Software'].every((name) => cats.some((category) => category.name === name)));
check('expense page has no inline record/category editor',
  !!window.document.getElementById('expense-new')
  && window.document.getElementById('expense-dialog').open === false
  && !window.document.getElementById('category-form').closest('#panel-expenses'));
window.document.getElementById('expense-new').dispatchEvent(new window.Event('click', { bubbles: true }));
check('+ Expense opens a popup', window.document.getElementById('expense-dialog').open === true);
const catPicker = window.document.getElementById('expense-category');
check('category selector includes the five defaults and quick-add option',
  ['Food', 'Travel', 'Lodging', 'Supplies', 'Software'].every((name) => [...catPicker.options].some((option) => option.textContent === name))
  && [...catPicker.options].some((option) => option.value === '__add_expense_category__'));
catPicker.value = '__add_expense_category__';
catPicker.dispatchEvent(new window.Event('change', { bubbles: true }));
check('Add new category opens the quick-add popup', window.document.getElementById('expense-category-dialog').open === true);
window.document.getElementById('expense-category-name').value = 'Client Visit';
window.document.getElementById('expense-category-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the quick-added expense category to save and select');
cats = (await (await fetch(BASE + '/api/categories')).json()).categories;
const clientVisit = cats.find((category) => category.name === 'Client Visit');
check('quick-added category is persisted and selected', !!clientVisit && catPicker.value === clientVisit.id);
window.document.getElementById('expense-date').value = '2026-10-05';
window.document.getElementById('expense-customer').value = custOpt.value;
window.document.getElementById('expense-customer').dispatchEvent(new window.Event('change', { bubbles: true }));
await settle('the expense form to follow the customer change');
window.document.getElementById('expense-category').value = clientVisit.id;
window.document.getElementById('expense-amount').value = '125.00';
window.document.getElementById('expense-currency').value = 'EUR';
window.document.getElementById('expense-note').value = 'client visit flight';
window.document.getElementById('expense-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the expense to save through the popup');
const exps = (await (await fetch(BASE + '/api/expenses')).json()).expenses;
const ex = exps.find((e) => e.note === 'client visit flight');
check('expense created via popup with category + amount', ex && ex.amount_minor === 12500 && ex.category_id === clientVisit.id);
check('successful expense save closes popup', window.document.getElementById('expense-dialog').open === false);

// ---- CURRENCY CONVERSION: what was paid beside what is billed ----
// The dialog derives the billed currency from the picked customer/project and
// the rate from GET /api/fx, which fails closed with 503 when no rate table is
// reachable — so a rate typed by hand must work on its own, and that is what
// this block exercises end to end (no network required).
window.document.getElementById('expense-new').dispatchEvent(new window.Event('click', { bubbles: true }));
window.document.getElementById('expense-date').value = '2026-10-06';
window.document.getElementById('expense-customer').value = custOpt.value;
window.document.getElementById('expense-customer').dispatchEvent(new window.Event('change', { bubbles: true }));
await settle('the expense dialog to derive the billed currency');
check('the dialog prefills the amount currency from the customer, so no conversion happens',
  byId('expense-currency').value === 'EUR'
  && byId('expense-rate').disabled === true
  && /already in the customer\/project currency/.test(byId('expense-rate-note').textContent));
window.document.getElementById('expense-amount').value = '100.00';
window.document.getElementById('expense-currency').value = 'USD';
window.document.getElementById('expense-currency').dispatchEvent(new window.Event('change', { bubbles: true }));
await settle('the conversion fields to follow the currency change');
check('a foreign amount asks for a rate and names the pair',
  byId('expense-rate').disabled === false
  && byId('expense-rate-label').textContent === 'Exchange rate (USD \u2192 EUR)');
byId('expense-rate').value = '0.9206';
byId('expense-rate').dispatchEvent(new window.Event('input', { bubbles: true }));
byId('expense-rate-date').value = '2026-10-01';
check('the dialog shows the value billed in the customer/project currency',
  byId('expense-converted').textContent === 'USD 100.00 = EUR 92.06');
// Without a rate the billed value is unknown: the dialog refuses rather than
// billing the entered number as if it were already in the customer currency.
byId('expense-rate').value = '';
byId('expense-rate').dispatchEvent(new window.Event('input', { bubbles: true }));
window.document.getElementById('expense-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the refused conversion to settle');
check('a converted amount without a rate is refused before the API is called',
  byId('expense-dialog').open === true && /exchange rate/i.test(byId('expense-error').textContent));
byId('expense-rate').value = '0.9206';
byId('expense-rate').dispatchEvent(new window.Event('input', { bubbles: true }));
window.document.getElementById('expense-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the converted expense to save');
const converted = (await (await fetch(BASE + '/api/expenses')).json()).expenses
  .find((e) => e.original_currency === 'USD');
check('the saved expense keeps the entered amount, its rate and the billed value',
  converted && converted.currency === 'EUR' && converted.amount_minor === 9206
  && converted.original_amount_minor === 10000 && converted.exchange_rate === '0.9206'
  && converted.exchange_rate_date === '2026-10-01');
await waitFor(() => [...window.document.querySelectorAll('#expense-table tbody tr')]
  .some((r) => r.textContent.includes('USD 100.00 @')), {
  message: 'the converted expense to appear in the register',
});
const convRow = [...window.document.querySelectorAll('#expense-table tbody tr')]
  .find((r) => r.textContent.includes('USD 100.00 @'));
check('the register shows the billed value and the amount as entered',
  convRow.textContent.includes('EUR 92.06') && convRow.textContent.includes('(USD 100.00 @ 0.9206)'));

// A verb the endpoint refuses answers the app's own error shape — the request
// and the verbs the path does take, named — instead of axum's bare 405. This is
// the live half of the pair: how the app words whatever failure it is handed is
// pinned offline in api.test.mjs. (The app's `api` object is a binding of the
// window the app was evaluated in, so the harness asks the wire, as its other
// direct API checks do, rather than reaching for a name it cannot see.)
const refused = await fetch(`${BASE}/api/expenses`, { method: 'DELETE' });
const refusedBody = await refused.json();
check('a verb the endpoint refuses names the request and the allowed verbs',
  refused.status === 405
  && refusedBody.error.code === 'method_not_allowed'
  && /DELETE/.test(refusedBody.error.message)
  && /GET, POST/.test(refusedBody.error.message)
  && refused.headers.get('allow') === 'GET, POST');

// ---- RECEIPT (#23): attach a file in the dialog, then edit the record ----
window.document.getElementById('expense-new').dispatchEvent(new window.Event('click', { bubbles: true }));
window.document.getElementById('expense-date').value = '2026-10-07';
window.document.getElementById('expense-customer').value = custOpt.value;
window.document.getElementById('expense-customer').dispatchEvent(new window.Event('change', { bubbles: true }));
await settle('the expense dialog to follow the customer change');
window.document.getElementById('expense-amount').value = '40.00';
window.document.getElementById('expense-note').value = 'taxi with receipt';
const receiptFile = new window.File([new window.Blob(['hello'])], 'taxi.png', { type: 'image/png' });
const receiptInput = window.document.getElementById('expense-receipt');
Object.defineProperty(receiptInput, 'files', { value: [receiptFile], configurable: true });
receiptInput.dispatchEvent(new window.Event('change', { bubbles: true }));
check('picking a receipt names it in the dialog', /taxi\.png/.test(byId('expense-receipt-note').textContent));
window.document.getElementById('expense-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the expense with its receipt to save');
const withReceipt = (await (await fetch(BASE + '/api/expenses')).json()).expenses.find((e) => e.note === 'taxi with receipt');
check('the receipt is stored inline with the expense',
  !!withReceipt && withReceipt.receipt_name === 'taxi.png' && !!withReceipt.receipt_b64);
// The register has no Note column, so the row is identified by the mark itself
// plus the amount it bills.
await waitFor(() => [...window.document.querySelectorAll('#expense-table tbody tr')]
  .some((r) => r.querySelector('button[data-icon="file"]') && r.textContent.includes('EUR 40.00')), {
  message: 'the receipt mark to appear in the register row',
});
const receiptRow = [...window.document.querySelectorAll('#expense-table tbody tr')]
  .find((r) => r.querySelector('button[data-icon="file"]') && r.textContent.includes('EUR 40.00'));
const receiptLink = receiptRow.querySelector('button[data-icon="file"]');
check('the register names the stored receipt, and only that row links to one',
  receiptLink.textContent.trim() === 'taxi.png'
  && /Preview the receipt for/.test(receiptLink.getAttribute('aria-label') || '')
  && [...window.document.querySelectorAll('#expense-table tbody tr')]
    .filter((r) => r.querySelector('button[data-icon="file"]')).length === 1
  && [...window.document.querySelectorAll('#expense-table tbody tr')]
    .some((r) => !r.querySelector('td[data-heading="Receipt"] button')
      && /No receipt attached/.test(r.querySelector('td[data-heading="Receipt"]').textContent)));
// The link opens the document itself (not a download), with the file's own name
// as the title, and the download lives inside the preview.
receiptLink.dispatchEvent(new window.Event('click', { bubbles: true }));
check('the receipt link opens the preview with the document and a Download',
  byId('receipt-dialog').open === true
  && byId('receipt-dialog-title').textContent === 'taxi.png'
  && !!byId('receipt-image') && /^data:image\/png;base64,/.test(byId('receipt-image').getAttribute('src'))
  && byId('receipt-download').textContent.trim() === 'Download'
  && byId('receipt-close').textContent.trim() === 'Close');
byId('receipt-close').dispatchEvent(new window.Event('click', { bubbles: true }));
check('closing the preview dismisses it and drops the document',
  byId('receipt-dialog').open === false && byId('receipt-preview').childNodes.length === 0);
// Edit that row: the dialog loads it, and an untouched receipt survives the save.
receiptRow.querySelectorAll('button').forEach((b) => {
  if (b.textContent.trim() === 'Edit') b.dispatchEvent(new window.Event('click', { bubbles: true }));
});
await settle('the edit dialog to load the record');
check('Edit loads the record: id, wording and the attached receipt',
  byId('expense-id').value === withReceipt.id
  && byId('expense-dialog-title').textContent.startsWith('Edit expense')
  && byId('expense-save').textContent === 'Save changes'
  && byId('expense-receipt-clear-field').hidden === false
  && /taxi\.png/.test(byId('expense-receipt-note').textContent));
byId('expense-amount').value = '44.00';
window.document.getElementById('expense-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the edited expense to save');
const editedExpense = (await (await fetch(BASE + '/api/expenses')).json()).expenses.find((e) => e.id === withReceipt.id);
check('an edit replaces the record and keeps its untouched receipt',
  !!editedExpense && editedExpense.amount_minor === 4400 && editedExpense.receipt_name === 'taxi.png'
  && editedExpense.receipt_b64 === withReceipt.receipt_b64);
check('the dialog returns to its create wording once the edit is saved',
  byId('expense-id').value === '' && byId('expense-dialog-title').textContent === 'Record an expense');

// #182 pattern: the expense register filters by customer and project, both
// defaulting to "all".
const expRows = () => [...window.document.querySelectorAll('#expense-table tbody tr')];
const expCustSel = window.document.getElementById('expense-filter-customer');
const expProjSel = window.document.getElementById('expense-filter-project');
check('expense filters default to all customers and all projects',
  expCustSel.options[0].textContent === 'All customers'
  && expProjSel.options[0].textContent === 'All projects'
  && expCustSel.value === '' && expProjSel.value === '');
const expBefore = expRows().length;
check('every expense is listed without a filter', expBefore >= 1);
expCustSel.value = ex.customer_id;
expCustSel.dispatchEvent(new window.Event('change', { bubbles: true }));
await waitFor(() => expCustSel.value === ex.customer_id
  && /all projects/i.test(byId('live-region').textContent), {
  message: 'the expense customer filter to re-render',
});
check('the expense customer filter narrows the register to one customer',
  expRows().length >= 1 && expRows().length <= expBefore
  && expRows().every((r) => r.cells[1].textContent === expRows()[0].cells[1].textContent));
expCustSel.value = '';
expCustSel.dispatchEvent(new window.Event('change', { bubbles: true }));
await waitFor(() => expRows().length === expBefore
  && /all customers and projects/i.test(byId('live-region').textContent), {
  message: 'clearing the expense customer filter to restore every expense',
});
check('clearing the expense customer filter restores every expense',
  expRows().length === expBefore && expProjSel.options[0].textContent === 'All projects');
window.document.getElementById('tab-settings').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => !byId('panel-settings').hidden, { message: 'the Settings section to show' });
window.document.getElementById('settings-tab-expenses').dispatchEvent(new window.Event('click', { bubbles: true }));
check('Expense categories has a dedicated Settings panel',
  window.document.getElementById('settings-tab-expenses').getAttribute('aria-selected') === 'true'
  && !window.document.getElementById('settings-panel-expenses').hidden);
const editClientVisit = window.document.querySelector('#category-list button[aria-label="Edit category Client Visit"]');
editClientVisit.dispatchEvent(new window.Event('click', { bubbles: true }));
window.document.getElementById('category-name').value = 'Client visit costs';
window.document.getElementById('category-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the edited expense category to save');
cats = (await (await fetch(BASE + '/api/categories')).json()).categories;
check('Settings category form updates existing category via PUT',
  cats.some((category) => category.id === clientVisit.id && category.name === 'Client visit costs'));

// ---- SUBMISSIONS (#16): submit a fresh week via the GUI ----
const fresh = await (await fetch(BASE + '/api/entries', { method: 'POST', headers: { 'content-type': 'application/json', Cookie: SESSION_COOKIE }, body: JSON.stringify({ date: '2027-01-05', customer_id: custOpt.value, project_code: 'P-9', hours: 2 }) })).json();
// #16 (Approvals) is hidden for now, so its rail entry is unhidden just for this
// flow: the tab, its panel and the API stay implemented and tested, and the entry
// returns to the rail (and the tab to the rail's visible order) with one
// attribute when the process exists.
const tabSub = window.document.getElementById('tab-submissions');
tabSub.hidden = false;
tabSub.dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => !byId('panel-submissions').hidden, { message: 'the Approvals panel to show' });
tabSub.hidden = true;
window.document.getElementById('submission-week').value = '2027-01-04';
window.document.getElementById('submission-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the week submission to be created');
const subs = (await (await fetch(BASE + '/api/submissions')).json()).submissions;
const jan = subs.find((x) => x.week_start === '2027-01-04');
check('submission created via GUI', jan && jan.state === 'submitted' && jan.entry_ids.includes(fresh.id));
const lockRes = await fetch(`${BASE}/api/entries/${fresh.id}`, { method: 'PUT', headers: { 'content-type': 'application/json', Cookie: SESSION_COOKIE }, body: JSON.stringify({ date: '2027-01-05', customer_id: custOpt.value, project_code: 'P-9', hours: 3 }) });
check('submitted week locks its entries (edit -> 409)', lockRes.status === 409);

// ---- WEEK GRID (#13): add row, copy last week, lock column ----
window.document.getElementById('ts-week').dispatchEvent(new window.Event('click', { bubbles: true }));
const weekDateEl = window.document.getElementById('week-date');
weekDateEl.value = '2026-12-07';
weekDateEl.dispatchEvent(new window.Event('change', { bubbles: true }));
await waitFor(() => window.document.querySelector('#week-table tbody .week-empty-notice') !== null, {
  message: 'the empty week to render its notice row',
});
const emptyWeekNotice = window.document.querySelector('#week-table tbody .week-empty-notice');
check('empty week keeps its table and headers visible',
  !window.document.getElementById('week-table').hidden
  && window.document.querySelectorAll('#week-table thead th').length === 9);
check('empty week notice spans every column inside the table',
  emptyWeekNotice && emptyWeekNotice.colSpan === 9
  && emptyWeekNotice.querySelector('strong').textContent === 'No time logged'
  && emptyWeekNotice.textContent.includes("You haven't recorded any time yet this week."));

// Copy last week's project rows into an empty week (MKT-2 has 2026-12-01).
const copyWeeks = window.document.getElementById('week-copy-previous');
copyWeeks.click();
await waitFor(() => [...window.document.querySelectorAll('#week-table tbody tr')].some((r) => r.textContent.includes('MKT-2')), {
  message: 'copy-from-last-week to add the MKT-2 row',
});
const wkBody = window.document.querySelector('#week-table tbody');
const copiedRow = [...wkBody.querySelectorAll('tr')].find((r) => r.textContent.includes('MKT-2'));
check('copy-from-last-week added the MKT-2 row', !!copiedRow);
check('copied row starts empty', !!copiedRow && [...copiedRow.querySelectorAll('input.cell-input')].every((i) => i.value === ''));
check('copied project rows replace the empty-week notice',
  !window.document.querySelector('#week-table .week-empty-notice'));
check('copied row total is 0:00', copiedRow && copiedRow.querySelector('.row-total').textContent.trim() === '0:00');

// #128: re-copy is idempotent and says so; empty copied rows belong to THIS
// week (gone when viewing another week, back when returning).
copyWeeks.click();
await waitFor(() => /Already copied|already in this week/i.test(byId('live-region').textContent), {
  message: 'the re-copy to announce its idempotency',
});
const rowsAfter2 = [...window.document.querySelectorAll('#week-table tbody tr')].filter((r) => r.textContent.includes('MKT-2')).length;
check('re-copy adds no duplicate rows (#128)', rowsAfter2 === 1);
check('re-copy announces idempotency (#128)',
  /Already copied|already in this week/i.test(window.document.getElementById('live-region').textContent));
weekDateEl.value = '2026-12-14';
weekDateEl.dispatchEvent(new window.Event('change', { bubbles: true }));
await waitFor(() => ![...window.document.querySelectorAll('#week-table tbody tr')].some((r) => r.textContent.includes('MKT-2')), {
  message: 'the other week to render without the copied rows',
});
check('copied empty rows do not leak into other weeks (#128)',
  ![...window.document.querySelectorAll('#week-table tbody tr')].some((r) => r.textContent.includes('MKT-2')));
weekDateEl.value = '2026-12-07';
weekDateEl.dispatchEvent(new window.Event('change', { bubbles: true }));
await waitFor(() => [...window.document.querySelectorAll('#week-table tbody tr')].some((r) => r.textContent.includes('MKT-2')), {
  message: 'the copied rows to return when the week is redisplayed',
});
check('copied rows return when the week is redisplayed (#128)',
  [...window.document.querySelectorAll('#week-table tbody tr')].some((r) => r.textContent.includes('MKT-2')));

// Lock column: the submitted 2027-01 week renders its cell disabled.
weekDateEl.value = '2027-01-05';
weekDateEl.dispatchEvent(new window.Event('change', { bubbles: true }));
await waitFor(() => window.document.querySelector('#week-table input.cell-input[data-date="2027-01-05"]') !== null, {
  message: 'the submitted week to render its locked cell',
});
const janRow = [...window.document.querySelectorAll('#week-table tbody tr')].find(
  (r) => r.textContent.includes('P-9') && r.textContent.includes('TatuTime'),
);
const lockedCell = janRow && janRow.querySelector('input.cell-input[data-date="2027-01-05"]');
check('submitted-week cell holds the hours', !!lockedCell && lockedCell.value === '2.00');
check('submitted-week cell renders locked (disabled input)', !!lockedCell && lockedCell.disabled === true && lockedCell.closest('td').classList.contains('locked'));
check('locked row marked for the lock column', !!lockedCell && lockedCell.closest('tr').classList.contains('has-lock'));

// ---- CONFIG (#94): effective config renders + edit persists + source flips ----
window.document.getElementById('tab-settings').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => window.document.querySelectorAll('#config-table tbody tr').length >= 5, {
  message: 'the config table to render its whitelisted rows',
});
window.document.getElementById('settings-tab-security').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => window.document.querySelectorAll('#audit-table tbody tr').length >= 1, {
  message: 'the audit log to render its recent events',
});
const cfgRows = [...window.document.querySelectorAll('#config-table tbody tr')];
check('config table renders whitelisted rows', cfgRows.length >= 5);
const auditRows = [...window.document.querySelectorAll('#audit-table tbody tr')];
check('Security renders the read-only audit log (SET-11)',
  auditRows.length >= 1 && auditRows[0].cells[1].textContent.trim().length > 0
  && window.document.getElementById('audit-card').hidden === false);
const daysRow = cfgRows.find((r) => r.cells[0].textContent === 'reminder_days');
check('reminder_days row shows default source', !!daysRow && daysRow.cells[2].textContent === 'default');
if (daysRow) {
  window.document.getElementById('config-key').value = 'reminder_days';
  window.document.getElementById('config-value').value = '12';
  window.document.getElementById('config-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await waitFor(() => {
    const row = [...window.document.querySelectorAll('#config-table tbody tr')]
      .find((r) => r.cells[0].textContent === 'reminder_days');
    return !!row && row.cells[1].textContent === '12';
  }, { message: 'the edited config row to re-render with its new value' });
  const after = [...window.document.querySelectorAll('#config-table tbody tr')].find((r) => r.cells[0].textContent === 'reminder_days');
  check('edit persists to config.json and source becomes file', after.cells[1].textContent === '12' && after.cells[2].textContent === 'file');
  check('boot-time knobs are marked after restart (SET-04)',
    /after restart/i.test(after.cells[3].textContent));
}
// Non-whitelisted keys cannot be written even via the API.
const badCfg = await fetch(BASE + '/api/admin/config', { method: 'PUT', headers: { 'content-type': 'application/json', Cookie: SESSION_COOKIE, 'X-CSRF-Protection': '1' }, body: '{"smtp.password":"nope"}' });
check('secret-shaped config keys are refused', badCfg.status === 422);

// ---- INVOICE TEMPLATE (#116): admin editor, cheat-sheet, rejection, preview ----
window.document.getElementById('tab-settings').dispatchEvent(new window.Event('click', { bubbles: true }));
window.document.getElementById('settings-tab-email').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => /Email delivery:/i.test(byId('email-status').textContent), {
  message: 'the Email section delivery state to render',
});
check('Email settings discloses the delivery transport state (#130)',
  /Email delivery:/i.test(window.document.getElementById('email-status').textContent)
  && !window.document.getElementById('settings-panel-email').hidden);
const varRows = [...window.document.querySelectorAll('#template-vars tbody tr')];
window.document.getElementById('settings-tab-invoice-template').dispatchEvent(new window.Event('click', { bubbles: true }));
// ---- APPEARANCE & MESSAGES (#146) ----
{
  const set = (id, v) => { const el = window.document.getElementById(id); el.value = v; };
  set('org-from', 'Tatu Billing Desk');
  set('org-reply', 'invoices@tatutime.test');
  set('org-accent', '#e95420');
  window.document.getElementById('org-accent').dispatchEvent(new window.Event('input', { bubbles: true }));
  check('accent swatch paints from validated hex (#146)',
    window.document.getElementById('accent-swatch').style.background.includes('233') ||
    window.document.getElementById('accent-swatch').style.background !== '');
  window.document.getElementById('org-name').value = 'Tatu Invoice Co';
  window.document.getElementById('org-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await settle('the organisation sender settings to save');
  const o = await (await fetch(BASE + '/api/admin/org', { headers: { Cookie: SESSION_COOKIE } })).json();
  check('sender display name + reply-to + accent persist (#146)',
    o.from_name === 'Tatu Billing Desk' && o.reply_to === 'invoices@tatutime.test' && o.accent === '#e95420');
  // Invalid reply-to refuses with an inline error and stores nothing.
  set('org-reply', 'not-an-email');
  window.document.getElementById('org-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await waitFor(() => !byId('org-error').hidden && /reply/i.test(byId('org-error').textContent), {
    message: 'the invalid Reply-To to show its inline error',
  });
  const o2 = await (await fetch(BASE + '/api/admin/org', { headers: { Cookie: SESSION_COOKIE } })).json();
  check('invalid Reply-To shows inline error and persists nothing (#146)',
    !window.document.getElementById('org-error').hidden
    && /reply/i.test(window.document.getElementById('org-error').textContent)
    && o2.reply_to === 'invoices@tatutime.test');
  set('org-reply', 'invoices@tatutime.test');
}

check('company identity form saves and reloads (#138)', await (async () => {
  window.document.getElementById('org-name').value = 'Tatu SRL';
  window.document.getElementById('org-legal').value = 'BE0987654321';
  window.document.getElementById('org-city').value = 'Milan';
  window.document.getElementById('org-country').value = 'IT';
  window.document.getElementById('org-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await settle('the company identity form to save');
  const o = await (await fetch(BASE + '/api/admin/org', { headers: { Cookie: SESSION_COOKIE } })).json();
  return o.name === 'Tatu SRL' && o.legal_id === 'BE0987654321' && o.address.country === 'IT'
    && !window.document.getElementById('org-error').hidden === false;
})());
const tplCleared = await fetch(BASE + '/api/admin/org', { method: 'PUT', headers: { 'content-type': 'application/json', Cookie: SESSION_COOKIE, 'X-CSRF-Protection': '1' }, body: JSON.stringify({ name: '', legal_id: '', address: null }) });
check('empty org name restores the config fallback (#138)', tplCleared.status === 200);
check('template editor renders the variable cheat-sheet from the server', varRows.length >= 12 && varRows.some((r) => r.textContent.includes('%invoice_issue_month%')));
// Unknown variable: inline error, no save.
window.document.getElementById('template-subject').value = 'Invoice %invoice_number%';
window.document.getElementById('template-body').value = 'Dear %customer_name%,\n\n- consulting work';
window.document.getElementById('template-footer').value = 'Wire to IBAN TT16';
window.document.getElementById('template-notes').value = 'Thanks from the smoke run.';
window.document.getElementById('template-terms').value = 'net_30';
window.document.getElementById('template-terms').dispatchEvent(new window.Event('change', { bubbles: true }));
window.document.getElementById('template-body').value = 'bad %nope% here';
window.document.getElementById('template-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await waitFor(() => !byId('template-error').hidden, {
  message: 'the unknown template variable to show its inline error',
});
check('unknown %variable% shows an inline error', !window.document.getElementById('template-error').hidden
  && window.document.getElementById('template-error').textContent.includes('%nope%'));
// Fix it and save; terms select toggles the days field for custom.
window.document.getElementById('template-body').value = 'Dear %customer_name%,\n\n- consulting work';
window.document.getElementById('template-terms').value = 'custom';
window.document.getElementById('template-terms').dispatchEvent(new window.Event('change', { bubbles: true }));
check('custom terms reveal the days input', !window.document.getElementById('template-terms-days-field').hidden);
window.document.getElementById('template-terms-days').value = '21';
window.document.getElementById('template-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the template with custom terms to save');
const tpl = await (await fetch(BASE + '/api/admin/invoice-template', { headers: { Cookie: SESSION_COOKIE } })).json();
check('template saved with custom terms', tpl.template.body.includes('%customer_name%') && tpl.template.payment_terms.kind === 'custom' && tpl.template.payment_terms.days === 21);
check('template notes persist through the editor', tpl.template.notes === 'Thanks from the smoke run.');
check('template save announced', /template saved/i.test(window.document.getElementById('live-region').textContent));

// ---- CUSTOMER INVOICE FIELDS (#116): terms, subject, notes via the form ----
window.document.getElementById('tab-customers').dispatchEvent(new window.Event('click', { bubbles: true }));
window.document.getElementById('customer-name').value = 'Termy LLC';
window.document.getElementById('customer-currency').value = 'EUR';
window.document.getElementById('customer-rate').value = '50';
window.document.getElementById('customer-terms').value = 'upon_receipt';
window.document.getElementById('customer-subject').value = 'INV %invoice_number% for %customer_name%';
window.document.getElementById('customer-notes').value = 'Please quote the invoice number.';
window.document.getElementById('customer-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the Termy LLC customer to save');
const termCusts = (await (await fetch(BASE + '/api/customers', { headers: { Cookie: SESSION_COOKIE } })).json()).customers;
const termy = termCusts.find((c) => c.name === 'Termy LLC');
check('customer invoice fields persist via the form', !!termy && termy.payment_terms.kind === 'upon_receipt'
  && termy.invoice_subject.includes('%invoice_number%') && termy.invoice_notes.includes('quote the invoice'));

// #139: address, VAT and a billing contact through the same form.
window.document.getElementById('customer-name').value = 'AddrCo';
window.document.getElementById('customer-currency').value = 'EUR';
window.document.getElementById('customer-rate').value = '40';
window.document.getElementById('cust-street').value = 'Harbour 9';
window.document.getElementById('cust-city').value = 'Antwerp';
window.document.getElementById('cust-postal').value = '2000';
window.document.getElementById('cust-country').value = 'BE';
window.document.getElementById('cust-tax').value = '21';
window.document.getElementById('contact-add').dispatchEvent(new window.Event('click', { bubbles: true }));
{
  const row = window.document.querySelector('#contact-rows .contact-row');
  const inputs = row.querySelectorAll('input');
  inputs[0].value = 'Ada Finance';
  inputs[1].value = 'Finance';
  inputs[2].value = 'ada@addrco.test';
  inputs[3].checked = true; // billing contact
}
window.document.getElementById('customer-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
await settle('the AddrCo customer to save');
const addrCusts = (await (await fetch(BASE + '/api/customers', { headers: { Cookie: SESSION_COOKIE } })).json()).customers;
const addrCo = addrCusts.find((x) => x.name === 'AddrCo');
check('customer address + VAT persist via the form (#139)',
  !!addrCo && addrCo.address.country === 'BE' && addrCo.tax_hundredths === 2100);
check('billing contact persists via the form (#139)',
  !!addrCo && addrCo.contacts.length === 1 && addrCo.contacts[0].billing === true
  && addrCo.contacts[0].email === 'ada@addrco.test');

// The Invoice template section frames a live PDF of the *candidate* template:
// the API renders the sample invoice, so no saved/issued invoice is required.
window.document.getElementById('tab-settings').dispatchEvent(new window.Event('click', { bubbles: true }));
window.document.getElementById('settings-tab-invoice-template').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => byId('template-preview-frame').getAttribute('src') === 'blob:jsdom-stub'
  && byId('template-preview-status').textContent === 'Preview updated', {
  message: 'the live template preview to render the sample PDF into the frame',
});
check('the Invoice template section frames a live PDF preview without a saved invoice',
  byId('template-preview-frame').getAttribute('src') === 'blob:jsdom-stub'
  && byId('template-preview-status').textContent === 'Preview updated');
check('the preview frame is titled for assistive technology',
  (byId('template-preview-frame').getAttribute('title') || '').length > 0);
check('the toolbar offers Refresh and Open in new tab as real buttons',
  byId('template-preview-refresh').tagName === 'BUTTON'
  && byId('template-preview-open').tagName === 'BUTTON');

// ---- PARTIAL PAYMENTS & WRITE-OFF (#114): record payment + write off via GUI ----
const paid2028 = await (await fetch(BASE + '/api/entries', {
  method: 'POST',
  headers: { 'content-type': 'application/json', Cookie: SESSION_COOKIE, 'X-CSRF-Protection': '1' },
  body: JSON.stringify({ date: '2028-02-02', customer_id: custOpt.value, project_code: 'MKT-2', hours: 4 }),
})).json();
const inv114 = await (await fetch(BASE + '/api/invoices', {
  method: 'POST',
  headers: { 'content-type': 'application/json', Cookie: SESSION_COOKIE, 'X-CSRF-Protection': '1' },
  body: JSON.stringify({ customer_id: custOpt.value, from: '2028-02-01', to: '2028-02-29' }),
})).json();
await fetch(`${BASE}/api/invoices/${inv114.id}/issue`, { method: 'POST', headers: { Cookie: SESSION_COOKIE, 'X-CSRF-Protection': '1' } });
window.document.getElementById('tab-invoices').dispatchEvent(new window.Event('click', { bubbles: true }));
await waitFor(() => [...window.document.querySelectorAll('#invoice-table tbody tr')]
  .filter((r) => r.textContent.includes(inv114.number)).length === 1, {
  message: 'the issued invoice row to render with its balance',
});
const balCells = [...window.document.querySelectorAll('#invoice-table tbody tr')]
  .filter((r) => r.textContent.includes(inv114.number))
  .map((r) => r.children[4].textContent.trim());
check('open invoice shows the outstanding Balance', balCells.length === 1 && balCells[0].includes('380.00'), `cells=${balCells}`);
await openDetailFor(inv114.number);
const recBtn = window.document.getElementById('ip-record-payment');
check('issued invoice renders Record payment (replacing Mark paid)', !!recBtn && recBtn.hidden === false);
if (recBtn && recBtn.hidden === false) {
  recBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => /^\d+\.\d\d$/.test(byId('dlg-input').value), {
    message: 'the record-payment dialog to prefill the outstanding balance',
  });
  const dlgIn = window.document.getElementById('dlg-input');
  check('record-payment dialog prefills the balance', /^\d+\.\d\d$/.test(dlgIn.value));
  const owed = dlgIn.value;
  dlgIn.value = '10.00';
  window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the payment reference step to open');
  window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true })); // reference step: empty ok
  // #639: the payment-date step follows, prefilled with today — accept it.
  await waitFor(() => /Payment date/.test(byId('dlg-message').textContent), { message: 'the payment date prompt to open' });
  window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => /still outstanding/i.test(byId('live-region').textContent), {
    message: 'the partial payment to announce the remaining balance',
  });
  const after = await (await fetch(`${BASE}/api/invoices/${inv114.id}`, { headers: { Cookie: SESSION_COOKIE } })).json();
  check('partial payment recorded as partly_paid with a ledger line', after.status === 'partly_paid' && after.payments.length === 1 && after.payments[0].amount_minor === 1000);
  check('partial payment records the actual date (#639)',
    after.payments[0].received_at.startsWith(new Date().toISOString().slice(0, 10)));
  check('record payment announces remaining balance', /still outstanding/i.test(window.document.getElementById('live-region').textContent));
  // Write off the rest.
  const woBtn = [...window.document.querySelectorAll('#ip-row-actions button')].find((b) => b.textContent === 'Write off');
  check('partly_paid invoice offers Write off', !!woBtn);
  if (woBtn) {
    woBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
    await waitFor(() => dialogOpen(byId('app-dialog')), { message: 'the write-off reason prompt to open' });
    window.document.getElementById('dlg-input').value = 'goodwill waiver';
    window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true }));
    await settle('the write-off confirm step to open');
    window.document.getElementById('dlg-ok').dispatchEvent(new window.Event('click', { bubbles: true })); // confirm step
    await waitFor(() => /written off/i.test(byId('live-region').textContent), {
      message: 'the write-off to be announced',
    });
    const wo = await (await fetch(`${BASE}/api/invoices/${inv114.id}`, { headers: { Cookie: SESSION_COOKIE } })).json();
    check('write-off finalizes with the reason', wo.status === 'written_off' && wo.write_off_reason === 'goodwill waiver');
    check('write-off announced', /written off/i.test(window.document.getElementById('live-region').textContent));
  }
}

// ---- E2E WORKFLOW (#141): Day -> Week -> tracked review -> DRAFT ----
//
// Deterministic timesheet-to-invoice journey on isolated fixtures. Stops at
// Draft: never calls Issue/Email/Copy/Checkout/Sync, asserts the draft locks
// nothing, and tears every fixture down again.
{
  const tag = 'WF' + String(Date.now()).slice(-6);
  const ev = (elx, type) => elx.dispatchEvent(new window.Event(type, { bubbles: true }));
  const getJson = async (path) => (await fetch(BASE + path, { headers: { Cookie: SESSION_COOKIE } })).json();
  const postJson = async (path, body) => {
    const r = await fetch(BASE + path, {
      method: 'POST',
      headers: { 'content-type': 'application/json', Cookie: SESSION_COOKIE, 'X-CSRF-Protection': '1' },
      body: JSON.stringify(body),
    });
    return { status: r.status, json: await r.json().catch(() => ({})) };
  };
  // Fixtures: customers through the GUI (keeps the shared pickers fresh),
  // project + task over the API on the unique customer.
  window.document.getElementById('tab-customers').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => !byId('panel-customers').hidden, { message: 'the Customers section to show' });
  const mkCustomer = async (name) => {
    window.document.getElementById('customer-name').value = name;
    window.document.getElementById('customer-currency').value = 'EUR';
    window.document.getElementById('customer-rate').value = '90';
    window.document.getElementById('customer-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
    await settle(`the fixture customer ${name} to save`);
    return (await getJson('/api/customers')).customers.find((c) => c.name === name);
  };
  const wfCust = await mkCustomer(`WF-${tag}`);
  const weCust = await mkCustomer(`WE-${tag}`);
  await postJson(`/api/customers/${wfCust.id}/projects`, { code: 'W1', currency: 'EUR', rate_minor: 7000 });
  await postJson(`/api/customers/${wfCust.id}/projects/W1/tasks`, { code: 'T1', name: 'Focus work' });

  // ---- DAY: one billable entry with a note through the dialog (#145) ----
  window.document.getElementById('tab-timesheet').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => !byId('panel-timesheet').hidden, { message: 'the Timesheets section to show' });
  window.document.getElementById('ts-day').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => byId('ts-day').getAttribute('aria-selected') === 'true', {
    message: 'the Day segment to be selected',
  });
  const wfDay = window.document.getElementById('day-date');
  wfDay.value = '2031-04-11';
  ev(wfDay, 'change');
  await waitFor(() => {
    const selected = window.document.querySelector('#week-strip .ws-day.selected');
    return byId('day-date').value === '2031-04-11'
      && !!selected && selected.dataset.date === '2031-04-11';
  }, { message: 'the Day view to load 2031-04-11' });
  window.document.getElementById('day-add').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => dialogOpen(byId('entry-dialog')), { message: 'the Track time entry dialog to open' });
  const wfDlg = window.document.getElementById('entry-dialog');
  check('Track time opens the entry dialog (#141/#145)', wfDlg.open === true || wfDlg.hasAttribute('open'));
  check('the Track time popup offers a visible Cancel (#141)',
    (() => {
      const b = window.document.getElementById('entry-cancel');
      return !b.hidden && /^cancel$/i.test(b.textContent.trim());
    })());
  const wfCustSel = window.document.getElementById('entry-customer');
  wfCustSel.value = wfCust.id;
  ev(wfCustSel, 'change');
  await waitFor(() => [...byId('entry-project').options].some((o) => o.value === 'W1'), {
    message: 'the entry project picker to load W1',
  });
  const wfProjSel = window.document.getElementById('entry-project');
  wfProjSel.value = 'W1';
  ev(wfProjSel, 'change');
  await waitFor(() => [...byId('entry-task').options].some((o) => o.value === 'T1'), {
    message: 'the entry task picker to load T1',
  });
  window.document.getElementById('entry-task').value = 'T1';
  window.document.getElementById('entry-hours').value = '3.25';
  window.document.getElementById('entry-note').value = 'wf: legal research';
  window.document.getElementById('entry-form').dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }));
  await waitFor(() => byId('day-total').textContent.trim() === '3:15', {
    message: 'the Day view to reconcile the new 3.25h entry',
  });
  wfDlg.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  await waitFor(() => !dialogOpen(byId('entry-dialog')), { message: 'Escape to close the entry dialog' });
  const wfEntry = (await getJson('/api/entries?date=2031-04-11')).entries
    .find((e) => e.customer_id === wfCust.id && e.project_code === 'W1');
  check('day entry created on the task, billable, with note (#141)',
    !!wfEntry && wfEntry.hours === 3.25 && wfEntry.task_code === 'T1'
    && /legal research/.test(wfEntry.note) && wfEntry.billable === true);
  check('Day view reconciles the entry into its total (#141)',
    window.document.getElementById('day-total').textContent.trim() === '3:15'
    && [...window.document.querySelectorAll('#day-table tbody tr')].some((r) => r.textContent.includes('W1'))
    && wfDlg.open !== true && !wfDlg.hasAttribute('open'));
  const dayNoteRow = [...window.document.querySelectorAll('#day-table tbody tr')]
    .find((r) => r.textContent.includes('W1'));
  check('project, task and notes share one work column',
    [...window.document.querySelectorAll('#day-table thead th')].map((th) => th.textContent).join(',')
    === 'Tracked time,Hours,Actions'
    && dayNoteRow.cells.length === 3
    && /legal research/.test(dayNoteRow.cells[0].textContent));

  // ---- WEEK: the same entry as a task-level cell, totals reconciled ----
  const wfWeek = window.document.getElementById('week-date');
  wfWeek.value = '2031-04-07';
  ev(wfWeek, 'change');
  await waitFor(() => window.document.querySelector('#week-table input[data-date="2031-04-11"][data-task="T1"]') !== null, {
    message: 'the week grid to render the W1 \u00b7 T1 task-level row',
  });
  const wfRow = [...window.document.querySelectorAll('#week-table tbody tr')].find((r) => r.textContent.includes('W1 \u00b7 T1'));
  const wfCell = window.document.querySelector('#week-table input[data-date="2031-04-11"][data-task="T1"]');
  check('week renders the task-level row with the entry cell (#141/#137)',
    !!wfRow && !!wfCell && wfCell.value === '3.25');
  check('cell accessible name carries project, task and date (#141)',
    /W1 \/ T1/.test((wfCell && wfCell.getAttribute('aria-label')) || '')
    && /2031-04-11/.test((wfCell && wfCell.getAttribute('aria-label')) || ''));
  check('week row total matches the day total (#141)',
    !!wfRow && wfRow.querySelector('.row-total').textContent.trim() === '3:15');

  // ---- TRACKED INVOICE WIZARD (#134): review, then save DRAFT ----
  window.document.getElementById('tab-invoices').dispatchEvent(new window.Event('click', { bubbles: true }));
  await settle('the Invoices section to reload before reading the draft count');
  const invsBefore = (await getJson('/api/invoices')).invoices.length;
  window.eval('iwOpen()');
  await waitFor(() => dialogOpen(byId('invoice-wizard')), {
    message: 'the + Invoice action to open the tracked-work wizard modal',
  });
  window.document.getElementById('iw-customer').value = wfCust.id;
  window.document.getElementById('iw-next').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => byId('iw-step2').hidden === false, { message: 'the invoice wizard to advance to step 2' });
  window.document.getElementById('iw-preset').value = 'custom';
  ev(window.document.getElementById('iw-preset'), 'change');
  const wfFrom = window.document.getElementById('iw-from');
  wfFrom.value = '2031-04-01';
  ev(wfFrom, 'change');
  await settle('the wizard period to reload from the new start date');
  const wfTo = window.document.getElementById('iw-to');
  wfTo.value = '2031-04-30';
  ev(wfTo, 'change');
  await waitFor(() => /W1.*3\.25 h unbilled/.test(byId('iw-projects').textContent), {
    message: 'the wizard to list the fixture project with its unbilled hours',
  });
  const wfBox = window.document.getElementById('iw-projects');
  check('wizard lists exactly the fixture project with unbilled hours (#141)',
    /W1.*3\.25 h unbilled/.test(wfBox.textContent)
    && wfBox.querySelectorAll('input[type=checkbox]').length === 1);
  wfBox.querySelector('input[type=checkbox]').checked = true;
  window.document.getElementById('iw-next').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => /227\.50/.test(byId('iw-summary').textContent + byId('iw-lines').textContent), {
    message: 'the wizard review to total the fixture line at 227.50 EUR',
  });
  const wfReview = window.document.getElementById('iw-summary').textContent + ' | ' + window.document.getElementById('iw-lines').textContent;
  check('review shows the exact line, currency and 227.50 EUR (#141)',
    /227\.50/.test(wfReview) && /EUR/.test(wfReview) && /W1/.test(wfReview));
  check('review is persisted nothing before Save (#141)',
    (await getJson('/api/invoices')).invoices.length === invsBefore);
  window.document.getElementById('iw-save').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => /Draft INV-\d+ created from 1 line/.test(byId('live-region').textContent), {
    message: 'saving the wizard selection to announce the draft',
  });
  check('save announced a draft with Issue still ahead (#141)',
    /Draft INV-\d+ created from 1 line/.test(window.document.getElementById('live-region').textContent));
  check('the wizard dialog closes after saving the draft (#141)',
    !dialogOpen(byId('invoice-wizard')));
  const wfInv = (await getJson('/api/invoices')).invoices.find((i) => i.customer_id === wfCust.id);
  check('exactly one draft exists, locked nothing (#141)',
    (await getJson('/api/invoices')).invoices.length === invsBefore + 1
    && !!wfInv && wfInv.status === 'draft' && /^INV-/.test(wfInv.number));
  const wfLine = wfInv.lines[0];
  check('draft line is the reviewed entry with snapshot money (#141)',
    wfInv.lines.length === 1 && wfLine.entry_id === wfEntry.id && wfLine.task_code === 'T1'
    && wfLine.hours === 3.25 && wfLine.rate_minor === 7000 && wfLine.amount_minor === 22750);
  const wfPdf = await fetch(`${BASE}/api/invoices/${wfInv.id}/pdf`, { headers: { Cookie: SESSION_COOKIE } });
  const wfPut = await fetch(`${BASE}/api/entries/${wfEntry.id}`, {
    method: 'PUT',
    headers: { 'content-type': 'application/json', Cookie: SESSION_COOKIE, 'X-CSRF-Protection': '1' },
    body: JSON.stringify({ date: '2031-04-11', customer_id: wfCust.id, project_code: 'W1', task_code: 'T1', hours: 3.25, note: 'wf: legal research', billable: true }),
  });
  check('draft issued nothing: PDF 409 and source entry still editable (#141)',
    wfPdf.status === 409 && wfPut.status === 200);

  // ---- DASHBOARD states (#135): a saved draft is Open (not closed), so the
  // default Open filter lists it -- searchable there and on All ----
  const wfOpen = window.document.getElementById('inv-tab-open');
  const wfAll = window.document.getElementById('inv-tab-all');
  const wfSearch = window.document.getElementById('invoice-search');
  wfOpen.dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => wfOpen.getAttribute('aria-pressed') === 'true', {
    message: 'the Open tab to become the active invoice filter',
  });
  wfSearch.value = wfInv.number;
  ev(wfSearch, 'input');
  await settle('the draft-number search to re-render the Open list');
  const openRow = [...window.document.querySelectorAll('#invoice-table tbody tr')]
    .find((r) => r.textContent.includes(wfInv.number));
  const openHas = !!openRow;
  check('a saved draft is Open: the default Open filter lists it (#135)',
    openHas && /draft/i.test(openRow.textContent));
  // #624: the draft's actions live on the detail page, not the register row.
  await openDetailFor(wfInv.number);
  check('the draft detail offers the draft actions, never Record payment (#135/#624)',
    detailBtns().includes('Edit') && detailBtns().includes('Issue')
    && detailBtns().includes('Delete') && !detailBtns().includes('Record payment'));
  byId('ip-close').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => byId('invoice-detail-page').hidden === true, {
    message: 'the draft detail to close back to the list',
  });
  wfAll.dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => [...window.document.querySelectorAll('#invoice-table tbody tr')].some((r) => r.textContent.includes(wfInv.number)), {
    message: 'the All tab to list the searched draft',
  });
  const allHas = [...window.document.querySelectorAll('#invoice-table tbody tr')]
    .some((r) => r.textContent.includes(wfInv.number));
  check('draft visible on Open and All; tab states honest (#141/#135)',
    openHas && allHas && wfAll.getAttribute('aria-pressed') === 'true'
    && wfOpen.getAttribute('aria-pressed') === 'false');
  wfSearch.value = '';
  ev(wfSearch, 'input');
  await settle('the cleared draft-number search to re-render');

  // ---- NO BILLABLE WORK: explains itself, persists nothing (#141) ----
  window.eval('iwOpen()');
  await waitFor(() => dialogOpen(byId('invoice-wizard')), {
    message: 'the wizard to reopen for the empty-period check',
  });
  window.document.getElementById('iw-customer').value = weCust.id;
  window.document.getElementById('iw-next').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => byId('iw-step2').hidden === false, { message: 'the invoice wizard to advance to step 2' });
  window.document.getElementById('iw-preset').value = 'custom';
  ev(window.document.getElementById('iw-preset'), 'change');
  const weFrom = window.document.getElementById('iw-from');
  weFrom.value = '2031-05-01';
  ev(weFrom, 'change');
  await settle('the wizard period to reload from the new start date');
  const weTo = window.document.getElementById('iw-to');
  weTo.value = '2031-05-31';
  ev(weTo, 'change');
  await waitFor(() => /No uninvoiced billable work/i.test(byId('iw-projects').textContent), {
    message: 'the empty period to explain there is no billable work',
  });
  check('empty period explains there is no billable work (#141)',
    /No uninvoiced billable work/i.test(window.document.getElementById('iw-projects').textContent));
  window.document.getElementById('iw-next').dispatchEvent(new window.Event('click', { bubbles: true }));
  await waitFor(() => !byId('iw-error').hidden, {
    message: 'forcing an empty period to show its inline error',
  });
  const weErr = window.document.getElementById('iw-error');
  check('forcing an empty period errors inline and drafts nothing (#141)',
    weErr.hidden === false && /no billable|nothing/i.test(weErr.textContent)
    && (await getJson('/api/invoices')).invoices.every((i) => i.customer_id !== weCust.id));

  // ---- TEARDOWN: no fixture survives (#141) ----
  const del = async (path) => {
    const r = await fetch(BASE + path, { method: 'DELETE', headers: { Cookie: SESSION_COOKIE, 'X-CSRF-Protection': '1' } });
    if (r.status >= 300) console.log(`TEARDOWN ${r.status} ${path} ${(await r.text()).slice(0, 120)}`);
    return r;
  };
  await del(`/api/invoices/${wfInv.id}`);
  await del(`/api/entries/${wfEntry.id}`);
  await del(`/api/customers/${wfCust.id}/projects/W1/tasks/T1`);
  await del(`/api/customers/${wfCust.id}/projects/W1`);
  await del(`/api/customers/${wfCust.id}`);
  await del(`/api/customers/${weCust.id}`);
  const left = await getJson('/api/customers');
  const leftInv = await getJson('/api/invoices');
  const leftEnt = await getJson('/api/entries?date=2031-04-11');
  console.log('LEFT ' + JSON.stringify(left.customers.map((c) => [c.name, c.id.slice(0, 8)])));
  const goneCust = left.customers.every((c) => !c.name.startsWith(`WF-${tag}`) && !c.name.startsWith(`WE-${tag}`));
  const goneInv = leftInv.invoices.every((i) => i.id !== wfInv.id);
  const goneEnt = leftEnt.entries.every((e) => e.id !== wfEntry.id);
  check('teardown removed fixture customers (#141)', goneCust);
  check('teardown removed the draft (#141)', goneInv);
  check('teardown removed the entry (#141)', goneEnt);
}

const memberDom = new JSDOM(html, { runScripts: 'outside-only', url: BASE + '/' });
stubMatchMedia(memberDom.window);
memberDom.window.eval(`${appJs}\nshowAccount({ role: "member", name: "Member" }); initSettingsTabs();`);
const memberDocument = memberDom.window.document;
check('members can manage expense categories without admin Settings panels',
  !memberDocument.getElementById('tab-settings').hidden
  && !memberDocument.getElementById('settings-tab-expenses').hidden
  && !memberDocument.getElementById('settings-panel-expenses').hidden
  && memberDocument.getElementById('settings-tab-security').hidden
  && memberDocument.getElementById('settings-panel-security').hidden
  && memberDocument.getElementById('settings-tab-email').hidden
  && memberDocument.getElementById('settings-panel-email').hidden);
memberDom.window.close();

console.log(`\n${failures === 0 ? 'ALL GUI CHECKS PASSED' : failures + ' GUI CHECK(S) FAILED'}`);
process.exit(failures === 0 ? 0 : 1);

// ---- WEEK GRID VIEW: render a project x day grid and click an empty cell ----
console.log('--- extra: week view ---');
