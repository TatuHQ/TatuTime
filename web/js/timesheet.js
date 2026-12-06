// timesheet.js — TatuTime GUI module (ES-module split of web/app.js, #264).
// Moved from the original monolithic app.js; behaviour is unchanged.


import { api, fetchAll, queryString, seg } from './api.js';
import { refreshCalendar } from './calendar.js';
import { $, addDays, announce, askAlert, askConfirm, askPrompt, clearFormError, el, isoDate, mondayOf, panelRefresh, rowAction, showFormError, statusChip, ubuntuIcon } from './dom.js';
import { focusInvoice } from './invoices.js';
import { refreshNotifications } from './notifications.js';
import { showTimesheet } from './route.js';
import { createSeqGuard } from './seq.js';
import { customerName, fillCustomerSelect, fillProjectSelect, fillTaskSelect, refreshProjectPicker, state } from './state.js';

const daySeq = createSeqGuard();
const weekStripSeq = createSeqGuard();

/// The entry list walks its pages in `(date, id)` order — the total order that
/// makes a keyset cursor safe while writes land mid-walk (#334) — and a
/// timesheet is read as a diary: rows in the order the hours were recorded. The
/// views below restore creation order for what they *display* and *copy*: a
/// copy-forward takes the first entry of each project line, so its choice must
/// not depend on where a page boundary fell. `id` breaks ties exactly as the
/// store's own order does; `created_at` alone is not unique.
const byCreatedAt = (a, b) => {
  const at = Date.parse(a.created_at) || 0;
  const bt = Date.parse(b.created_at) || 0;
  if (at !== bt) return at - bt;
  return a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
};

// ----------------------------------------------------------------- day ---

// Hundredths of an hour as `H:MM` (e.g. 425 -> 4:15).
export function fmtHM(hundredths) {
  const totalMin = Math.round(hundredths * 0.6);
  const h = Math.floor(totalMin / 60);
  const m = totalMin % 60;
  return `${h}:${String(m).padStart(2, '0')}`;
}

export function dayDate() {
  return $('day-date').value;
}

export const DAY_NAMES = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
export const MONTH_NAMES = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];

export function setDayLabel() {
  const d = dayDate();
  const [y, m, day] = d.split('-').map(Number);
  const dt = new Date(Date.UTC(y, m - 1, day));
  // Mockup format (#108): "Monday, 28 Sep".
  $('day-label').textContent = `${DAY_NAMES[dt.getUTCDay()]}, ${day} ${MONTH_NAMES[m - 1]}`;
}

// The week strip: totals per day for the week containing the selected day.
export async function refreshWeekStrip() {
  const isCurrent = weekStripSeq();
  const d = dayDate();
  const start = mondayOf(d);
  const end = addDays(start, 6);
  let entries = [];
  try {
    entries = (await fetchAll(`/entries?${queryString({ from: start, to: end })}`, 'entries')).rows;
  } catch {
    if (isCurrent()) $('week-strip').textContent = '';
    return;
  }
  if (!isCurrent()) return; // #575: a newer strip render owns the DOM
  const totals = {};
  for (const e of entries) totals[e.date] = (totals[e.date] || 0) + Math.round(e.hours * 100);
  // A day whose time has been invoiced wears the lock instead of the success
  // tick — the freeze is permanent; the Day view carries the invoice link.
  // #574: a failed required lock read must not reject the strip; paint the
  // totals without lock icons and say why. The Day/Week panels use
  // panelRefresh and keep their stale-data banner.
  let stripLocks;
  try {
    stripLocks = await weekLockIndex();
  } catch (err) {
    if (!isCurrent()) return;
    announce(`Week locks unavailable (${err?.message ?? String(err)}); showing totals without lock icons.`);
    stripLocks = { ids: new Set(), invoiced: new Map() };
  }
  if (!isCurrent()) return; // #575: weekLockIndex may have awaited too
  const invoicedDates = new Set(
    entries.filter((e) => stripLocks.invoiced.has(e.id)).map((e) => e.date),
  );
  const strip = $('week-strip');
  strip.textContent = '';
  for (let i = 0; i < 7; i += 1) {
    const date = addDays(start, i);
    const [y, m, dd] = date.split('-').map(Number);
    strip.appendChild(
      el(
        'button',
        {
          type: 'button',
          cls: 'ws-day p-card' + (date === d ? ' selected' : ''),
          data: { date },
          attrs: date === d ? { 'aria-current': 'date' } : {},
          on: { click: () => selectDay(date) },
        },
        [
          el('span', {
            cls: 'ws-name',
            text: new Date(Date.UTC(y, m - 1, dd)).toUTCString().slice(0, 3),
          }),
          el('span', { cls: 'ws-date', text: String(dd) }),
          el('span', { cls: 'ws-total num', text: fmtHM(totals[date] || 0) }),
          el('span', { cls: 'ws-clock', attrs: { 'aria-hidden': 'true' } }, [ubuntuIcon(invoicedDates.has(date) ? 'lock-locked' : totals[date] ? 'success' : 'history')]),
        ],
      ),
    );
  }
  const sum = Object.values(totals).reduce((a, b) => a + b, 0);
  strip.appendChild(el('span', { cls: 'ws-week num', text: `Week total: ${fmtHM(sum)}` }));
}

export async function selectDay(date) {
  $('day-date').value = date;
  await refreshDay();
}

export function navigateDay(delta) {
  const next = addDays(dayDate(), delta);
  $('day-date').value = next;
  refreshDay();
}

export function refreshDay() {
  // QA-10: a failed load renders the stale-data banner in the Day view instead
  // of silently leaving the previous rows looking current.
  return panelRefresh('panel-day', 'the day view', refreshDayBody);
}

/// Readable task names for the day's task lines. A task name ("Faptic
/// Internal") is more useful in the diary than its short code; one request per
/// distinct project keeps this cheap. A failed lookup falls back to the code,
/// never blocks the day.
async function taskNamesFor(rows) {
  const names = new Map();
  const projects = new Set();
  for (const entry of rows) {
    if (!entry.task_code) continue;
    const key = `${entry.customer_id}|${entry.project_code}`;
    if (projects.has(key)) continue;
    projects.add(key);
    try {
      const data = await api.get(
        `/customers/${seg(entry.customer_id)}/projects/${encodeURIComponent(entry.project_code)}/tasks`,
      );
      for (const task of data.tasks || []) {
        names.set(`${key}|${task.code}`, task.name || task.code);
      }
    } catch {
      // Fall back to the stored task code.
    }
  }
  return names;
}

async function refreshDayBody() {
  const date = dayDate();
  if (!date) return;
  const isDayCurrent = daySeq();
  setDayLabel();
  // #334: every page of the day, not just the first one.
  const { rows } = await fetchAll(`/entries?${queryString({ date })}`, 'entries');
  if (!isDayCurrent()) return; // #188: a newer navigation superseded this
  rows.sort(byCreatedAt); // the diary's own order — see byCreatedAt
  // #108: rows carry a lock indicator when the entry sits on an issued
  // invoice or a submitted/approved week (same lookup the grid uses, cached).
  // #invoiced-permanent: an INVOICED row loses its Edit/Delete actions
  // entirely — the freeze is permanent — and its lock links to the invoice
  // it belongs to. A submitted-week lock has no invoice to name.
  const locks = await weekLockIndex();
  if (!isDayCurrent()) return; // #188: same, after the lock round-trip
  const taskNames = await taskNamesFor(rows);
  if (!isDayCurrent()) return;
  const tbody = $('day-table').querySelector('tbody');
  tbody.textContent = '';
  let total = 0;
  for (const e of rows) {
    total += Math.round(e.hours * 100);
    const locked = locks.ids.has(e.id) || e.imported?.origin.invoiced;
    const inv = locks.invoiced.get(e.id);
    const projName = (state.projectsByCustomer[e.customer_id] || []).find((p) => p.code === e.project_code);
    const projectLabel = projName ? `${e.project_code} — ${projName.name}` : e.project_code;
    const projectLine = `${projectLabel} (${customerName(e.customer_id)})`;
    const taskLabel = e.task_code
      ? taskNames.get(`${e.customer_id}|${e.project_code}|${e.task_code}`) || e.task_code
      : '';
    const hoursCell = el('td', { cls: 'num entry-hours' }, [
      el('span', { text: fmtHM(Math.round(e.hours * 100)) }),
    ]);
    const tr = el(
      'tr',
      { data: { entryId: e.id } }, // C7: target the exact row on jump-to-entry
      [
        // One scannable work cell: project and customer, then task, then the
        // note on its own line (with a deliberate blank line between task and
        // notes). The separated Notes column duplicated the row's subject;
        // keeping them together makes a day read like a diary.
        el('td', { cls: 'entry-main entry-details' }, [
          el('div', { cls: 'entry-project', text: projectLine }),
          taskLabel ? el('div', { cls: 'entry-task', text: taskLabel }) : null,
          e.note ? el('div', { cls: 'entry-note-text', text: e.note }) : null,
          e.billable ? null : el('div', { cls: 'entry-flags' }, [statusChip('non-billable')]),
        ]),
        hoursCell,
        // Row actions use the shared link/danger pattern (the rest of the
        // registers); the bespoke 'pill' treatment was the odd one out and
        // read as a boxed button inside a boxed row (design policy: neutral
        // text actions in tables, positive/negative reserved for primary
        // and destructive page-level actions). Invoiced rows have none: the
        // record is frozen for good, so the cell carries the lock and its
        // invoice instead.
        el('td', { cls: 'actions-col', data: { iconActions: '1' } }, locked
          ? [inv
            ? rowAction('link', inv.number, () => focusInvoice(inv.id),
              `Invoiced on ${inv.number} — locked; activate to open the invoice`, 'lock-locked')
            : el('span', {
              cls: 'lock',
              attrs: {
                role: 'img',
                'aria-label': 'locked',
                title: e.imported?.origin.invoiced ? 'Invoiced in Harvest' : 'In a submitted week — editing is blocked until it is rejected or withdrawn',
              },
            }, [ubuntuIcon('lock-locked')])]
          : [
            rowAction('link', 'Edit', () => startEdit(e), undefined, 'edit'),
            rowAction('danger', 'Delete', () => removeEntry(e), undefined, 'delete'),
          ]),
      ],
    );
    tbody.appendChild(tr);
  }
  $('day-total').textContent = fmtHM(total);
  $('day-table').hidden = rows.length === 0;
  $('entry-date').value = date;
  $('entry-form-date').textContent = date ? `For ${date}` : '';
  // D2: the strip and calendar pulls are independent — fetch them at once.
  await Promise.all([refreshWeekStrip(), refreshCalendar(date), refreshNotifications()]);
}

// Copy-forward (#12, restyled #108): pending rows for the projects worked
// `ago` days before the current one, saved only when the user fills in hours
// (hours must be >= 0.01 to persist). The row's note travels with the copy:
// a day's diary line is project + note, and retyping it defeats the copy.
export async function copyPreviousDay(ago = 1) {
  const target = dayDate();
  const prev = addDays(target, -ago);
  const list = $('copy-rows');
  list.textContent = '';
  let rows = [];
  try {
    rows = (await fetchAll(`/entries?${queryString({ date: prev })}`, 'entries')).rows;
    // Which entry represents a project line here decides which task_code is
    // offered for the copy (#12), so the order is the records' own, not a
    // page's (#334).
    rows.sort(byCreatedAt);
  } catch (err) {
    announce(`Could not read ${prev}: ${err.message}`);
    return;
  }
  if (rows.length === 0) {
    announce(`No entries on ${prev} to copy.`);
    return;
  }
  const seen = new Set();
  for (const e of rows) {
    const key = `${e.customer_id}|${e.project_code}`;
    if (seen.has(key)) continue;
    seen.add(key);
    const input = el('input', {
      type: 'number',
      cls: 'copy-hours',
      attrs: {
        min: '0.01',
        max: '24',
        step: '0.01',
        'aria-label': `Hours for ${e.project_code} on ${target}`,
        placeholder: 'h',
      },
    });
    const note = e.note || '';
    const li = el('li', { cls: 'copy-row' }, [
      el('span', {
        cls: 'copy-label',
        text: `${customerName(e.customer_id)} / ${e.project_code}`,
      }),
      // The note is copied verbatim and shown here so what will be saved is
      // visible before the hours are entered.
      note ? el('span', { cls: 'copy-note', text: note, attrs: { title: note } }) : null,
      input,
      el('button', {
        type: 'button',
        text: 'Save',
        on: {
          click: async () => {
            const hours = Number(input.value);
            if (!(hours >= 0.01 && hours <= 24)) {
              announce('Enter hours between 0.01 and 24.');
              input.focus();
              return;
            }
            try {
              await api.post('/entries', {
                date: target,
                customer_id: e.customer_id,
                project_code: e.project_code,
                task_code: e.task_code || null,
                hours,
                note,
                billable: e.billable !== false,
              });
              li.remove();
              announce(`Copied ${e.project_code} to ${target}.`);
              await refreshDay();
            } catch (err) {
              announce(`Copy failed: ${err.message}`);
            }
          },
        },
      }),
    ]);
    list.appendChild(li);
  }
  announce(`${seen.size} project row(s) ready — enter hours to copy them to ${target}.`);
}

export let entryOpener = null; // focus return target when the dialog closes (#145)
export let entrySaving = false; // guards Escape/close while a save is in flight

// The Day entry form is a modal dialog now (#145): open records the opener
// so closing restores focus; jsdom lacks showModal so the attribute
// fallback (same pattern as #102/#111) keeps the harness honest.
export function showEntryForm(show) {
  const dlg = $('entry-dialog');
  if (show) {
    if (!(dlg.open === true || dlg.hasAttribute('open'))) entryOpener = document.activeElement;
    if (typeof dlg.showModal === 'function') dlg.showModal();
    else dlg.setAttribute('open', '');
    return;
  }
  if (dlg.open === true || dlg.hasAttribute('open')) {
    if (typeof dlg.close === 'function') dlg.close();
    else dlg.removeAttribute('open');
  }
  if (entryOpener && document.contains(entryOpener) && typeof entryOpener.focus === 'function') {
    entryOpener.focus();
  }
  entryOpener = null;
}

export function startEdit(e) {
  showEntryForm(true);
  $('entry-id').value = e.id;
  $('entry-date').value = e.date;
  // Rebuild the customer list around the edited record so an entry whose
  // customer has since been retired still opens and saves (inactive values are
  // otherwise kept out of the picker).
  fillCustomerSelect($('entry-customer'), e.customer_id, true);
  fillProjectSelect($('entry-project'), e.customer_id, e.project_code);
  fillTaskSelect($('entry-task'), e.customer_id, e.project_code, e.task_code);
  $('entry-hours').value = e.hours;
  $('entry-note').value = e.note || '';
  $('entry-billable').checked = e.billable !== false;
  $('entry-form-title').textContent = `Edit entry ${e.id.slice(0, 8)}`;
  $('entry-save').textContent = 'Update entry';
  clearFormError($('entry-error'));
  $('entry-customer').focus(); // #189: the earlier entry-hours focus was immediately stolen
  $('entry-form').scrollIntoView({ behavior: 'smooth', block: 'center' });
}

export function resetEntryForm() {
  $('entry-id').value = '';
  $('entry-hours').value = '';
  $('entry-note').value = '';
  $('entry-billable').checked = true;
  $('entry-date').value = $('day-date').value || isoDate(new Date());
  // Keep a still-active customer for the next entry, but never carry a retired
  // one into a NEW record: the picker offers active customers only.
  const selectedCustomer = state.customers.find((c) => c.id === $('entry-customer').value);
  fillCustomerSelect(
    $('entry-customer'),
    selectedCustomer && selectedCustomer.active !== false ? selectedCustomer.id : '',
    true,
  );
  $('entry-project').value = '';
  fillTaskSelect($('entry-task'), '', null, null);
  $('entry-form-title').textContent = 'Add an entry';
  $('entry-save').textContent = 'Save entry';
  clearFormError($('entry-error'));
}

// #532: opening the dialog for a NEW record used to reset only the selected
// values, so the project picker kept the options of the previous opening and a
// project retired in Settings since then stayed pickable. `resetEntryForm`
// stays the synchronous value reset; this is the open path that also refetches
// the customer's current projects. Pass a null selected code: a new record has
// no project to keep selectable (unlike `startEdit`, which passes the edited
// record's project so a retired one remains pickable).
export async function openEntryForm() {
  resetEntryForm();
  showEntryForm(true);
  $('entry-customer').focus();
  await refreshProjectPicker($('entry-project'), $('entry-customer').value);
}

export async function removeEntry(e) {
  const label = `${e.hours}h on ${e.project_code}`;
  if (!(await askConfirm(`Delete this entry (${label})? This cannot be undone.`))) return;
  try {
    await api.del(`/entries/${seg(e.id)}`);
    announce(`Deleted ${label}.`);
    await refreshDay();
  } catch (err) {
    announce(`Delete failed: ${err.message}`);
  }
}

export async function saveEntry(evt) {
  evt.preventDefault();
  // QA-01: a double click (or a second Enter) must not POST the entry twice.
  // `entrySaving` already exists for the dialog's Escape/close guards, so the
  // same in-flight flag is the single-flight gate: the second submit returns
  // before it reads the form or issues any request.
  if (entrySaving) return;
  clearFormError($('entry-error'));
  const id = $('entry-id').value;
  const projectId = $('entry-project').value;
  if (!projectId) {
    showFormError($('entry-error'), { message: 'Select a project code.' });
    return;
  }
  const body = {
    date: $('entry-date').value,
    customer_id: $('entry-customer').value,
    project_code: projectId,
    task_code: $('entry-task').value || null,
    hours: Number($('entry-hours').value),
    note: $('entry-note').value,
    billable: $('entry-billable').checked,
  };
  entrySaving = true;
  // Readable busy state: the control stays labelled "Save entry" but is
  // disabled and announced as busy for exactly the request's lifetime.
  const saveButton = $('entry-save');
  saveButton.disabled = true;
  saveButton.setAttribute('aria-busy', 'true');
  try {
    if (id) {
      await api.put(`/entries/${seg(id)}`, body);
      announce('Entry updated.');
    } else {
      await api.post('/entries', body);
      announce('Entry added.');
    }
    // #145: saving returns to the timesheet — the dialog closes for creates
    // too; Track time re-opens it with the day kept for the next entry.
    const savedDate = body.date;
    // Keep the table aligned with whatever day was just written, even if it
    // differs from the one being viewed.
    $('day-date').value = savedDate;
    resetEntryForm();
    showEntryForm(false);
    $('day-add').focus();
    await refreshDay();
  } catch (err) {
    showFormError($('entry-error'), err);
  } finally {
    entrySaving = false;
    saveButton.disabled = false;
    saveButton.removeAttribute('aria-busy');
  }
}

// ---------------------------------------------------------------- week ---
// Spreadsheet-style grid (#13): one row per customer+project, Mon–Sun cells
// are editable hour inputs. Blur/Enter saves through the API; clearing a
// cell deletes the entry after confirm. Extra rows (add-row / copy-last-week)
// live client-side until their cells get hours.

export const weekState = {
  extraRows: [], // [{customer_id, project_code, task_code, week}] — week-scoped (#128/#137)
  rowKeys: new Set(), // `${customer_id}::${project_code}` shown in this week (#127)
  days: [],
  seq: 0, // render guard: only the newest fetch may touch the DOM
};

// Entry ids locked by submitted weeks or issued invoices, plus the entry ->
// invoice refs behind the invoice locks. Fetched fresh on every grid render —
// locks can appear while the grid is open (#8/#16). Any ISSUED invoice locks
// its records permanently (settling does not release them), so the invoice
// map covers paid/written-off invoices too; the GUI hides the actions of
// those rows and links the lock to the invoice. Members cannot read
// /invoices (admin tier), so their index carries submission locks only — the
// server still refuses their edits to invoiced entries (409).
export let weekLockCache = { at: 0, ids: null, invoiced: null }; // D2: 5s TTL — one commit reuses it

export async function weekLockIndex() {
  const nowMs = Date.now();
  if (weekLockCache.ids && nowMs - weekLockCache.at < 5000) return weekLockCache;
  const locked = new Set();
  const invoiced = new Map(); // entryId -> { id, number }
  // #189: the two reads are independent — overlap them (was sequential).
  const [subsRes, invsRes] = await Promise.allSettled([
    api.get('/submissions'),
    api.get('/invoices'), // admin-only; a member rejection is the normal arm
  ]);
  // #574: the submission read is required. Treating a failed read as an empty
  // set rendered submitted/approved rows as editable until the TTL expired;
  // throw instead so panelRefresh shows the stale-data banner and keeps the
  // last known cache. The invoice read may legitimately 403 for members.
  if (subsRes.status === 'rejected') throw subsRes.reason;
  for (const s of subsRes.value.submissions || []) {
    if (s.state === 'submitted' || s.state === 'approved') {
      for (const id of s.entry_ids || []) locked.add(id);
    }
  }
  if (invsRes.status === 'fulfilled') {
    for (const i of invsRes.value.invoices || []) {
      if (i.status === 'draft') continue; // only drafts leave lines free
      for (const l of i.lines || []) {
        if (!l.entry_id) continue;
        locked.add(l.entry_id);
        if (!invoiced.has(l.entry_id)) invoiced.set(l.entry_id, { id: i.id, number: i.number });
      }
    }
  }
  weekLockCache = { at: Date.now(), ids: locked, invoiced };
  return weekLockCache;
}

/** Copy the cached lock set and add imported-invoiced ids without touching it. */
export function withImportedLocks(ids, entries) {
  const locked = new Set(ids);
  for (const entry of entries) if (entry.imported?.origin.invoiced) locked.add(entry.id);
  return locked;
}

// #108: the day view now shares this cache, so a mutation that changes lock
// state (submit/decide/issue/pay) must drop it — otherwise a refresh within
// the TTL renders stale locks.
export function invalidateLockCache() {
  weekLockCache = { at: 0, ids: null, invoiced: null };
}

export function weekShort(dateStr) {
  const [y, m, d] = dateStr.split('-').map(Number);
  const dt = new Date(y, m - 1, d);
  return `${String(d).padStart(2, '0')} ${MONTH_NAMES[m - 1]}`; // #189: one month table
}

export function refreshWeek() {
  // QA-10: same contract as the Day view -- stale rows stay, a visible banner
  // names the failure and offers Retry.
  return panelRefresh('panel-week', 'the week view', refreshWeekBody);
}

async function refreshWeekBody() {
  const anchor = $('week-date').value;
  if (!anchor) return;
  const seq = ++weekState.seq;
  const start = mondayOf(anchor);
  $('week-date').value = start;
  const days = [];
  for (let i = 0; i < 7; i += 1) days.push(addDays(start, i));
  weekState.days = days;
  const end = days[6];
  const today = isoDate(new Date());
  $('week-label').textContent = `${weekShort(start)} – ${weekShort(end)} ${end.slice(0, 4)}`;

  const { rows: entries } = await fetchAll(`/entries?${queryString({ from: start, to: end })}`, 'entries');
  // Rows of the week grid appear in the order their lines were first recorded
  // (#334: the page order is `(date, id)`, which is not that order).
  entries.sort(byCreatedAt);
  // Days in the displayed week that carry at least one entry — drives the
  // per-column status icon (mirrors the Day view's week strip).
  const entryDates = new Set(entries.map((e) => e.date));
  const locks = await weekLockIndex();
  const locked = withImportedLocks(locks.ids, entries);
  // Columns whose day carries invoiced time wear the lock (permanent freeze).
  const invoicedDates = new Set(
    entries
      .filter((e) => locks.invoiced.has(e.id) || e.imported?.origin.invoiced)
      .map((e) => e.date),
  );
  if (seq !== weekState.seq) return; // a newer render superseded this one

  // #137: a line is identified by customer + project + TASK (empty task =
  // project-level), so tasks of one project no longer collapse into a row.
  const keyFor = (e) => `${e.customer_id}::${e.project_code}::${e.task_code || ''}`;
  const byKey = new Map();
  const rowFor = (customerId, projectCode, taskCode) => {
    const k = `${customerId}::${projectCode}::${taskCode || ''}`;
    if (!byKey.has(k))
      byKey.set(k, { customer_id: customerId, project_code: projectCode, task_code: taskCode || '', cells: {}, ids: {}, notes: {} });
    return byKey.get(k);
  };
  for (const e of entries) {
    const row = rowFor(e.customer_id, e.project_code, e.task_code || '');
    row.cells[e.date] = (row.cells[e.date] || 0) + Math.round(e.hours * 100);
    (row.ids[e.date] = row.ids[e.date] || []).push(e.id);
    if (e.note) row.notes[e.date] = e.note;
  }
  for (const r of weekState.extraRows)
    if (r.week === start) rowFor(r.customer_id, r.project_code, r.task_code);
  weekState.rowKeys = new Set(byKey.keys()); // what "Add row" must not offer again (#127)

  const table = $('week-table');
  // The caption is static markup and must survive every re-render (#582).
  for (const child of [...table.children]) {
    if (child.tagName !== 'CAPTION') child.remove();
  }

  const htr = el('tr', {}, [
    el('th', { attrs: { scope: 'col' }, text: 'Project' }),
    ...days.map((d) => {
      const [yy, mm, dd] = d.split('-').map(Number);
      // Mirror the Day view's day box (#12/#108): the date sits top-left and
      // the per-day status icon — success when the day has an entry, history
      // when it is empty — sits top-right inside the header cell.
      const hasEntry = entryDates.has(d);
      return el(
        'th',
        {
          attrs: { scope: 'col' },
          cls: d === today ? 'today' : '',
          data: { date: d },
        },
        [
          // The grid lives on an inner span: `display: grid` on the `th` itself
          // drops its table-cell role and collapses every column header into one
          // (see styles.css). The `th` must stay a real table cell.
          el('span', { cls: 'wk-head' }, [
            el('span', { cls: 'wk-date', text: `${dd} ${MONTH_NAMES[mm - 1]}` }),
            el('span', { cls: 'wk-dow', text: new Date(d).toUTCString().slice(0, 3) }),
            el('span', { cls: 'wk-clock', attrs: { 'aria-hidden': 'true' } }, [
              ubuntuIcon(invoicedDates.has(d) ? 'lock-locked' : hasEntry ? 'success' : 'history'),
            ]),
          ]),
        ],
      );
    }),
    el('th', { attrs: { scope: 'col' }, cls: 'num', text: 'Week' }),
  ]);
  table.appendChild(el('thead', {}, [htr]));

  const tbody = el('tbody');
  const sorted = Array.from(byKey.values()).sort(
    (a, b) =>
      customerName(a.customer_id).localeCompare(customerName(b.customer_id)) ||
      a.project_code.localeCompare(b.project_code) ||
      a.task_code.localeCompare(b.task_code),
  );
  const dayTotals = days.map(() => 0);
  for (const row of sorted) {
    let weekTotal = 0;
    let anyLocked = false;
    const projects = state.projectsByCustomer[row.customer_id] || [];
    const projName = projects.find((p) => p.code === row.project_code);
    const cells = days.map((d, i) => {
      const hundredths = row.cells[d];
      const ids = row.ids[d] || [];
      if (hundredths) {
        weekTotal += hundredths;
        dayTotals[i] += hundredths;
      }
      const isLocked = ids.some((id) => locked.has(id));
      if (isLocked) anyLocked = true;
      const input = el('input', {
        type: 'number',
        cls: 'cell-input',
        value: hundredths ? (hundredths / 100).toFixed(2) : '',
        attrs: {
          min: '0.01',
          max: '24',
          step: '0.01',
          inputmode: 'decimal',
          'aria-label': `${row.project_code}${row.task_code ? ' / ' + row.task_code : ''}, ${customerName(row.customer_id)}, ${d}: hours`,
          ...(isLocked ? { disabled: '' } : {}),
        },
        data: {
          customer: row.customer_id,
          project: row.project_code,
          task: row.task_code,
          date: d,
          ids: ids.join(','),
          was: hundredths ? (hundredths / 100).toFixed(2) : '',
        },
      });
      const children = [input];
      // #126: cells that hold an entry always show the note affordance —
      // filled ¶ with a note, faint ✎ to add one — editing IN the grid via
      // the #102 dialog instead of jumping to the day view.
      if (ids.length > 0) {
        const hasNote = Boolean(row.notes[d]);
        children.push(
          el('button', {
            type: 'button',
            cls: hasNote ? 'note-flag' : 'note-flag note-empty',
            attrs: {
              title: row.notes[d] || 'Add a note',
              'aria-label': hasNote
                ? `Note: ${row.notes[d]}. Activate to edit.`
                : `Add a note for ${row.project_code} on ${d}`,
            },
            on: { click: () => editCellNote(ids[0], isLocked) },
          }, [ubuntuIcon(hasNote ? 'comments' : 'edit')]),
        );
      }
      return el(
        'td',
        { cls: `cell${hundredths ? ' has' : ''}${isLocked ? ' locked' : ''}` },
        children,
      );
    });
    const tr = el(
      'tr',
      { cls: anyLocked ? 'has-lock' : '' },
      [
        el('th', { attrs: { scope: 'row' }, cls: 'row-band' }, [
          el('div', {
            cls: 'entry-project',
            text: `${row.project_code}${row.task_code ? ' · ' + row.task_code : ''}${projName && !row.task_code ? ` — ${projName.name}` : ''}`,
            attrs: row.task_code ? { title: `${row.project_code} / ${row.task_code}` } : {},
          }),
          el('div', { cls: 'entry-customer', text: customerName(row.customer_id) }),
        ]),
        ...cells,
        el('td', { cls: 'num row-total' }, [
          el('span', { text: fmtHM(weekTotal) }),
          anyLocked
            ? (() => {
              // The row's first invoiced entry names the lock's target; a
              // submitted-week-only row keeps the plain (unlinked) lock.
              let ref = null;
              for (const ids of Object.values(row.ids)) {
                for (const id of ids) {
                  ref = locks.invoiced.get(id);
                  if (ref) break;
                }
                if (ref) break;
              }
              return ref
                ? rowAction('link', ref.number, () => focusInvoice(ref.id),
                  `Invoiced on ${ref.number} — locked; activate to open the invoice`, 'lock-locked')
                : el('span', {
                  cls: 'lock',
                  attrs: { role: 'img', 'aria-label': 'locked', title: 'This row holds locked entries' },
                }, [ubuntuIcon('lock-locked')]);
            })()
            : null,
        ]),
      ],
    );
    tbody.appendChild(tr);
  }
  if (sorted.length === 0) {
    tbody.appendChild(el('tr', {}, [
      el('td', { cls: 'week-empty-notice', attrs: { colspan: String(days.length + 2) } }, [
        el('strong', { text: 'No time logged' }),
        el('p', { text: "You haven't recorded any time yet this week." }),
      ]),
    ]));
  }
  table.appendChild(tbody);

  const grandRow = el('tr', {}, [
    el('th', { attrs: { scope: 'row' }, text: 'Day totals' }),
    ...dayTotals.map((t) => el('td', { cls: 'num day-total', text: t ? fmtHM(t) : '0' })),
    el('td', { cls: 'num week-total', text: fmtHM(dayTotals.reduce((a, b) => a + b, 0)) }),
  ]);
  table.appendChild(el('tfoot', {}, [grandRow]));

}

// Inline cell save (#13): blur or Enter commits the typed hours.
export async function commitCell(input) {
  const raw = input.value.trim();
  const was = input.dataset.was || '';
  if (raw === was) return;
  const customerId = input.dataset.customer;
  const projectCode = input.dataset.project;
  const date = input.dataset.date;
  const ids = (input.dataset.ids || '').split(',').filter(Boolean);
  try {
    if (raw === '') {
      if (ids.length === 0) return;
      const label = `${was}h on ${projectCode}, ${date}`;
      if (!(await askConfirm(`Delete this entry (${label})?`))) {
        input.value = was;
        return;
      }
      for (const id of ids) await api.del(`/entries/${seg(id)}`);
      announce(`Deleted ${label}.`);
    } else if (ids.length === 1) {
      const existing = await api.get(`/entries/${seg(ids[0])}`);
      await api.put(`/entries/${seg(ids[0])}`, {
        date,
        customer_id: customerId,
        project_code: projectCode,
        task_code: existing.task_code || null,
        hours: Number(raw),
        note: existing.note || '',
        billable: existing.billable !== false,
      });
      announce(`Saved ${raw}h — ${projectCode}, ${date}.`);
    } else if (ids.length > 1) {
      const merge = await askConfirm(
        `This cell combines ${ids.length} entries for ${projectCode} on ${date}. Saving sets the first to ${raw}h and removes the others.`,
      );
      if (!merge) {
        input.value = was;
        return;
      }
      const existing = await api.get(`/entries/${seg(ids[0])}`);
      await api.put(`/entries/${seg(ids[0])}`, {
        date,
        customer_id: customerId,
        project_code: projectCode,
        task_code: existing.task_code || null,
        hours: Number(raw),
        note: existing.note || '',
        billable: existing.billable !== false,
      });
      for (const id of ids.slice(1)) await api.del(`/entries/${seg(id)}`);
      announce(`Merged ${projectCode} on ${date} to ${raw}h.`);
    } else {
      await api.post('/entries', {
        date,
        customer_id: customerId,
        project_code: projectCode,
        task_code: input.dataset.task || null,
        hours: Number(raw),
        note: '',
        billable: true,
      });
      announce(`Added ${raw}h — ${projectCode}${input.dataset.task ? ' / ' + input.dataset.task : ''}, ${date}.`);
    }
    await refreshWeek();
  } catch (err) {
    // Keep the typed value visible; surface the error without losing work.
    announce(`Save failed: ${err.message}`);
    input.focus();
    try {
      await refreshWeek();
      const again = [...document.querySelectorAll('#week-table input.cell-input')].find(
        (i) =>
          i.dataset.customer === customerId && i.dataset.project === projectCode &&
          (i.dataset.task || '') === (input.dataset.task || '') && i.dataset.date === date,
      );
      if (again) {
        again.value = raw;
        again.focus();
      }
    } catch { /* grid refresh failure is secondary */ }
  }
}

export function navigateWeek(delta) {
  $('week-date').value = addDays($('week-date').value, delta * 7);
  refreshWeek();
}

// Append an extra grid row for the displayed week; returns false when the
// line already exists (#127/#128 — the row set belongs to one week).
export function addWeekRow(customerId, projectCode, taskCode, week) {
  if (
    weekState.extraRows.some(
      (r) =>
        r.week === week &&
        r.customer_id === customerId &&
        r.project_code === projectCode &&
        (r.task_code || '') === (taskCode || ''),
    )
  ) {
    return false;
  }
  weekState.extraRows.push({ customer_id: customerId, project_code: projectCode, task_code: taskCode || '', week });
  return true;
}

// ------------------------------------------------- week: add a project row ---
//
// #172 follow-up: the Week grid's "+ Add row" picks a customer/project/task and
// appends an EMPTY row — hours go in that row's day cells, so a whole week is
// entered at once instead of day by day. Mirrors the Day entry dialog's modal +
// focus-return contract (#145), but carries no hours/date fields.

export let weekRowOpener = null; // focus return target when the dialog closes

export function showWeekRowForm(show) {
  const dlg = $('week-row-dialog');
  if (show) {
    if (!(dlg.open === true || dlg.hasAttribute('open'))) weekRowOpener = document.activeElement;
    if (typeof dlg.showModal === 'function') dlg.showModal();
    else dlg.setAttribute('open', '');
    return;
  }
  if (dlg.open === true || dlg.hasAttribute('open')) {
    if (typeof dlg.close === 'function') dlg.close();
    else dlg.removeAttribute('open');
  }
  if (weekRowOpener && document.contains(weekRowOpener) && typeof weekRowOpener.focus === 'function') {
    weekRowOpener.focus();
  }
  weekRowOpener = null;
}

export function resetWeekRowForm() {
  $('week-row-customer').value = '';
  fillProjectSelect($('week-row-project'), '', null); // "Choose a customer first…"
  fillTaskSelect($('week-row-task'), '', null, null); // "Choose a project first…"
  clearFormError($('week-row-error'));
}

export function openWeekRowForm() {
  resetWeekRowForm();
  fillCustomerSelect($('week-row-customer'), '', true);
  const start = $('week-date').value || mondayOf(isoDate(new Date()));
  $('week-row-week').textContent =
    `New row for the week of ${weekShort(start)} – ${weekShort(addDays(start, 6))}`;
  showWeekRowForm(true);
  $('week-row-customer').focus();
}

// Focus the new row's first day cell once the grid has re-rendered, so the user
// can type straight into Monday. Cells render Mon–Sun in document order.
function focusWeekRowCell(customerId, projectCode, taskCode) {
  const input = [...document.querySelectorAll('#week-table input.cell-input')].find(
    (i) =>
      i.dataset.customer === customerId &&
      i.dataset.project === projectCode &&
      (i.dataset.task || '') === (taskCode || ''),
  );
  if (input) input.focus();
}

export async function saveWeekRow(evt) {
  evt.preventDefault();
  clearFormError($('week-row-error'));
  const customerId = $('week-row-customer').value;
  const projectCode = $('week-row-project').value;
  const taskCode = $('week-row-task').value || '';
  if (!customerId) {
    showFormError($('week-row-error'), { message: 'Select a customer.' });
    return;
  }
  if (!projectCode) {
    showFormError($('week-row-error'), { message: 'Select a project code.' });
    return;
  }
  if (!addWeekRow(customerId, projectCode, taskCode, $('week-date').value)) {
    showFormError($('week-row-error'), { message: 'That project row is already in this week.' });
    return;
  }
  showWeekRowForm(false);
  announce(`Added ${projectCode}${taskCode ? ' / ' + taskCode : ''} — enter hours in its cells.`);
  await refreshWeek();
  focusWeekRowCell(customerId, projectCode, taskCode);
}

// Copy the source week's PROJECT LINES into the displayed week — never the
// time entries (#128). Rows are week-scoped, re-copying is idempotent, and
// the announcement reports what actually happened.
// In-place note editing for week-grid cells (#126). The dialog pre-fills
// the current note; save PUTs the entry with its hours untouched; cancel
// leaves the record unchanged (never a partial write). Locked entries are
// read-only — the note is shown, not edited, matching the cell's lock.
export async function editCellNote(id, isLocked) {
  try {
    const e = await api.get(`/entries/${seg(id)}`);
    if (isLocked) {
      await askAlert(
        e.note
          ? `Locked entry note (${e.project_code}, ${e.date}): ${e.note}`
          : `This entry is locked (issued invoice or submitted week), so no note can be added.`,
      );
      return;
    }
    const note = await askPrompt(`Note for ${e.project_code} on ${e.date}:`, e.note || '');
    if (note === null) {
      announce('Note unchanged.');
      return;
    }
    await api.put(`/entries/${seg(id)}`, {
      date: e.date,
      customer_id: e.customer_id,
      project_code: e.project_code,
      task_code: e.task_code || null,
      hours: e.hours,
      note: note.trim(),
      billable: e.billable !== false,
    });
    announce('Note saved.');
    await refreshWeek();
  } catch (err) {
    announce(`Note failed: ${err.message}`);
  }
}

export async function copyLastWeek(weeksAgo = 1) {
  const targetWeek = $('week-date').value; // Monday of the displayed week
  const start = addDays(targetWeek, -7 * weeksAgo);
  const end = addDays(start, 6);
  try {
    const { rows } = await fetchAll(`/entries?${queryString({ from: start, to: end })}`, 'entries');
    // One row per project line, first-recorded wins (#334: the page order is
    // `(date, id)`, so the choice is restored here rather than left to the
    // cursor).
    rows.sort(byCreatedAt);
    const seen = new Set();
    let added = 0;
    for (const e of rows) {
      const k = `${e.customer_id}|${e.project_code}|${e.task_code || ''}`;
      if (seen.has(k)) continue;
      seen.add(k);
      if (addWeekRow(e.customer_id, e.project_code, e.task_code || '', targetWeek)) added += 1;
    }
    await refreshWeek();
    if (seen.size === 0) {
      announce(`Nothing to copy: no project lines in the week of ${start}.`);
    } else if (added === 0) {
      announce(`Already copied: all ${seen.size} project row(s) from ${start} are in this week. No hours copied.`);
    } else {
      announce(`Copied ${added} project row(s) from ${start} — hours left blank, nothing saved yet.`);
    }
  } catch (err) {
    announce(`Copy failed: ${err.message}`);
  }
}

export async function jumpToEntry(entryId) {
  const e = await api.get(`/entries/${seg(entryId)}`);
  showTimesheet('ts-day'); // suppressed — we await the refresh ourselves
  $('day-date').value = e.date;
  await refreshDay();
  startEdit(e);
  const target = document.querySelector(`#day-table tbody tr[data-entry-id="${entryId}"]`);
  if (target) target.scrollIntoView({ behavior: 'smooth' });
}

