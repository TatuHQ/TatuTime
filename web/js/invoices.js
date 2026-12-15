// invoices.js — TatuTime GUI module (ES-module split of web/app.js, #264).
// Moved from the original monolithic app.js; behaviour is unchanged.


import { api, seg } from './api.js';
import { catalogItems } from './billing.js';
import { startApp, switchTab } from './boot.js';
import { $, announce, askConfirm, askPrompt, clearFormError, el, formatMoney, iconActionsCell, panelRefresh, rowAction, showFormError, singleFlight, statusChip } from './dom.js';
import { convertMinor, currencyCode, fetchRateQuote } from './fx.js';
import { applyRoute, normaliseRoute, setActiveInvoiceDetail } from './route.js';
import { createSeqGuard } from './seq.js';
import { closeSelectMenus, enhanceSelect } from './select.js';
import { pdfDeadline, renderPdfDocument } from './pdf.js';
import { customerName, fillCustomerSelect, state } from './state.js';
import { MONTH_NAMES, invalidateLockCache } from './timesheet.js';

const invoiceSeq = createSeqGuard();

// The Settings view that owns SMTP configuration. Kept in ONE place so the
// recipient dialog's "Open Settings" lands on the Email section.
export const EMAIL_SETTINGS_ROUTE = '/settings/email';

// -------------------------------------------------------------- invoices ---


export function refreshInvoices() {
  // QA-10: a failed load keeps the last invoice rows and shows the visible
  // banner with Retry instead of leaving the register looking current.
  return panelRefresh('panel-invoices', 'the invoice register', refreshInvoicesBody);
}

async function refreshInvoicesBody() {
  // #188: GET /invoices is admin-tier (src/lib.rs). Previously an un-caught
  // 403 rejection aborted member boot (Promise.all in startApp), so members
  // never got the page title, timer wiring or version label.
  if (!state.isAdmin) return;
  const isInvoiceCurrent = invoiceSeq();
  const data = await api.get('/invoices');
  if (!isInvoiceCurrent()) return; // a newer refresh superseded this one
  const invoices = dashFilter(data.invoices || []); // #135 filters + sort
  const tbody = $('invoice-table').querySelector('tbody');
  tbody.textContent = '';
  for (const inv of invoices) {
    // Balance semantics (#114): legacy paid docs without a ledger count as
    // fully settled; a written-off balance is forgiven, not outstanding.
    const balance = invBalance(inv); // #189: shared semantic
    const open = isOpenInvoice(inv);
    // The frozen subject (#354): snapshot at issue, display only. It rides
    // under the invoice number as a quiet subtitle, never as a new column and
    // never as editable text.
    const subject = String(inv.subject || '').trim();
    tbody.appendChild(
      el('tr', {
        attrs: {
          tabindex: '0',
          'aria-label': `Invoice ${inv.number}${subject ? ` — ${subject}` : ''} — activate to open`,
        },
        data: { invoiceId: inv.id },
        on: {
          // #624: selecting the row (its Open button, a click anywhere on the
          // row, or Enter with the row focused) opens the dedicated detail
          // page; the row itself is the opener focus returns to on Back.
          click: (e) => {
            if (!e.target.closest('button')) openInvoiceDetail(inv.id, e.currentTarget);
          },
          keydown: (e) => {
            if (e.key === 'Enter') openInvoiceDetail(inv.id, e.currentTarget);
          },
        },
      }, [
        el('th', { attrs: { scope: 'row' } }, [
          el('span', { text: inv.number }),
          subject ? el('span', { cls: 'inv-row-subject', text: subject }) : null,
        ]),
        el('td', { text: customerName(inv.customer_id) }),
        el('td', { text: `${inv.period_from} → ${inv.period_to}` }),
        el('td', { cls: 'num', text: `${inv.currency} ${formatMoney(inv.total_minor)}` }),
        el('td', { cls: 'num', text: open ? `${inv.currency} ${formatMoney(balance)}` : '\u2014' }),
        el('td', {}, [
          statusChip(statusLabel(inv.status), open),
          inv.superseded_by
            ? el('span', {
              cls: 'inv-imported',
              attrs: { title: 'Superseded by a correction revision; this document stays as history' },
            }, [statusChip('Superseded')])
            : null,
          inv.supersedes
            ? el('span', {
              cls: 'inv-imported',
              attrs: { title: 'Correction revision of the earlier document with the same number' },
            }, [statusChip('Correction')])
            : null,
        ]),
        iconActionsCell([
          // #624: the register row is a single entry point into the detail page;
          // the lifecycle actions moved there (detailActions, rendered on open).
          rowAction('link', 'Open', (evt) => openInvoiceDetail(inv.id, evt.currentTarget.closest('tr')),
            'Open this invoice', 'show'),
        ]),
      ]),
    );
  }
  $('invoice-empty').hidden = invoices.length !== 0;
  $('invoice-empty').textContent = (data.invoices || []).length && !invoices.length
    ? 'No invoices match the current filters.'
    : 'No invoices yet.';
  if (invoicePreview) {
    // #624: the detail page re-renders from the *unfiltered* list, so a payment
    // or write-off that moves the invoice out of the active register filter
    // still updates the open document instead of tearing it down.
    const fresh = (data.invoices || []).find((i) => i.id === invoicePreview.id);
    if (fresh) {
      const opener = invoicePreview.opener;
      // #349: awaited so callers that act on the refreshed panel (the delivery
      // actions) see the new render and history, not the pre-action state.
      await openInvoicePreview({ ...fresh }, opener && document.contains(opener) ? opener : null);
    } else {
      // The invoice is genuinely gone (deleted) — close the detail and return.
      closeInvoiceDetail();
    }
  }
  await refreshInvoiceSummary(data.invoices || []); // #189: reuse the list we just fetched
}

export async function refreshInvoiceSummary(preloaded) {
  const s = await api.get('/invoices/summary');
  const outstanding = Object.entries(s.outstanding || {})
    .map(([cur, minor]) => `${cur} ${formatMoney(minor)}`);
  // The count band speaks the same UK lifecycle vocabulary as the register
  // chips (#359): the persisted `issued` status reads "Sent", so the band and
  // the chips can never disagree. The parts are spans rather than one string so
  // the phone can stack the balances under the counts while desktop keeps the
  // single `·` line (see `.invoice-summary` in styles.css).
  const counts = [
    `Draft ${s.draft}`,
    `Sent ${s.issued}${s.overdue ? ` (${s.overdue} overdue)` : ''}`,
    ...(s.partly_paid ? [`Partly paid ${s.partly_paid}`] : []),
    `Paid ${s.paid}`,
    ...(s.written_off ? [`Written off ${s.written_off}`] : []),
  ].join(' · ');
  $('invoice-summary').replaceChildren(
    el('span', { cls: 'invoice-stats', text: counts }),
    ...(outstanding.length
      ? [el('span', { cls: 'invoice-outstanding' }, [
        el('span', { cls: 'invoice-outstanding-label', text: 'Outstanding: ' }),
        ...outstanding.map((text) => el('span', { cls: 'invoice-amount', text })),
      ])]
      : []),
  );
  // #135 overview band: tiles + monthly chart (balances & ledger are the truth)
  // #189: the invoice list is passed through from refreshInvoices (and from
  // the chained call at its foot) instead of a third GET /invoices per
  // filter change; standalone callers still fetch once.
  try {
    const listed = preloaded ?? (await api.get('/invoices')).invoices ?? [];
    // A superseded original stays in the register but never double-counts in
    // the overview; only correction revisions are active invoices.
    const all = listed.filter((invoice) => !invoice.superseded_by);
    if (all.length && !dash.currency) dash.currency = all.find((i) => i.status !== 'draft')?.currency || '';
    dashRenderOverview(all);
  } catch { /* overview is additive; table remains authoritative */ }
}

// Record a full or partial payment (#114). The amount is prefilled with the
// outstanding balance; paying the exact balance settles the invoice.
export async function recordPayment(inv, balance) {
  const amount = await askPrompt(
    `Amount to record (${inv.currency} ${formatMoney(balance)} outstanding):`,
    formatMoney(balance),
  );
  if (amount === null) return; // dialog dismissed
  const trimmed = String(amount).trim();
  if (!trimmed) {
    announce('Record payment cancelled.');
    return;
  }
  const minor = Math.round(Number(trimmed) * 100);
  if (!Number.isFinite(minor) || minor <= 0) {
    announce('Enter a positive amount, e.g. 150.00.');
    return;
  }
  const reference = (await askPrompt('Payment reference (optional):')) || '';
  // #639: the actual payment date, blank = today. The server stamps `now`
  // when the field is absent, so only a real date rides in the payload —
  // validated client-side first (YYYY-MM-DD, not in the future) so a typo
  // never reaches the wire.
  const today = new Date().toISOString().slice(0, 10);
  const dateAnswer = await askPrompt('Payment date (YYYY-MM-DD, blank = today):', today);
  if (dateAnswer === null) return; // dialog dismissed
  const dateText = String(dateAnswer).trim();
  let receivedAt = null;
  if (dateText) {
    const midnight = Date.parse(`${dateText}T00:00:00Z`);
    const valid = /^\d{4}-\d{2}-\d{2}$/.test(dateText)
      && !Number.isNaN(midnight)
      // Round-trip: rejects overflow dates like 2026-02-30 that parse nowhere.
      && new Date(midnight).toISOString().slice(0, 10) === dateText
      && dateText <= today; // the server refuses future dates (UTC today)
    if (!valid) {
      announce('Enter a valid payment date as YYYY-MM-DD, not in the future.');
      return;
    }
    receivedAt = dateText;
  }
  try {
    const body = { reference, amount_minor: minor };
    if (receivedAt) body.received_at = receivedAt;
    const paid = await api.post(`/invoices/${seg(inv.id)}/pay`, body);
    invalidateLockCache(); // full settlement releases the invoice's entry locks
    if (paid.status === 'paid') {
      announce('Invoice marked paid.');
    } else {
      const rest = invBalance(paid); // #189: shared semantic
      announce(`Payment recorded. ${paid.currency} ${formatMoney(rest)} still outstanding.`);
    }
    await refreshInvoices();
    // Marking an invoice paid offers the accountant copy in the same dialog the
    // register's Email copy action opens, pre-filled from Settings → Company.
    if (paid.status === 'paid') await offerAccountantCopy(paid);
  } catch (err) {
    announce(err.message);
  }
}

// Forgive the remaining balance (#114): the reason is required and the
// state is final, so a prompt + confirm gate the action.
export async function writeOffInvoice(inv, balance) {
  const reason = await askPrompt(
    `Write off ${inv.currency} ${formatMoney(balance)} of ${inv.number} — reason (required):`,
  );
  const r = String(reason ?? '').trim();
  if (!r) {
    announce('Write off cancelled.');
    return;
  }
  if (!(await askConfirm(`Write off ${inv.number}? The balance stops counting as outstanding.`))) return;
  try {
    await api.post(`/invoices/${seg(inv.id)}/write-off`, { reason: r });
    // #188: a write-off leaves `is_open()` (src/lock.rs locks only open
    // invoices), so it RELEASES the entry locks — the same #108 cache rule
    // that issue/pay/submit/decide follow applies here.
    invalidateLockCache();
    announce(`${inv.number} written off.`);
    await refreshInvoices();
  } catch (err) {
    announce(err.message);
  }
}

// Same resolution order as the server (#116): customer terms → org template
// terms → legacy net-14 from the period end. Only the confirm text; the
// server always owns the persisted value.
export async function dueDatePreview(inv) {
  try {
    const c = state.customers.find((x) => x.id === inv.customer_id);
    let terms = c && c.payment_terms ? c.payment_terms : null;
    if (!terms) {
      const t = await api.get('/admin/invoice-template');
      terms = (t.template || {}).payment_terms || null;
    }
    const fixed = { upon_receipt: 0, net_15: 15, net_20: 20, net_30: 30, net_45: 45 };
    const d = new Date();
    if (terms) {
      const days = terms.kind === 'custom' ? Number(terms.days) : fixed[terms.kind];
      if (!Number.isFinite(days)) return null;
      d.setTime(d.getTime() + days * 86400000);
      return { date: d.toISOString().slice(0, 10), label: terms.kind };
    }
    d.setTime(new Date(`${inv.period_to}T00:00:00Z`).getTime() + 14 * 86400000);
    return { date: d.toISOString().slice(0, 10), label: 'legacy net-14' };
  } catch {
    return null; // terms are a hint only; never block the action
  }
}

export async function issueInvoice(inv) {
  const preview = await dueDatePreview(inv);
  const due = preview
    ? ` It will be due ${preview.date} (${preview.label}).`
    : '';
  if (!(await askConfirm(`Issue this invoice?${due} Its entries will be locked from editing, then the email dialog opens.`))) return;
  const id = inv.id;
  try {
    const issued = await api.post(`/invoices/${seg(id)}/issue`);
    invalidateLockCache(); // issuing locks its entries
    announce('Invoice issued.');
    await refreshInvoices();
    // Issuing is the moment the customer needs the document: open the same
    // recipient dialog the Email action uses, pre-filled from the customer's
    // on-file addresses. Sending stays an explicit choice; closing it leaves
    // the invoice issued.
    await openSendEmailDialog(issued && issued.id ? issued : { ...inv, status: 'issued' });
  } catch (err) {
    announce(err.message);
  }
}

// One phrasing for a delivered/queued send (#130): "disabled" means the
// transport is a logged no-op — the UI must not claim the customer got it.
export function emailOutcome(res, base) {
  return res.transport === 'smtp'
    ? base
    : `NOT sent (SMTP not configured) — would go to ${res.sent_to}. Set smtp.host in Settings.`;
}

// ------------------------------------------- invoice email recipients ---
//
// #139 follow-up: choosing who receives an invoice. Both delivery entry points
// -- the detail panel's `Send email` and the register's Email row action --
// open this dialog instead of posting immediately, so the admin sees which
// addresses are on file, can tick more than one and can add one that is not.
//
// The SMTP probe is advisory: when the transport is not configured the server
// would only log the message, so the dialog says so, disables Send and links
// to Settings rather than pretending a delivery happened.
const sendEmail = {
  invoice: null,
  opener: null,
  defaultRecipient: '',
  configured: true,
  receipts: [],
};

// #576: the dialog is a singleton and its recipient list is rendered after two
// awaits. Increment on every open/close so only the newest open may paint; a
// stale completion must not pair invoice B's send with customer A's addresses.
let sendEmailSeq = 0;

/// Addresses known for a customer, billing first. The flagged billing contact
/// wins; without one the legacy `email` is the default. Duplicates collapse
/// case-insensitively onto the first spelling.
export function emailCandidates(customer) {
  const seen = new Set();
  const list = [];
  const add = (email, label, checked) => {
    const address = String(email || '').trim();
    const key = address.toLowerCase();
    if (!address || seen.has(key)) return;
    seen.add(key);
    list.push({ email: address, label, checked });
  };
  const contactLabel = (contact, billing) => {
    const name = String(contact.name || '').trim() || contact.email;
    const role = String(contact.role || '').trim();
    return `${name}${role ? ` — ${role}` : ''}${billing ? ' (billing)' : ''}`;
  };
  const contacts = (customer?.contacts || []).filter((c) => c && String(c.email || '').trim());
  // At most one contact is flagged billing (domain::validate_customer_input).
  const billing = contacts.find((c) => c.billing) || null;
  if (billing) add(billing.email, contactLabel(billing, true), true);
  else if (String(customer?.email || '').trim()) add(customer.email, 'Billing email', true);
  for (const contact of contacts) {
    if (contact !== billing) add(contact.email, contactLabel(contact, contact.billing), false);
  }
  // The legacy top-level address stays selectable even when a contact is
  // flagged, unless it is the same address the contact already contributed.
  if (String(customer?.email || '').trim()) add(customer.email, 'Customer email', false);
  return list;
}

/// Split the comma-separated "Add another email" field. Every entry must be
/// non-empty, carry exactly one `@` and no whitespace or control characters;
/// the first invalid entry names itself in the returned error.
export function parseExtraEmails(raw) {
  const parts = String(raw || '').split(',').map((s) => s.trim()).filter(Boolean);
  const emails = [];
  for (const address of parts) {
    const [local, domain, ...rest] = address.split('@');
    const invalid = !local || !domain || rest.length > 0
      || /\s/.test(address)
      || /[\u0000-\u001f\u007f]/.test(address)
      || address.length > 320;
    if (invalid) return { emails: [], error: `“${address}” is not a valid email address.` };
    emails.push(address);
  }
  return { emails, error: '' };
}

// Case-insensitive de-duplication: first spelling and first order win, the
// same rule the server applies to the list it receives.
function uniqueRecipients(list) {
  const seen = new Set();
  const out = [];
  for (const address of list) {
    const key = String(address).trim().toLowerCase();
    if (!key || seen.has(key)) continue;
    seen.add(key);
    out.push(String(address).trim());
  }
  return out;
}

function renderSendEmailCandidates(candidates) {
  const host = $('send-email-recipients');
  host.textContent = '';
  candidates.forEach((candidate, index) => {
    const id = `send-email-r-${index}`;
    const box = el('input', {
      attrs: { type: 'checkbox', id, value: candidate.email },
      on: { change: () => clearFormError($('send-email-error')) },
    });
    box.checked = candidate.checked;
    // The label owns the box (`for`/`id`), and the address itself is the
    // supporting text so the admin never ticks an address they cannot see.
    host.appendChild(el('label', { attrs: { for: id } }, [
      box,
      el('span', {}, [
        el('span', { text: candidate.label }),
        el('span', { cls: 'send-email-contact-meta', text: ` — ${candidate.email}` }),
      ]),
    ]));
  });
  $('send-email-empty').hidden = candidates.length !== 0;
}

/// The expense receipt files an email can carry: names only, resolved by the
/// server from the invoice's expense lines. A 403/404 leaves the option hidden;
/// it never blocks opening the dialog.
async function invoiceReceiptCandidates(inv) {
  if (!inv?.id) return [];
  try {
    const data = await api.get(`/invoices/${seg(inv.id)}/receipts`);
    return (data.receipts || []).filter((receipt) => receipt && receipt.name);
  } catch {
    return [];
  }
}

function renderReceiptOption(receipts) {
  sendEmail.receipts = receipts;
  const group = $('send-email-receipts-group');
  if (!group) return;
  group.hidden = receipts.length === 0;
  // Opt-in: a receipt can carry personal or third-party information, so the
  // admin ticks it deliberately rather than sending it by default.
  $('send-email-receipts').checked = false;
  $('send-email-receipts-count').textContent = String(receipts.length);
  const list = $('send-email-receipts-list');
  list.textContent = '';
  for (const receipt of receipts) {
    list.appendChild(el('li', { text: receipt.name }));
  }
}

function resetReceiptOption() {
  sendEmail.receipts = [];
  const group = $('send-email-receipts-group');
  if (group) group.hidden = true;
  const list = $('send-email-receipts-list');
  if (list) list.textContent = '';
  const count = $('send-email-receipts-count');
  if (count) count.textContent = '0';
}

async function resolveCustomer(customerId) {
  const known = state.customers.find((c) => c.id === customerId);
  if (known) return known;
  try {
    return await api.get(`/customers/${seg(customerId)}`);
  } catch {
    return null; // the dialog still opens: the extra-address field works
  }
}

/// Open the recipient dialog for `inv`. `opener` is the control focus returns
/// to on close; the register passes its row button, the panel passes `#ip-send`.
export async function openSendEmailDialog(inv, opener = null) {
  const dlg = $('send-email-dialog');
  if (!dlg || !inv) return;
  const seq = ++sendEmailSeq;
  sendEmail.invoice = inv;
  sendEmail.opener = opener || (document.activeElement !== document.body ? document.activeElement : null);
  clearFormError($('send-email-error'));
  $('send-email-result').hidden = true;
  $('send-email-result').textContent = '';
  $('send-email-notice').hidden = true;
  $('send-email-extra').value = '';
  $('send-email-settings').dataset.route = EMAIL_SETTINGS_ROUTE;
  $('send-email-invoice').textContent = `${inv.number || 'Draft'} — ${customerName(inv.customer_id)}`;
  resetReceiptOption();
  const [customer, receipts] = await Promise.all([
    resolveCustomer(inv.customer_id),
    invoiceReceiptCandidates(inv),
  ]);
  if (seq !== sendEmailSeq || sendEmail.invoice !== inv) return;
  const candidates = emailCandidates(customer);
  sendEmail.defaultRecipient = (candidates.find((c) => c.checked) || {}).email || '';
  renderSendEmailCandidates(candidates);
  renderReceiptOption(receipts);
  if (!(dlg.open === true || dlg.hasAttribute('open'))) {
    if (typeof dlg.showModal === 'function') dlg.showModal();
    else dlg.setAttribute('open', '');
  }
  // Focus moves into the dialog: the first checkbox, or Send when the customer
  // has no address on file.
  const first = $('send-email-recipients').querySelector('input[type="checkbox"]');
  (first || $('send-email-send') || $('send-email-close')).focus();
  refreshSendEmailNotice(seq, inv);
}

async function refreshSendEmailNotice(seq, inv) {
  let settings = null;
  try {
    settings = await api.get('/admin/email');
  } catch (err) {
    // Advice only for the fail-closed vault answer (503); any other failure
    // leaves Send usable, where the send itself reports the problem.
    if (err?.status !== 503) return;
    settings = { configured: false };
  }
  if (seq !== sendEmailSeq || sendEmail.invoice !== inv) return; // superseded or closed mid-probe
  const configured = !settings || settings.configured !== false;
  sendEmail.configured = configured;
  $('send-email-notice').hidden = configured;
  $('send-email-send').disabled = !configured;
  if (configured) $('send-email-send').removeAttribute('aria-disabled');
  else $('send-email-send').setAttribute('aria-disabled', 'true');
}

export function closeSendEmailDialog() {
  const dlg = $('send-email-dialog');
  if (!dlg) return;
  sendEmailSeq += 1; // invalidate any open still waiting on its customer/receipts
  const opener = sendEmail.opener;
  sendEmail.invoice = null;
  sendEmail.opener = null;
  resetReceiptOption();
  $('send-email-send').disabled = false;
  $('send-email-send').removeAttribute('aria-disabled');
  $('send-email-error').hidden = true;
  $('send-email-error').textContent = '';
  if (dlg.open === true || dlg.hasAttribute('open')) {
    if (typeof dlg.close === 'function') dlg.close();
    else dlg.removeAttribute('open');
  }
  if (opener && opener.isConnected && typeof opener.focus === 'function') opener.focus();
}

/// `Open Settings` from the SMTP notice. One route constant decides the target.
export function openEmailSettings() {
  closeSendEmailDialog();
  const route = normaliseRoute(EMAIL_SETTINGS_ROUTE) || EMAIL_SETTINGS_ROUTE;
  if (!applyRoute(route)) announce('Settings are not available for this account.');
}

/// Send to the checked addresses plus the typed extras. A single, untouched
/// default selection omits the body entirely, which keeps the historical
/// server-side billing-address default (and is byte-for-byte the old request).
export async function confirmSendEmail() {
  const inv = sendEmail.invoice;
  if (!inv) return;
  clearFormError($('send-email-error'));
  const extra = parseExtraEmails($('send-email-extra').value);
  if (extra.error) {
    showFormError($('send-email-error'), new Error(extra.error));
    return;
  }
  const checked = [...$('send-email-recipients').querySelectorAll('input[type="checkbox"]:checked')]
    .map((box) => box.value);
  const recipients = uniqueRecipients([...checked, ...extra.emails]);
  if (!recipients.length) {
    showFormError($('send-email-error'), new Error('Choose at least one recipient.'));
    return;
  }
  if (recipients.length > 10) {
    showFormError($('send-email-error'), new Error('At most 10 recipients can be emailed at once.'));
    return;
  }
  const includeReceipts = sendEmail.receipts.length > 0 && $('send-email-receipts').checked;
  const onlyDefault = recipients.length === 1
    && extra.emails.length === 0
    && !includeReceipts
    && sendEmail.defaultRecipient !== ''
    && recipients[0].toLowerCase() === sendEmail.defaultRecipient.toLowerCase();
  let res;
  try {
    res = await singleFlight($('send-email-send'), () => api.post(
      `/invoices/${seg(inv.id)}/email`,
      onlyDefault ? undefined : { recipients, include_receipts: includeReceipts },
    ));
  } catch (err) {
    // 409 draft, 422 validation/no billing email and 502 transport failures all
    // render inline in the dialog's existing error shape; nothing is closed.
    showFormError($('send-email-error'), err);
    return;
  }
  if (!res) return; // a second click while the first request was in flight
  const delivered = Array.isArray(res.recipients) && res.recipients.length
    ? res.recipients.join(', ')
    : res.sent_to;
  const attached = res.receipt_count > 0
    ? `PDF and ${res.receipt_count} expense receipt${res.receipt_count === 1 ? '' : 's'} attached`
    : 'PDF attached';
  const message = emailOutcome(res, `Invoice emailed to ${delivered} (${attached}).`);
  $('send-email-result').textContent = message;
  $('send-email-result').hidden = false;
  announce(message);
  if (res.transport !== 'smtp') {
    // The race the transport contract allows: the probe said configured but
    // this send was a logged no-op. Keep the settings link in reach.
    $('send-email-notice').hidden = false;
    $('send-email-send').disabled = true;
  } else if (sendEmail.invoice?.id === inv.id) {
    closeSendEmailDialog();
  }
  // #349: the delivery updates the panel's history and watermark; re-render
  // behind the dialog instead of closing it under the admin.
  refreshInvoices().catch(() => { });
}

/// The register's Email row action: choose recipients before sending.
export function emailInvoice(inv, opener = null) {
  return openSendEmailDialog(inv, opener);
}

// The accountant's address lives in Settings → Company (`OrgProfile`), so the
// copy dialog is pre-filled instead of retyped. A member cannot read the org
// profile: the answer is empty and the dialog still asks for an address.
async function accountantEmail() {
  try {
    const profile = await api.get('/admin/org');
    return String(profile.accountant_email || '').trim();
  } catch {
    return '';
  }
}

// Sends a PDF copy of the invoice to the accountant — or any address the admin
// edits in the field (#112). Recipient via the inline dialog (#102), pre-filled
// from Settings → Company; the server validates and refuses drafts/invalid
// shapes before sending anything. Accepts the invoice object (or a bare id for
// older callers).
export async function emailInvoiceCopy(inv) {
  const invoice = typeof inv === 'string' ? { id: inv } : (inv || {});
  const to = ((await askPrompt(
    `Send a PDF copy of ${invoice.number || 'this invoice'} to:`,
    await accountantEmail(),
    { title: 'Email a copy', okLabel: 'Send copy', cancelLabel: 'Cancel' },
  )) || '').trim();
  if (!to) {
    announce('Email copy cancelled.');
    return;
  }
  try {
    const res = await api.post(`/invoices/${seg(invoice.id)}/email-copy`, { to });
    announce(emailOutcome(res, `PDF copy sent to ${res.sent_to}.`));
  } catch (err) {
    announce(`Email copy failed: ${err.message}`);
  }
}

// A settled invoice is the moment the accountant needs the document: offer the
// same pre-filled copy dialog. With no address on file there is nothing to
// offer, so the live region points at Settings instead of opening a dialog.
export async function offerAccountantCopy(inv) {
  if (!inv || inv.status !== 'paid') return;
  const to = await accountantEmail();
  if (!to) {
    // Keep the settlement wording: the payment already announced it, and this
    // is the same event with advice attached, not a second status.
    announce('Invoice marked paid. Set the accountant email in Settings → Company to send the copy automatically.');
    return;
  }
  await emailInvoiceCopy(inv);
}

// Download the archived invoice PDF (#113). Fetch the binary as a blob (so
// the session cookie is sent and errors are surfaced), then hand it to a
// transient <a download>. Announcement goes through aria-live via announce().
export async function downloadInvoicePdf(id, number) {
  announce('Preparing PDF…');
  try {
    const blob = await api.getBlob(`/invoices/${seg(id)}/pdf`);
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${number}.pdf`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    // Some browsers cancel a download if the URL is revoked synchronously.
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    announce(`Invoice PDF downloaded (${blob.size} bytes).`);
  } catch (err) {
    announce(`Download failed: ${err.message}`);
  }
}

// -------------------------------------------------- invoice dashboard (#135) --
//
// The Trends chart (monthly Open-vs-Closed with year navigation) + Open/All
// lists with search, client/project/date filters, sortable columns and column
// visibility. Everything derives from the
// existing GET /invoices + ledger semantics (#114 balances) — no records
// are ever mutated by filtering/sorting; row selection still opens the
// #133 preview.

export const dash = {
  year: new Date().getUTCFullYear(),
  openOnly: true,
  q: '',
  customer: '',
  project: '',
  from: '',
  to: '',
  sortKey: 'period',
  sortDir: -1,
  currency: '',
  periodMode: 'all',
  periodAnchor: new Date().toISOString().slice(0, 10),
  dateBasis: 'period',
};

export function initInvoiceDropdowns(controls = [["inv-f-customer", "Customer"], ["inv-f-period", "Time"]]) {
  for (const [control, caption] of controls) {
    enhanceSelect(typeof control === "string" ? $(control) : control, caption);
  }
}

export function setInvoicePeriod(mode, shift = 0) {
  dash.periodMode = mode;
  dash.dateBasis = 'issue';
  const anchor = new Date(`${dash.periodAnchor}T12:00:00Z`);
  const span = mode === 'quarter' ? 3 : mode === 'year' ? 12 : 1;
  if (shift) anchor.setUTCMonth(anchor.getUTCMonth() + shift * span, 1);
  dash.periodAnchor = anchor.toISOString().slice(0, 10);
  const year = anchor.getUTCFullYear();
  const month = mode === 'year' ? 0 : mode === 'quarter' ? Math.floor(anchor.getUTCMonth() / 3) * 3 : anchor.getUTCMonth();
  if (mode === 'all') { dash.from = ''; dash.to = ''; }
  else if (mode !== 'custom') {
    dash.from = new Date(Date.UTC(year, month, 1)).toISOString().slice(0, 10);
    dash.to = new Date(Date.UTC(year, month + span, 0)).toISOString().slice(0, 10);
  }
  $('inv-f-from').value = dash.from;
  $('inv-f-to').value = dash.to;
  document.querySelectorAll('.inv-custom-period').forEach(node => { node.hidden = mode !== 'custom'; });
  document.querySelector('.invoice-period-nav').hidden = mode === 'all' || mode === 'custom';
  $('inv-period-label').textContent = mode === 'year' ? String(year)
    : mode === 'quarter' ? `Q${Math.floor(month / 3) + 1} ${year}`
      : new Intl.DateTimeFormat('en', { month: 'long', year: 'numeric', timeZone: 'UTC' }).format(anchor);
  for (const id of ['inv-f-period', 'inv-f-customer']) $(id).__filterSync?.();
}

// "Collectable right now": issued or partly paid — drives the Record-payment
// affordance, the balance column and which row actions appear. NOT the lock
// predicate: entry/expense locks are permanent for ANY non-draft invoice
// (settling no longer releases them — see weekLockIndex in timesheet.js and
// the InvoiceLock provider in src/lock.rs). NOT the Open register filter either
// — see isClosedInvoice below. #217 heritage: this one predicate replaced four
// ad-hoc copies that had drifted.
export function isOpenInvoice(inv) {
  return inv.status === 'issued' || inv.status === 'partly_paid';
}

// The ratified Open/Closed grouping (the owner's definition): an invoice is
// **Closed** once it is paid or written off and **Open** in every other state —
// draft, issued (sent) and partly paid. This is the single home of that rule,
// used by the register's Open filter and by refreshInvoiceSummary. It is
// deliberately NOT isOpenInvoice, which keeps the narrower "collectable now"
// meaning above: a draft is open for the register but is not collectable, so it
// never offers "Record payment". The Trends chart (#623) does not use it: the
// chart reads the raw status, because `paid` and `written_off` are separate
// segments and only `paid` is charted.
export function isClosedInvoice(inv) {
  return inv.status === 'paid' || inv.status === 'written_off';
}

// #349: the register's Status chip presents the ratified lifecycle vocabulary.
// The owner names the state of a delivered invoice **Sent**, while the persisted
// status (and the API enum) stays `issued`; `partly_paid` keeps its own wording.
// This is a presentation map only -- nothing here is persisted or sent to the
// API -- and an unknown status still degrades to a readable word rather than an
// empty chip.
const STATUS_LABELS = {
  draft: 'Draft',
  issued: 'Sent',
  partly_paid: 'Partly paid',
  paid: 'Paid',
  written_off: 'Written off',
};

/** The Status chip's label for a persisted invoice status (#349). */
export function statusLabel(status) {
  const key = String(status);
  return STATUS_LABELS[key] ?? key.replace(/_/g, ' ').replace(/^./, (c) => c.toUpperCase());
}

export function invBalance(inv) {
  // An imported invoice's reviewed opening settlement is part of what has been
  // paid even though it has no payment-ledger entry (the server's
  // `paid_minor()` counts it the same way).
  const paid = (inv.payments || []).reduce((a, p) => a + p.amount_minor, 0)
    + (inv.imported?.opening_paid_minor || 0);
  if (inv.status === 'paid' || inv.status === 'written_off') return 0;
  return Math.max(inv.total_minor - paid, 0);
}

export function dashFilter(invoices) {
  let rows = invoices;
  // The Open view means "not closed": draft | issued | partly_paid. A freshly
  // saved draft is therefore listed under the default filter.
  if (dash.openOnly) rows = rows.filter((inv) => !isClosedInvoice(inv));
  const q = dash.q.trim().toLowerCase();
  if (q) {
    rows = rows.filter(
      (i) =>
        i.number.toLowerCase().includes(q) ||
        customerName(i.customer_id).toLowerCase().includes(q) ||
        (i.lines || []).some((l) => (l.note || '').toLowerCase().includes(q)),
    );
  }
  if (dash.customer) rows = rows.filter((i) => i.customer_id === dash.customer);
  if (dash.project) rows = rows.filter((i) => (i.lines || []).some((l) => l.project_code === dash.project));
  const invoiceDate = invoice => invoice.document?.invoice_date || invoice.invoice_date || (invoice.issued_at || invoice.created_at || invoice.period_to || '').slice(0, 10);
  if (dash.from) rows = rows.filter((i) => (dash.dateBasis === 'issue' ? invoiceDate(i) : i.period_to) >= dash.from);
  if (dash.to) rows = rows.filter((i) => (dash.dateBasis === 'issue' ? invoiceDate(i) : i.period_from) <= dash.to);
  const key = {
    number: (i) => i.number,
    customer: (i) => customerName(i.customer_id),
    period: (i) => i.period_to,
    total: (i) => i.total_minor,
    balance: (i) => invBalance(i),
    status: (i) => i.status,
  }[dash.sortKey] || ((i) => i.number);
  return [...rows].sort((a, b) => {
    const x = key(a), y = key(b);
    const cmp = typeof x === 'number' ? x - y : String(x).localeCompare(String(y));
    return cmp * dash.sortDir;
  });
}

// -------------------------------------------------------- trends chart (#F) --
//
// The chart is presentation only: four status series derived from the invoice
// list the register already holds, in minor units, and nothing here is ever
// written back. Three things #F fixes in the view:
//
//   * the month axis is a *name*, not a letter — three-letter codes that
//     collapse to one letter at narrow widths. The variant is chosen in CSS
//     (no re-render on resize) and the short one is `aria-hidden`, so no screen
//     reader is ever read the same month twice;
//   * hovering a segment answers the question the chart raises: which month,
//     which status, how much (#623);
//   * quantities in other currencies are no longer silently dropped. With a
//     `base_currency` configured (appconfig, #D) every currency is combined in
//     that unit and the rate used is printed under the chart; without one the
//     historical single-currency view stands, and it now *says* so.
//
// #623 replaces the two-bar Open/Closed pair with one stacked column per month:
// draft, sent, late and paid. Each segment is the full `total_minor` of the
// invoices in that state — one bucket per invoice, never a partial balance —
// bucketed by the invoice's period end. Written-off money is forgiven, not a
// trend, so a written-off invoice belongs to none of the four and the note
// under the chart states that. `/invoices`, the register and the summary are
// untouched: everything here is derived from the already-fetched list.

// The three-letter axis table is the app's one month table (#189,
// `timesheet.js`), imported rather than copied; only the long names are new
// here, because the hover sentence says "March 2026", not "Mar 2026".
const MONTH_FULL = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];

// Top-to-bottom order of the stacked column (and the order in every name):
// draft at the top, paid at the base.
const SERIES_KEYS = ['draft', 'sent', 'late', 'paid'];
const SERIES_LABEL = { draft: 'Draft', sent: 'Sent', late: 'Late', paid: 'Paid' };

const emptySeries = () => ({
  draft: Array(12).fill(0),
  sent: Array(12).fill(0),
  late: Array(12).fill(0),
  paid: Array(12).fill(0),
});

/// Which stacked segment an invoice belongs to (#623), or `null` when the chart
/// leaves it out. The register's own predicate (`isOpenInvoice`) is narrower —
/// "collectable now" — so it is not reused here: a draft is charted, it just
/// never offers Record payment.
///
///   * `draft` — not issued yet;
///   * `paid` — settled;
///   * `issued` / `partly_paid` — `late` once the due date is before today,
///     otherwise `sent`. A document without a due date cannot be late, so it
///     stays `sent`. `today` is the **UTC** date (`toISOString`), the exact
///     comparison the detail panel makes when it prints "(overdue)"; the
///     `due_date` field is date-only, so both sides sort as strings.
///   * `written_off` — excluded: the money was forgiven, so it belongs to none.
function statusSeriesKey(inv, today) {
  switch (inv.status) {
    case 'draft': return 'draft';
    case 'paid': return 'paid';
    case 'issued':
    case 'partly_paid':
      return inv.due_date && inv.due_date < today ? 'late' : 'sent';
    default: return null; // written_off, or a status this build does not know
  }
}

/// The status month series for the selected year, **grouped by source
/// currency** (#F). Grouping first is what keeps the money honest once a
/// conversion is applied: sums are converted, never the individual invoices, so
/// rounding cannot accumulate across them (#11).
///
/// Every charted invoice contributes its whole `total_minor` to exactly one
/// bucket, in the month of its `period_to` — no balance arithmetic, no payment
/// ledger: the four segments of a month always add up to the totals of the
/// invoices that month. Invoices outside the selected year and written-off
/// invoices contribute nothing.
export function chartSeriesByCurrency(invoices) {
  const byCur = new Map();
  // The chart compares due dates against the UTC date (`toISOString`), the same
  // clock the detail panel's "(overdue)" uses — never the browser-local date, so
  // one invoice cannot be late on one screen and sent on another.
  const today = new Date().toISOString().slice(0, 10);
  const monthIndex = (value) => {
    const month = Number(String(value).slice(5, 7)) - 1;
    return month >= 0 && month < 12 ? month : null;
  };
  const bucket = (cur) => {
    if (!byCur.has(cur)) byCur.set(cur, emptySeries());
    return byCur.get(cur);
  };
  for (const i of invoices) {
    const month = monthIndex(i.period_to);
    if (month === null || String(i.period_to).slice(0, 4) !== String(dash.year)) continue;
    const key = statusSeriesKey(i, today);
    if (!key) continue;
    bucket(i.currency || '')[key][month] += i.total_minor;
  }
  return byCur;
}

/// The base currency, read once per boot from the same `GET /admin/config` the
/// settings card reads (#D). A 403 (member), an absent entry and an explicit
/// `null` all mean the same thing — **no base currency** — so no conversion and
/// never an invented rate. Cached: the chart re-renders on every filter change.
let baseCurrencyCache; // undefined = not looked up yet
export async function baseCurrency() {
  if (baseCurrencyCache !== undefined) return baseCurrencyCache;
  try {
    const data = await api.get('/admin/config');
    const row = (data.config || []).find((c) => c.key === 'base_currency');
    baseCurrencyCache = currencyCode(row ? row.value : '');
  } catch {
    baseCurrencyCache = '';
  }
  return baseCurrencyCache;
}

/// `0.921400` → `0.9214`. The published rate is a decimal string and stays one:
/// only trailing zeros are trimmed for display, no float arithmetic.
function trimRate(rate) {
  const text = String(rate);
  return text.includes('.') ? text.replace(/0+$/, '').replace(/\.$/, '') : text;
}

/// `1 USD = 0.9214 EUR (2026-10-15)` — the rates every converted number on
/// screen was produced with, plus the reference date when the table carries one.
function rateCaption(quotes, base) {
  const parts = quotes.map((q) => `1 ${q.from} = ${trimRate(q.rate)} ${base}`);
  const dates = [...new Set(quotes.map((q) => q.date).filter(Boolean))].sort();
  return dates.length ? `${parts.join(' \u00b7 ')} (${dates.join(', ')})` : parts.join(' \u00b7 ');
}

/// The one line under the chart. #623 makes it state the unit and the bucketing
/// basis and to name the exclusion; an `extra` sentence (the applied rates, or
/// why currencies were left alone) comes first when there is one.
function chartBasis(unit, extra = '') {
  const basis = `By invoice period end in ${unit}. Written-off invoices are excluded.`;
  if (!extra) return basis;
  const lead = /[.?!]$/.test(extra) ? extra : `${extra}.`;
  return `${lead} ${basis}`;
}

/// Draws twelve stacked status columns (#623) and the single line of context
/// under them. Each column is rounded to pixels **once**, against the shared
/// maximum month total; the four segment heights are then the rounded
/// cumulative boundaries, so they always add up to that column height. A
/// positive column never vanishes completely — its largest segment keeps at
/// least 1px — while an absent amount stays 0px instead of inflating the stack.
function drawChart({ series, unit, subtitle, note }) {
  $('inv-year-label').textContent = String(dash.year);
  $('inv-chart-title').textContent = subtitle;
  const monthTotal = (m) => SERIES_KEYS.reduce((sum, key) => sum + series[key][m], 0);
  const max = Math.max(1, ...Array.from({ length: 12 }, (_, m) => monthTotal(m)));
  const chart = $('inv-chart');
  chart.textContent = '';
  const labels = [];
  for (let m = 0; m < 12; m += 1) {
    const total = monthTotal(m);
    const column = total > 0 ? Math.max(1, Math.round((total / max) * 54)) : 0;
    // Cumulative rounding: segment = boundary minus what the segments above
    // already took, so the sum is exactly `column` (no per-segment 1px floor
    // could make four slivers taller than one larger bar).
    const heights = {};
    let allocated = 0;
    let cumulative = 0;
    for (const key of SERIES_KEYS) {
      cumulative += series[key][m];
      const boundary = total > 0 ? Math.round((cumulative / total) * column) : 0;
      heights[key] = boundary - allocated;
      allocated = boundary;
    }
    // At a 1px column only one segment can show; it must be the largest one.
    const largest = SERIES_KEYS.reduce(
      (best, key) => (series[key][m] > series[best][m] ? key : best),
      SERIES_KEYS[0],
    );
    if (column > 0 && heights[largest] === 0) {
      const donor = SERIES_KEYS.find((key) => heights[key] > 0);
      if (donor) heights[donor] -= 1;
      heights[largest] = 1;
    }
    const segments = [];
    const parts = [];
    for (const key of SERIES_KEYS) {
      const amount = series[key][m];
      // One title per segment: hovering answers for that status in that month.
      segments.push(el('span', {
        cls: `inv-bar ${key}`,
        style: `height:${heights[key]}px`,
        attrs: { title: `${MONTH_FULL[m]} ${dash.year} \u2014 ${SERIES_LABEL[key]} ${unit} ${formatMoney(amount)}` },
      }));
      parts.push(`${key} ${formatMoney(amount)}`);
    }
    const col = el('div', { cls: 'inv-col-chart' }, [
      el('div', { cls: 'inv-bars' }, segments),
      // Full code by default, single letter on a narrow screen: two variants of
      // one label, toggled by a media query so the width is a CSS decision and
      // the short one is never announced (aria-hidden).
      el('span', { cls: 'inv-clabel' }, [
        el('span', { cls: 'inv-clabel-full', text: MONTH_NAMES[m] }),
        el('span', { cls: 'inv-clabel-short', attrs: { 'aria-hidden': 'true' }, text: MONTH_NAMES[m][0] }),
      ]),
    ]);
    chart.appendChild(col);
    // The month total comes first: it is what the column's height encodes, and
    // the four segments are then read as its composition (#623 review).
    labels.push(`${MONTH_NAMES[m]}: total ${formatMoney(total)}, ${parts.join(', ')}`);
  }
  // #191: children of a role="img" node are presentational to AT, so the
  // per-month summary must ride the accessible NAME, not the subtree.
  chart.setAttribute('aria-label', `Monthly invoice status amounts in ${unit}, ${dash.year}. ${labels.join('; ')}`);
  $('inv-chart-note').textContent = note;
}

/// Every currency combined into `base` (#F). Sums were converted once, above;
/// the caption names the rate. A rate that cannot be quoted leaves the
/// unconverted view standing with a note — never a fabricated 1:1 and never a
/// silent partial sum.
async function drawConverted(byCur, codes, base, primary) {
  const unit = byCur.has(primary) ? primary : codes[0];
  const unconverted = (note) => drawChart({
    series: byCur.get(unit) || emptySeries(),
    unit,
    subtitle: `Invoice status (${unit}) \u2014 ${dash.year}`,
    note,
  });
  const quotes = [];
  for (const cur of codes) {
    if (cur === base) continue;
    try {
      quotes.push(await fetchRateQuote(cur, base));
    } catch {
      unconverted(chartBasis(unit, `Exchange rates unavailable \u2014 showing ${unit} unconverted.`));
      return;
    }
  }
  const totals = emptySeries();
  for (const [cur, series] of byCur) {
    // The base unit needs no rate at all: its own amounts are already there.
    const rate = cur === base ? null : quotes.find((q) => q.from === cur)?.rate;
    for (let m = 0; m < 12; m += 1) {
      for (const key of SERIES_KEYS) {
        const value = rate === null ? series[key][m] : convertMinor(series[key][m], rate);
        if (!Number.isFinite(value)) {
          unconverted(chartBasis(unit, `Exchange rates unavailable \u2014 showing ${unit} unconverted.`));
          return;
        }
        totals[key][m] += value;
      }
    }
  }
  drawChart({
    series: totals,
    unit: base,
    subtitle: `Invoice status (${base}) \u2014 ${dash.year}`,
    note: chartBasis(base, rateCaption(quotes, base)),
  });
}

export function dashRenderOverview(invoices) {
  // #349: the Total open / Paid in tiles are retired, so the overview renders
  // the chart only. The year label lives in the promoted Trends header
  // (web/index.html) and is still driven from here, so the year navigation
  // (inv-year-prev / inv-year-next, web/js/boot.js) keeps working.
  const byCur = chartSeriesByCurrency(invoices);
  const codes = [...byCur.keys()].filter(Boolean);
  const primary = dash.currency || invoices.find((i) => i.status !== 'draft')?.currency || 'EUR';
  const unit = byCur.has(primary) ? primary : (codes[0] || primary);
  // First paint: the historical single-currency view. A mixed set is not
  // silently trimmed — the note names what is on screen and why.
  drawChart({
    series: byCur.get(unit) || emptySeries(),
    unit,
    subtitle: `Invoice status (${unit}) \u2014 ${dash.year}`,
    note: chartBasis(unit, codes.length > 1
      ? `Showing ${unit} only \u2014 set a base currency in Settings to combine ${codes.join(', ')}.`
      : ''),
  });
  // Second paint (#F): with a base currency configured, re-draw in that unit.
  // The rates are read once per render — never once per bar — and a failure
  // leaves the first paint exactly as it is.
  baseCurrency()
    .then((base) => {
      if (!base || codes.length === 0) return null;
      if (codes.length === 1 && codes[0] === base) return null; // already the base unit
      return drawConverted(byCur, codes, base, primary);
    })
    .catch(() => { });
}

// ------------------------------------------- invoice detail panel (#349) --
//
// Selecting a register row opens the invoice detail view (#133): the invoice's
// *rendered document*, its activity history, and the delivery actions. #624
// moves it from an inline region into the dedicated `/invoices/{id}` sub-page:
// the register row is now a single "Preview" entry point, and the lifecycle
// actions (Issue / Record payment / Email / Email copy / Write off / Delete /
// Edit) render on the detail page next to the document they act on.
//
// The document is the live render from GET /invoices/{id}/pdf/preview, fetched
// with the app's own credentialed request and framed from a client-side blob:
// URL. Framing the API path directly is refused by the browser -- the global
// X-Frame-Options: DENY is deliberate and stays -- while a blob URL is
// same-origin by construction, which is exactly what `frame-src 'self' blob:`
// already permits. Nothing the server returns is ever inserted as markup: the
// document is a binary body, and every string of the history enters the DOM
// through textContent / the el() builder.

/// The invoice lifecycle actions the detail page carries, relocated from the old
/// register row (#624). Download PDF and Record payment already live on the
/// detail page (`#ip-download`, `#ip-record-payment`), so they are not repeated
/// here; only the actions without a canonical control are rendered: Edit (or a
/// correction revision), Issue, Email, Email copy, Write off and Delete.
function detailActions(inv) {
  const balance = invBalance(inv);
  const open = isOpenInvoice(inv);
  const superseded = Boolean(inv.superseded_by);
  const edit = () => rowAction('', 'Edit',
    () => api.get(`/invoices/${seg(inv.id)}`).then(edOpen, (e) => announce(e.message)),
    'Edit, or create a correction revision of, this invoice', 'edit');
  const remove = () => rowAction('danger', 'Delete', () => removeInvoice(inv.id),
    'Delete this invoice, its archived PDF and any recorded payments', 'delete');
  const emailCopy = () => rowAction('', 'Email copy', () => emailInvoiceCopy(inv),
    'Send a PDF copy to the accountant (address from Settings)', 'copy');
  const writeOff = () => rowAction('danger', 'Write off', () => writeOffInvoice(inv, balance),
    'Forgive the remaining balance (final; excluded from outstanding)', 'ignored');
  if (superseded) {
    // History only: the active correction revision owns the live actions,
    // but every invoice can still be deleted outright.
    return [remove()];
  }
  if (inv.status === 'draft') {
    // A draft has no delivery yet: Issue is the forward (primary) action.
    return [
      rowAction('', 'Issue', () => issueInvoice(inv), 'Issue invoice', 'play', true),
      edit(),
      remove(),
    ];
  }
  if (open) {
    return [edit(), emailCopy(), writeOff(), remove()];
  }
  if (inv.status === 'paid') {
    return [edit(), emailCopy(), remove()];
  }
  // Written off: the corrected document can still be revised and resent.
  return [edit(), remove()];
}

/// Swap the two invoice sub-pages: the register list and the detail document.
/// Both live inside `#panel-invoices`; exactly one is shown at a time.
export function showInvoiceListPage() {
  $('invoice-detail-page').hidden = true;
  $('invoice-list-page').hidden = false;
}

function showInvoiceDetailPage() {
  $('invoice-list-page').hidden = true;
  $('invoice-detail-page').hidden = false;
}

/// Focus the detail page heading so keyboard/screen-reader users land on the
/// document the route just opened (never on the rail the click came from).
function focusInvoiceDetailHeading() {
  const heading = $('ip-title');
  if (heading && typeof heading.focus === 'function') heading.focus({ preventScroll: true });
}

export let invoicePreview = null; // { id, inv, opener }

/// The blob URL of the document currently framed, kept in one place so every
/// re-render and every close revokes exactly the URL it minted -- a
/// multi-hundred-kilobyte PDF must not stay alive in an object URL the panel
/// stopped showing (the rule the receipt preview follows, #332).
let previewPdfUrl = '';
let releasePdfDocument = null;

/// The history the panel last rendered, so a delivery action can tell an
/// idempotent repeat (no new entry) from a first transition without a second
/// request.
let previewTimeline = [];

function releasePreviewPdfUrl() {
  releasePdfDocument?.();
  releasePdfDocument = null;
  if (previewPdfUrl) URL.revokeObjectURL(previewPdfUrl);
  previewPdfUrl = '';
}

/// Bumped by every render of the document region. The panel can be closed and
/// the *same* invoice reopened while an earlier fetch is still in flight, so the
/// invoice id alone cannot tell two renders apart -- only the newest render may
/// frame a document, report a failure, or own a blob URL.
let previewRenderSeq = 0;
let timelineRenderSeq = 0;
let receiptsRenderSeq = 0;

/// True while `seq`'s render is still the one the panel wants: the newest render
/// *and* still the invoice on screen. Both halves are needed -- a close-and-
/// reopen of the same invoice leaves the id equal but the render superseded.
function previewRenderCurrent(seq, id) {
  return seq === previewRenderSeq && invoicePreview !== null && invoicePreview.id === id;
}

function timelineRenderCurrent(seq, id) {
  return seq === timelineRenderSeq && invoicePreview !== null && invoicePreview.id === id;
}

export function invoiceBalance(inv) {
  // #189: one balance semantic (the four copies had already drifted on the
  // `|| 0` default). invBalance owns the rule; this stays as the alias the
  // preview path uses.
  return invBalance(inv);
}

/// `on Oct 1, 2026 at 11:26 AM` -- the exact shape the history is read in.
/// The app has no shared timestamp formatter (calendar.js formats a calendar
/// event's time with `toLocaleTimeString` and nothing else), so the parts are
/// named explicitly with `Intl.DateTimeFormat` in en-US: a fixed, unambiguous
/// 12-hour form with the US month abbreviation, never the host locale's. The
/// machine-readable RFC 3339 value rides the `<time datetime>` attribute, so
/// nothing is lost to the display format.
export function formatTimelineStamp(at) {
  const d = new Date(at);
  if (Number.isNaN(d.getTime())) return String(at);
  const date = new Intl.DateTimeFormat('en-US', { month: 'short', day: 'numeric', year: 'numeric' }).format(d);
  const time = new Intl.DateTimeFormat('en-US', { hour: 'numeric', minute: '2-digit', hour12: true }).format(d);
  return `on ${date} at ${time}`;
}

/// A PDF preview must actually be a PDF: a proxy error page or a JSON body
/// returned under a 200 would otherwise paint a blank frame with no
/// explanation. The file signature is the first five bytes, `%PDF-`.
function isPdfBody(blob, bytes) {
  if (blob && typeof blob.type === 'string' && blob.type && blob.type !== 'application/pdf') return false;
  const sig = [0x25, 0x50, 0x44, 0x46, 0x2d]; // "%PDF-"
  if (bytes.length < sig.length) return false;
  return sig.every((b, i) => bytes[i] === b);
}

/// Fetch the live render and frame it. A failure surfaces as a sentence in
/// `#ip-pdf-state` -- never a blank frame, and never the response as markup.
async function renderPreviewPdf(inv) {
  const host = $('ip-pdf');
  const pdfState = $('ip-pdf-state');
  const previewActions = $('ip-preview-actions');
  const seq = ++previewRenderSeq;
  host.textContent = '';
  previewActions.textContent = '';
  releasePreviewPdfUrl();
  pdfState.hidden = false;
  pdfState.textContent = 'Loading invoice PDF…';
  const id = inv.id;
  const retry = el('button', { type: 'button', cls: 'p-button', text: 'Retry preview', data: { icon: 'history' }, on: { click: () => renderPreviewPdf(inv) } });
  previewActions.appendChild(retry);
  try {
    const blob = await pdfDeadline(api.getBlob(`/invoices/${seg(id)}/pdf/preview`), 15000, 'The PDF request timed out. Retry preview.');
    if (!previewRenderCurrent(seq, id)) return; // superseded by a newer selection
    const bytes = new Uint8Array(await pdfDeadline(blob.arrayBuffer()));
    if (!isPdfBody(blob, bytes)) {
      pdfState.textContent = `Preview unavailable — the server did not return a PDF (${blob.type || 'no content type'}).`;
      pdfState.hidden = false;
      return;
    }
    // Re-wrapped with an explicit PDF type so the browser's own viewer renders
    // it inline even when the response carried a generic content type.
    const url = URL.createObjectURL(new Blob([bytes], { type: 'application/pdf' }));
    // The `arrayBuffer()` await above is a real suspension point, so a newer
    // render (or a close and reopen of the same invoice) can have started since
    // the guard. The URL just minted is ours alone and was never installed, so
    // revoke it here rather than overwrite: a superseded render must revoke
    // exactly the URL it minted, never the newer render's -- overwriting that
    // one is what used to pin a few hundred KB until the next render or close.
    if (!previewRenderCurrent(seq, id)) {
      URL.revokeObjectURL(url);
      return;
    }
    previewPdfUrl = url;
    const fallback = el('a', { cls: 'p-button', text: 'Open PDF', attrs: { href: url, target: '_blank', rel: 'noopener', id: 'ip-open-pdf' } });
    fallback.prepend(el('i', { cls: 'p-icon--show', attrs: { 'aria-hidden': 'true' } }));
    const viewer = el('div', { cls: 'pdf-viewer', attrs: { id: 'ip-frame', role: 'region', 'aria-label': `Invoice ${inv.number} PDF preview`, title: `Invoice ${inv.number} PDF preview` } });
    previewActions.insertBefore(fallback, retry);
    host.replaceChildren(viewer);
    const dispose = await renderPdfDocument(viewer, bytes, () => previewRenderCurrent(seq, id));
    if (!previewRenderCurrent(seq, id)) { dispose(); return; }
    releasePdfDocument = dispose;
    pdfState.hidden = true;
    pdfState.textContent = '';
  } catch (err) {
    if (!previewRenderCurrent(seq, id)) return;
    pdfState.textContent = `Preview unavailable — ${err.message}`;
    pdfState.hidden = false;
  }
}

/// One history entry: the description, the actor's display name and the human
/// timestamp, plus `View message` on a delivery. Every value is plain text.
function timelineEntry(ev) {
  const item = el('li', { cls: 'ip-tl-item' }, [
    el('p', { cls: 'ip-tl-desc', text: ev.description || '' }),
    el('p', { cls: 'ip-tl-actor', text: ev.actor_name || '' }),
    el('p', { cls: 'ip-tl-when' }, [
      el('time', { attrs: { datetime: String(ev.at) }, text: formatTimelineStamp(ev.at) }),
    ]),
  ]);
  if (ev.kind === 'email_sent' && ev.meta) {
    item.appendChild(el('button', {
      cls: 'link',
      type: 'button',
      text: 'View message',
      attrs: { 'aria-label': `View the delivery record for ${formatTimelineStamp(ev.at)}` },
      on: { click: () => showDeliveryRecord(ev) },
    }));
  }
  return item;
}

/// Render `GET /invoices/{id}/timeline` (newest-first) into the ordered list.
/// An empty history says so; a 404/403/network failure reports itself honestly
/// rather than leaving a fabricated entry behind.
async function renderTimeline(inv) {
  const list = $('ip-timeline');
  const timelineState = $('ip-timeline-state');
  const seq = ++timelineRenderSeq;
  list.textContent = '';
  timelineState.hidden = true;
  timelineState.textContent = '';
  const id = inv.id;
  try {
    const data = await api.get(`/invoices/${seg(id)}/timeline`);
    if (!timelineRenderCurrent(seq, id)) return;
    const events = data.events || [];
    // Import provenance is history, not a status: surface it as the oldest
    // timeline entry (the import may predate any recorded event on the
    // document, and old imports have no stored timeline event).
    if (inv.imported) {
      events.push({
        kind: 'created',
        description: `Imported from Harvest as ${inv.imported.original_number}; the original PDF is archived.`,
        actor_name: 'Harvest import',
        at: inv.created_at,
        meta: { source: 'harvest', original_number: inv.imported.original_number, pdf_sha256: inv.imported.pdf_sha256 },
      });
    }
    previewTimeline = events;
    if (events.length === 0) {
      timelineState.textContent = 'No history yet.';
      timelineState.hidden = false;
      return;
    }
    for (const ev of events) list.appendChild(timelineEntry(ev));
  } catch (err) {
    if (!timelineRenderCurrent(seq, id)) return;
    previewTimeline = [];
    timelineState.textContent = `History unavailable — ${err.message}`;
    timelineState.hidden = false;
  }
}

function receiptsRenderCurrent(seq, id) {
  return seq === receiptsRenderSeq && invoicePreview !== null && invoicePreview.id === id;
}

/// Render the invoice's expense receipts (names only, from
/// GET /invoices/{id}/receipts) into the detail page. An empty list hides the
/// section; a failure hides it too rather than fabricating a name.
async function renderReceipts(inv) {
  const section = $('ip-receipts');
  const list = $('ip-receipts-list');
  const seq = ++receiptsRenderSeq;
  list.textContent = '';
  section.hidden = true;
  const id = inv.id;
  try {
    const data = await api.get(`/invoices/${seg(id)}/receipts`);
    if (!receiptsRenderCurrent(seq, id)) return;
    const receipts = (data.receipts || []).filter((receipt) => receipt && receipt.name);
    if (receipts.length === 0) return;
    for (const receipt of receipts) list.appendChild(el('li', { text: receipt.name }));
    section.hidden = false;
  } catch {
    // A 403/404 (or network failure) hides the section; it never blocks the page.
  }
}

/// `View message`: what was *retained* about an email send -- the recipient, the
/// subject, the From identity and the transport it went through. The message
/// body was deliberately never persisted, so the popup presents itself as the
/// delivery record and says the body is not kept rather than pretending to show
/// a message. A transport other than `smtp` is named as a non-delivery.
export function showDeliveryRecord(ev) {
  const meta = (ev && ev.meta) || {};
  const fields = $('message-fields');
  fields.textContent = '';
  const row = (label, value) => {
    if (value === undefined || value === null || value === '') return;
    fields.appendChild(el('dt', { text: label }));
    fields.appendChild(el('dd', { text: String(value) }));
  };
  $('message-dialog-title').textContent = 'Email delivery record';
  row('To', meta.to);
  row('Subject', meta.subject);
  row('From', meta.from_email ? `${meta.from_name} <${meta.from_email}>` : meta.from_name);
  if (Array.isArray(meta.receipts) && meta.receipts.length) {
    row('Expense receipts', meta.receipts.join(', '));
  }
  const delivered = meta.transport === 'smtp';
  row('Transport', delivered ? 'smtp' : `${meta.transport || 'unknown'} — not delivered`);
  $('message-note').textContent = delivered
    ? 'The message body is not retained — this is the delivery record kept for the invoice.'
    : 'The message body is not retained, and no SMTP transport was configured: nothing left the building for this record.';
  const dlg = $('message-dialog');
  if (typeof dlg.showModal === 'function') dlg.showModal();
  else dlg.setAttribute('open', ''); // jsdom fallback (no modal support here)
  $('message-close').focus();
}

export function closeDeliveryRecord() {
  const dlg = $('message-dialog');
  if (typeof dlg.close === 'function') dlg.close();
  else dlg.removeAttribute('open');
}

export async function openInvoicePreview(inv, opener) {
  // A re-render of the panel the user already has open (after a payment, a
  // delivery, any refresh) must not re-announce the preview: the live region is
  // how every action reports itself, and a second "Previewing invoice …" would
  // overwrite the announcement of whatever just happened.
  const reopening = Boolean(invoicePreview && invoicePreview.id === inv.id && !$('invoice-preview').hidden);
  invoicePreview = { id: inv.id, inv, opener: opener || null };
  previewTimeline = [];
  const card = $('invoice-preview');
  card.hidden = false;
  // #624: the page heading names the invoice the route opened, so a screen
  // reader identifies the document at a glance.
  $('ip-title').textContent = `Invoice ${inv.number}`;
  // #349: the invoice's identity travels on the framed document's own
  // accessible name (the iframe title). #354 adds its frozen subject as a
  // plain-text subtitle and one sentence about when it was frozen; #624 adds
  // the status chip, badges and a small totals/balance readout. The region is
  // the rendered PDF plus that identity and the history.
  const draft = inv.status === 'draft';
  const superseded = Boolean(inv.superseded_by);
  // #624: the detail page carries the register's identity facts — the status
  // chip and the Superseded/Correction badges — and a small totals/balance
  // readout. All plain text through textContent, never markup.
  const statusHost = $('ip-status');
  statusHost.textContent = '';
  statusHost.appendChild(statusChip(statusLabel(inv.status), isOpenInvoice(inv)));
  if (inv.superseded_by) {
    statusHost.appendChild(el('span', {
      cls: 'inv-imported',
      attrs: { title: 'Superseded by a correction revision; this document stays as history' },
    }, [statusChip('Superseded')]));
  }
  if (inv.supersedes) {
    statusHost.appendChild(el('span', {
      cls: 'inv-imported',
      attrs: { title: 'Correction revision of the earlier document with the same number' },
    }, [statusChip('Correction')]));
  }
  const summary = $('ip-summary');
  summary.textContent = '';
  const summaryRow = (label, value) => {
    summary.appendChild(el('dt', { text: label }));
    summary.appendChild(el('dd', { text: value }));
  };
  summaryRow('Total', `${inv.currency} ${formatMoney(inv.total_minor)}`);
  summaryRow('Balance', isOpenInvoice(inv)
    ? `${inv.currency} ${formatMoney(invBalance(inv))}` : '\u2014');
  // A superseded original is history: only its PDF is offered here. The active
  // correction revision owns delivery and payment.
  $('ip-send').hidden = superseded || draft;
  $('ip-mark-sent').hidden = superseded || draft;
  // `subject` is snapshotted at issue, so an issued invoice shows exactly what
  // was billed while a draft (which has no frozen subject yet) says it still
  // follows the live settings. Both are plain text and never editable here —
  // the API owns the freeze.
  const subject = String(inv.subject || '').trim();
  const subjectLine = $('ip-subject');
  subjectLine.textContent = subject;
  subjectLine.hidden = !subject;
  const documentNote = $('ip-document-note');
  documentNote.hidden = false;
  documentNote.textContent = draft
    ? 'This draft follows the current invoice template and customer settings; its subject, terms and due date are frozen when you issue it.'
    : 'Subject, payment terms and due date are fixed at issue — later template or customer changes do not alter this invoice.';
  // #403: an imported invoice is a reviewed native record whose document is
  // the original archived PDF, not a regeneration. Say so next to the frame.
  if (inv.imported) {
    documentNote.textContent +=
      ` Imported from Harvest as ${inv.imported.original_number}; the original archived PDF is shown and downloaded unchanged.`;
  }
  if (superseded) {
    documentNote.textContent +=
      ' This document was superseded by a correction revision with the same number; use that revision to resend.';
  }
  // ---- Get paid: the collect-payment box on the invoice. No hosted
  // checkout exists by design, so this shows the customer's own payment
  // details, what has been settled and when, and offers manual
  // settlement. A draft gets no box: it is not collectable yet, and
  // nothing here gates it.
  const gp = $('ip-getpaid');
  gp.hidden = draft || superseded;
  const gpFacts = $('ip-getpaid-facts');
  const gpPay = $('ip-getpaid-pay');
  const gpRails = $('ip-getpaid-rails');
  const gpHist = $('ip-getpaid-history');
  gpFacts.textContent = '';
  gpPay.textContent = '';
  gpRails.textContent = '';
  gpHist.textContent = '';
  if (!draft) {
    const pair = (list) => (label, value) => {
      list.appendChild(el('dt', { text: label }));
      list.appendChild(el('dd', { text: value }));
    };
    const gf = pair(gpFacts);
    const gpr = pair(gpPay);
    const bal = invoiceBalance(inv);
    const settled = (inv.payments || []).reduce((a, p) => a + p.amount_minor, 0);
    gf('Outstanding', bal ? `${inv.currency} ${formatMoney(bal)}` : 'Settled');
    if (settled) gf('Recorded so far', `${inv.currency} ${formatMoney(settled)}`);
    if (inv.status === 'written_off') gf('Balance', 'Written off — no further collection');
    if (inv.due_date && bal) {
      const today = new Date().toISOString().slice(0, 10);
      gf('Due', `${inv.due_date}${inv.due_date < today ? ' (overdue)' : ''}`);
    }
    const cust = state.customers.find((x) => x.id === inv.customer_id);
    const pd = cust && cust.payment_details;
    const payRows = pd
      ? [
        ['Bank', pd.bank_name],
        ['Bank address', pd.bank_address],
        ['Account name', pd.account_name],
        ['Account number', pd.account_number],
        ['Account type', pd.account_type],
        ['Routing number', pd.routing_number],
        ['IBAN', pd.iban],
        ['BIC/SWIFT', pd.bic],
        ['Reference', pd.reference],
      ].filter((r) => r[1] && String(r[1]).trim())
      : [];
    const instr = pd && pd.instructions ? String(pd.instructions).trim() : '';
    // Structured rails (#354) are part of the same canonical payment block the
    // PDF and email render: each rail starts with its currency row, then its
    // account fields and instructions. The GUI used to show only the flat
    // block, so a customer configured through rails lost those details on the
    // invoice even though the document printed them (#438 follow-up).
    const railBlocks = (pd && Array.isArray(pd.rails) ? pd.rails : [])
      .filter((rail) => rail && String(rail.currency || '').trim())
      .map((rail) => ({
        rows: [
          ['Currency', rail.currency],
          ['Bank', rail.bank_name],
          ['Account name', rail.account_name],
          ['Account number', rail.account_number],
          ['Account type', rail.account_type],
          ['IBAN', rail.iban],
          ['BIC/SWIFT', rail.bic],
          ['Bank address', rail.bank_address],
          ['Routing number', rail.routing_number],
          ['SWIFT', rail.swift],
        ].filter((r) => r[1] && String(r[1]).trim()),
        instructions: rail.instructions ? String(rail.instructions).trim() : '',
      }));
    const hasPay = payRows.length > 0 || !!instr || railBlocks.length > 0;
    $('ip-getpaid-paytitle').hidden = !hasPay;
    $('ip-getpaid-none').hidden = hasPay;
    gpPay.hidden = payRows.length === 0;
    for (const [label, value] of payRows) gpr(label, String(value).trim());
    const gpInstr = $('ip-getpaid-instr');
    gpInstr.hidden = !instr;
    gpInstr.textContent = instr;
    for (const block of railBlocks) {
      const rail = el('div', { cls: 'ip-pay-rail' });
      const list = el('dl', { cls: 'ip-facts' });
      for (const [label, value] of block.rows) {
        list.append(el('dt', { text: label }), el('dd', { text: String(value).trim() }));
      }
      rail.appendChild(list);
      if (block.instructions) {
        rail.appendChild(el('p', { cls: 'ip-letter', text: block.instructions }));
      }
      gpRails.appendChild(rail);
    }
    for (const p of inv.payments || []) {
      gpHist.appendChild(
        el('p', {
          text: `${String(p.received_at).slice(0, 10)} — ${inv.currency} ${formatMoney(p.amount_minor)}`
            + (p.reference ? ` (${p.reference})` : '') + ` · ${p.method}`,
        }),
      );
    }
    const gpBtn = $('ip-record-payment');
    gpBtn.hidden = !(isOpenInvoice(inv) && bal > 0);
    gpBtn.onclick = () => recordPayment(inv, bal);
  }
  // The preview region frames the rendered PDF (this batch, #349): the
  // endpoint renders on demand, so a draft has a real render and the old
  // "no archived PDF for a draft" dead end is gone; #ip-pdf-state is the
  // loading/failure line only.
  $('ip-pdf-state').hidden = false;
  $('ip-pdf-state').textContent = 'Rendering preview…';
  // Download still means the *archived* document (#113), which a draft does not
  // have yet, so it stays hidden for a draft while the live render is framed.
  $('ip-download').hidden = inv.status === 'draft';
  // #624: the lifecycle actions relocated from the register row. Re-render
  // keeps focus on the same action (an action's own re-render replaces the
  // buttons under the cursor), so a keyboard user is not dropped to the top.
  const actionsHost = $('ip-row-actions');
  const focusedLabel = actionsHost.contains(document.activeElement)
    ? document.activeElement.textContent
    : null;
  actionsHost.textContent = '';
  for (const button of detailActions(inv)) actionsHost.appendChild(button);
  if (focusedLabel) {
    const target = [...actionsHost.querySelectorAll('button')]
      .find((b) => b.textContent === focusedLabel);
    if (target && typeof target.focus === 'function') target.focus();
    else focusInvoiceDetailHeading();
  }
  card.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
  if (!reopening) announce(`Previewing invoice ${inv.number}.`);
  await Promise.all([renderPreviewPdf(inv), renderTimeline(inv), renderReceipts(inv)]);
}

export function closeInvoicePreview() {
  if (!invoicePreview) return;
  const { opener } = invoicePreview;
  invoicePreview = null;
  previewTimeline = [];
  releasePreviewPdfUrl();
  $('ip-pdf').textContent = '';
  $('ip-preview-actions').textContent = '';
  $('ip-pdf-state').hidden = true;
  $('ip-pdf-state').textContent = '';
  $('ip-title').textContent = 'Invoice document';
  $('ip-subject').textContent = '';
  $('ip-subject').hidden = true;
  $('ip-status').textContent = '';
  $('ip-summary').textContent = '';
  $('ip-row-actions').textContent = '';
  $('ip-document-note').textContent = '';
  $('ip-document-note').hidden = true;
  $('ip-timeline').textContent = '';
  $('ip-timeline-state').hidden = true;
  $('ip-timeline-state').textContent = '';
  $('ip-receipts').hidden = true;
  $('ip-receipts-list').textContent = '';
  $('invoice-preview').hidden = true;
  if (opener && document.contains(opener)) opener.focus();
}

/// Open the dedicated invoice detail sub-page (`/invoices/{id}`): switch to the
/// Invoices section, push the URL (a push, so the browser Back button returns
/// to `/invoices`), then fetch and render the invoice document and move focus
/// to the page heading. `opener` is the register row focus returns to on Back.
/// Returns false when the Invoices section is unavailable or the load failed.
export async function openInvoiceDetail(id, opener = null) {
  const tab = $('tab-invoices');
  if (!tab || tab.hidden) {
    setActiveInvoiceDetail(null);
    return false;
  }
  switchTab('tab-invoices');
  setActiveInvoiceDetail(id);
  showInvoiceDetailPage();
  if (window.location.pathname !== `/invoices/${id}`) {
    history.pushState({ path: `/invoices/${id}` }, '', `/invoices/${id}`);
  }
  try {
    const inv = await api.get(`/invoices/${seg(id)}`);
    await openInvoicePreview(inv, opener);
    focusInvoiceDetailHeading();
    return true;
  } catch (err) {
    // Never leave an empty detail page: report the failure and return to the
    // register, where the rows (and the retry affordance) still are.
    announce(err.message);
    closeInvoiceDetail();
    return false;
  }
}

/// Close the detail page and return to the register (`/invoices`). Used by the
/// "Back to invoices" control and Escape; a delete or a settlement/write-off
/// that removes the invoice from the active list reaches the same place through
/// `refreshInvoices`.
export function closeInvoiceDetail() {
  const id = invoicePreview ? invoicePreview.id : null;
  closeInvoicePreview();
  showInvoiceListPage();
  setActiveInvoiceDetail(null);
  if (window.location.pathname !== '/invoices') {
    history.replaceState({ path: '/invoices' }, '', '/invoices');
  }
  // Return focus to the row that opened the detail. It may have been re-rendered
  // (a payment, a delivery) since it was clicked, so locate it by its stable
  // invoice id rather than the stale node; fall back to the section tab.
  const row = id
    ? document.querySelector(`#invoice-table tbody tr[data-invoice-id="${id}"]`)
    : null;
  if (row && typeof row.focus === 'function') row.focus({ preventScroll: true });
  else {
    const tab = $('tab-invoices');
    if (tab && typeof tab.focus === 'function') tab.focus({ preventScroll: true });
  }
}

// Open a specific invoice's detail from another view — the Timesheets lock
// links call this. Admin-tier like every invoice surface; the lock links only
// render for users whose lock index saw the invoice.
export async function focusInvoice(id) {
  try {
    await refreshInvoices();
    await openInvoiceDetail(id);
  } catch (err) {
    announce(err.message);
  }
}

/// `Send email` in the detail panel opens the recipient dialog; the POST (and
/// its honest transport reporting, #130) happens on the dialog's Send so the
/// admin sees who will receive the invoice first.
export function sendInvoiceEmail(inv, opener = null) {
  return openSendEmailDialog(inv, opener);
}

/// `Mark as sent`: POST /invoices/{id}/sent. A **409** (a draft) is reported as
/// the plain refusal it is, and the transition is **idempotent** -- when the
/// refreshed history gains no entry the repeat is announced as already sent,
/// never as a failure and never as a duplicate.
export async function markInvoiceSent(inv) {
  const tracked = Boolean(invoicePreview && invoicePreview.id === inv.id);
  const before = tracked ? previewTimeline.length : -1;
  let sentAt;
  try {
    const res = await api.post(`/invoices/${seg(inv.id)}/sent`);
    sentAt = res.sent_at;
  } catch (err) {
    announce(err.status === 409
      ? `Cannot mark as sent: ${err.message}.`
      : `Mark as sent failed: ${err.message}`);
    return;
  }
  await refreshInvoices();
  const after = tracked ? previewTimeline.length : -1;
  const stamp = formatTimelineStamp(sentAt);
  announce(tracked && after === before
    ? `Already marked as sent ${stamp} — no duplicate history entry.`
    : `Invoice marked as sent ${stamp}.`);
}


export async function removeInvoice(id) {
  if (!(await askConfirm(
    'Delete this invoice? Its archived PDF and any recorded payments are removed, and its entries/expenses become editable again.',
    'Delete invoice',
  ))) return;
  try {
    await api.del(`/invoices/${seg(id)}`);
    await refreshInvoices();
    announce('Invoice deleted.');
  } catch (err) {
    announce(err.message);
  }
}

// --------------------------------------------------- invoice editor (#143) --
//
// Manual Product/Service lines and draft editing. Money stays integer:
// decimal inputs are parsed to hundredths/minor units WITHOUT floats (string
// math), amounts and totals mirror the server's exact formulas. Tracked
// lines from an existing draft show read-only and round-trip verbatim —
// the #8 rate snapshots are untouchable, and saving a draft never issues,
// emails, locks or syncs.

export const ed = { id: null, tracked: [], currency: '' };

// '12.34' -> 1234 (hundredths) without ever touching a float.
export function parseHundredths(str) {
  const s = String(str).trim();
  if (!s) return 0;
  const neg = s.startsWith('-');
  const body = neg ? s.slice(1) : s;
  const [i, f = ''] = body.split('.');
  const ff = (f + '00').slice(0, 2);
  const n = Number(i || 0) * 100 + Number(ff);
  if (!Number.isFinite(n) || n < 0) return NaN;
  return neg ? -n : n;
}

export const edAmount = (qtyH, priceMinor) => Math.floor((qtyH * priceMinor + 50) / 100);
export const edPercent = (v, hundredths) => Math.floor((v * hundredths + 5000) / 10000);

export function edTotals(subtotal, taxH, discH) {
  const discount = edPercent(subtotal, discH);
  const net = subtotal - discount;
  const tax = edPercent(net, taxH);
  return { subtotal, discount, tax, total: net + tax };
}

export function edLineRow(line = null) {
  const desc = el('input', { attrs: { type: 'text', maxlength: 500, placeholder: 'Description', 'aria-label': 'Line description', value: line ? line.note : '' } });
  const itemSel = el('select', { data: { catalog: '1' }, attrs: { 'aria-label': 'Saved catalog item' } });
  let legacyKind = line?.item_kind || 'service';
  const qty = el('input', {
    cls: 'num',
    attrs: {
      type: 'number', min: '0.01', step: '0.01', inputmode: 'decimal', style: 'width:7ch', 'aria-label': 'Quantity',
      value: line && line.quantity_hundredths ? (line.quantity_hundredths / 100).toFixed(2) : '1.00'
    },
  });
  const price = el('input', {
    cls: 'num',
    attrs: {
      type: 'number', min: '0', step: '0.01', inputmode: 'decimal', style: 'width:9ch', 'aria-label': 'Unit price',
      // Imported/legacy fixed lines carry only an amount: show it as one unit
      // at that price so opening and saving the editor cannot zero the total.
      value: line && line.unit_price_minor != null
        ? (line.unit_price_minor / 100).toFixed(2)
        : (line?.amount_minor ? (line.amount_minor / 100).toFixed(2) : '0.00')
    },
  });
  const amount = el('td', { cls: 'num' });
  const project = el('select', { attrs: { 'aria-label': 'Linked project' } });
  const updateProjects = () => {
    const selected = project.value || line?.project_code || '';
    project.replaceChildren(el('option', { value: '', text: 'No linked project' }));
    // A new line offers active projects; an old line keeps the (possibly
    // retired) project it already points at — even after a temporary switch —
    // and labels it for clarity.
    for (const item of state.projectsByCustomer[$('ed-customer').value] || []) {
      if (!(item.active !== false || item.code === selected || item.code === line?.project_code)) continue;
      project.appendChild(el('option', {
        value: item.code,
        text: item.active !== false ? `${item.code} — ${item.name}` : `${item.code} — ${item.name} (inactive)`,
      }));
    }
    project.value = selected;
  };
  updateProjects();
  const row = el('tr', {}, [
    el('td', {}, [itemSel, desc, project]),
    el('td', {}, [qty]),
    el('td', {}, [price]),
    amount,
    el('td', { cls: 'actions-col' }, [
      el('button', { type: 'button', cls: 'link danger', text: 'Remove', on: { click: () => { row.remove(); edRecalc(); } } }),
      el('button', { type: 'button', cls: 'link', text: 'Up', on: { click: () => { if (row.previousElementSibling) row.before(row.previousElementSibling); edRecalc(); } } }),
      el('button', { type: 'button', cls: 'link', text: 'Down', on: { click: () => { if (row.nextElementSibling) row.after(row.nextElementSibling); edRecalc(); } } }),
    ]),
  ]);
  const read = () => {
    const q = parseHundredths(qty.value);
    const p = parseHundredths(price.value);
    return {
      description: desc.value.trim(),
      project_code: project.value || null,
      item_kind: legacyKind,
      quantity_hundredths: q,
      unit_price_minor: p,
      amount_minor: Number.isFinite(q) && Number.isFinite(p) ? edAmount(q, p) : NaN,
    };
  };
  row.__attachItemSelect = () => {
    const keep = itemSel.value;
    itemSel.textContent = '';
    itemSel.appendChild(el('option', { attrs: { value: '' }, text: 'Custom item' }));
    for (const it of catalogItems.filter((x) => x.active)) {
      itemSel.appendChild(
        el('option', { attrs: { value: it.id }, text: `${it.name} (${it.currency} ${formatMoney(it.default_price_minor)})` }),
      );
    }
    if (keep) itemSel.value = keep;
  };
  row.__updateProjects = updateProjects;
  row.__attachItemSelect();
  initInvoiceDropdowns([[itemSel, 'Catalog item'], [project, 'Linked project']]);
  itemSel.addEventListener('change', () => {
    const it = catalogItems.find((x) => x.id === itemSel.value);
    if (!it) return;
    // Prefill only — every field stays editable (#147).
    if (!desc.value.trim()) desc.value = it.description || it.name;
    legacyKind = it.kind || 'service';
    if (!Number(price.value)) price.value = (it.default_price_minor / 100).toFixed(2);
    edRecalc();
  });
  row.__read = read;
  row.__render = () => {
    const r = read();
    amount.textContent = Number.isFinite(r.amount_minor) ? formatMoney(r.amount_minor) : '—';
  };
  for (const inp of [desc, qty, price]) inp.addEventListener('input', edRecalc);
  return row;
}

export function edTrackedRow(line) {
  return el('tr', {}, [
    el('td', { text: line.note || (line.project_code || '') }),
    el('td', { cls: 'num', text: line.hours ? (line.hours / 100).toFixed(2) : '1.00' }),
    el('td', { cls: 'num', text: line.rate_minor != null ? formatMoney(line.rate_minor) : formatMoney(line.amount_minor) }),
    el('td', { cls: 'num', text: formatMoney(line.amount_minor) }),
    el('td', {}),
  ]);
}

export function edRecalc() {
  const tbody = $('ed-lines').querySelector('tbody');
  for (const row of tbody.querySelectorAll('tr')) row.__render?.();
  const manual = [...tbody.querySelectorAll('tr')].map((r) => r.__read?.()).filter(Boolean);
  const trackedSub = ed.tracked.reduce((a, l) => a + l.amount_minor, 0);
  const subtotal = trackedSub + manual.reduce((a, l) => a + (Number.isFinite(l.amount_minor) ? l.amount_minor : 0), 0);
  const t = edTotals(
    subtotal,
    parseHundredths($('ed-tax').value),
    parseHundredths($('ed-discount').value),
  );
  const cur = ed.currency || 'EUR';
  const dl = $('ed-totals');
  dl.textContent = '';
  for (const [label, v] of [['Subtotal', t.subtotal], ['Discount', -t.discount], ['VAT', t.tax], ['Total', t.total]]) {
    dl.appendChild(el('dt', { text: label }));
    dl.appendChild(el('dd', { cls: 'num', text: `${v < 0 ? '-' : ''}${formatMoney(Math.abs(v))} ${cur}` }));
  }
}

export function edOpen(draft) {
  ed.epoch = (ed.epoch || 0) + 1;
  // Repopulate around the invoice being edited: its customer may have been
  // retired since the draft was created, and an inactive customer is otherwise
  // absent from the new-invoice picker. A fresh invoice starts from an active
  // customer (or no selection) only.
  const current = $('ed-customer').value;
  const selectedCustomer = state.customers.find((c) => c.id === current);
  fillCustomerSelect(
    $('ed-customer'),
    draft ? draft.customer_id : (selectedCustomer && selectedCustomer.active !== false ? current : ''),
    true,
  );
  if (draft) $('ed-customer').value = draft.customer_id;
  ed.id = draft ? draft.id : null;
  ed.originalStatus = draft?.status || null;
  const statusSelect = $('ed-status');
  statusSelect.textContent = '';
  const statusOptions = !draft || draft.status === 'draft'
    ? [['draft', 'Draft']]
    : [['draft', 'Draft (return for correction)'], ['issued', 'Sent'], ['partly_paid', 'Partly paid'],
    ['paid', 'Paid'], ['written_off', 'Written off']];
  for (const [value, text] of statusOptions) {
    statusSelect.appendChild(el('option', { value, text }));
  }
  statusSelect.value = draft?.status || 'draft';
  statusSelect.disabled = !draft || draft.status === 'draft';
  statusSelect.title = draft?.status === 'draft' ? 'Issue the draft from the invoice view' : '';
  ed.tracked = draft ? (draft.lines || []).filter((l) => l.entry_id || l.expense_id) : [];
  ed.currency = draft ? draft.currency : (state.customers.find((c) => c.id === $('ed-customer').value)?.currency || 'EUR');
  $('ed-title').textContent = draft ? `Edit invoice ${draft.number}` : 'New invoice';
  $('ed-save').textContent = draft ? 'Save changes' : 'Save draft';
  $('ed-customer').disabled = Boolean(draft);
  const tbody = $('ed-lines').querySelector('tbody');
  tbody.textContent = '';
  for (const l of ed.tracked) tbody.appendChild(edTrackedRow(l));
  const manuals = draft ? (draft.lines || []).filter((l) => !l.entry_id && !l.expense_id) : [];
  if (manuals.length === 0 && !draft) tbody.appendChild(edLineRow());
  for (const l of manuals) tbody.appendChild(edLineRow(l));
  $('ed-tax').value = draft ? (draft.tax_hundredths / 100).toFixed(2) : '0';
  $('ed-discount').value = draft ? (draft.discount_hundredths / 100).toFixed(2) : '0';
  const details = draft?.document || {};
  ed.termsOverride = details.payment_terms || null;
  $('ed-number').value = draft?.number || 'Assigned on save';
  $('ed-po').value = details.po_number || '';
  $('ed-date').value = details.invoice_date || new Date().toISOString().slice(0, 10);
  $('ed-due').value = details.due_date || '';
  $('ed-terms').querySelector('option[value="custom"]')?.remove();
  if (details.payment_terms?.kind === 'custom') {
    $('ed-terms').appendChild(el('option', { value: 'custom', text: `Custom (${details.payment_terms.days} days)` }));
  }
  $('ed-terms').value = details.payment_terms?.kind || '';
  $('ed-currency').value = ed.currency;
  $('ed-currency').disabled = ed.tracked.length > 0;
  $('ed-import').hidden = Boolean(draft);
  $('ed-defaults').disabled = !$('ed-customer').value;
  $('ed-defaults-state').textContent = '';
  $('ed-subject').value = details.subject ?? '';
  $('ed-notes').value = details.notes ?? '';
  for (const id of ['ed-subject', 'ed-notes']) $(id).dataset.touched = '';
  ed.documentOverrides = details;
  clearFormError($('ed-error'));
  // #349: the editor is a native <dialog class="p-modal"> popup; jsdom has no
  // modal support, so fall back to the [open] attribute the harness asserts on.
  const dlg = $('invoice-editor');
  if (typeof dlg.showModal === 'function') dlg.showModal();
  else dlg.setAttribute('open', '');
  initInvoiceDropdowns([['ed-customer', 'Invoice for'], ['ed-terms', 'Payment terms']]);
  $('ed-customer').__filterSync?.();
  $('ed-terms').__filterSync?.();
  edRecalc();
  ed.initial = edFingerprint();
  ed.defaultsPromise = edLoadDefaults(false);
  (draft ? $('ed-po') : $('ed-customer').__filterButton).focus({ preventScroll: true });
  dlg.querySelector('.p-modal__dialog').scrollTop = 0;
  announce(draft
    ? `Editing invoice ${draft.number}${draft.status !== 'draft' ? ' — saving creates a correction revision' : ''}.`
    : 'Manual invoice editor open.');
}

export function edClose() {
  closeSelectMenus();
  ed.epoch = (ed.epoch || 0) + 1;
  ed.id = null;
  const dlg = $('invoice-editor');
  if (typeof dlg.close === 'function') dlg.close();
  else dlg.removeAttribute('open');
}

function edFingerprint() {
  return JSON.stringify([...$('invoice-editor').querySelectorAll('input,select,textarea')].map(node => node.value));
}

export function edHasChanges() {
  return Boolean(ed.initial && edFingerprint() !== ed.initial);
}

export async function edLoadDefaults(force = false) {
  const epoch = ed.epoch;
  const customerId = $('ed-customer').value;
  const customer = state.customers.find(item => item.id === customerId);
  const draftId = ed.id;
  $('ed-defaults').disabled = !customerId;
  if (force && !customerId) {
    $('ed-defaults-state').textContent = 'Select a customer first.';
    return;
  }
  if (force) $('ed-defaults-state').textContent = 'Restoring defaults…';
  try {
    const [response, projects] = await Promise.all([
      api.get('/admin/invoice-template'),
      customerId ? api.get(`/customers/${seg(customerId)}/projects`).catch(() => ({ projects: state.projectsByCustomer[customerId] || [] })) : Promise.resolve({ projects: [] }),
    ]);
    if (ed.epoch !== epoch || ed.id !== draftId || $('ed-customer').value !== customerId || !$('invoice-editor').open) return;
    const beforeDefaults = edFingerprint();
    const pristine = beforeDefaults === ed.initial;
    state.projectsByCustomer[customerId] = projects.projects || [];
    for (const row of $('ed-lines').querySelectorAll('tbody tr')) row.__updateProjects?.();
    const template = response.template || {};
    const inheritedTerms = customer?.payment_terms || template.payment_terms;
    const termsLabel = inheritedTerms?.kind === 'custom' ? `${inheritedTerms.days} days`
      : inheritedTerms?.kind?.replace('net_', 'Net ').replace('upon_receipt', 'Upon receipt');
    $('ed-terms').options[0].textContent = termsLabel ? `Default (${termsLabel})` : 'Customer / template default';
    $('ed-terms').__filterSync?.();
    const defaults = {
      'ed-subject': customer?.invoice_subject || template.subject || '',
      'ed-notes': [template.notes, customer?.invoice_notes].filter(Boolean).join('\n\n'),
    };
    for (const [id, value] of Object.entries(defaults)) {
      const override = id === 'ed-subject' ? ed.documentOverrides.subject : ed.documentOverrides.notes;
      if (force || (override == null && !$(id).dataset.touched)) $(id).value = value;
    }
    if (force) {
      ed.documentOverrides = {};
      ed.termsOverride = null;
      $('ed-terms').value = '';
      $('ed-due').value = '';
      $('ed-terms').__filterSync?.();
      $('ed-defaults-state').textContent = edFingerprint() === beforeDefaults ? 'Already using document defaults.' : 'Document defaults restored.';
    }
    if (pristine && !force) ed.initial = edFingerprint();
  } catch (error) {
    if (ed.epoch !== epoch) return;
    $('ed-defaults-state').textContent = `Defaults unavailable: ${error.message}`;
    announce(`Invoice defaults unavailable: ${error.message}`);
  }
}

// #349: Cancel is the explicit way out of the manual editor. The editor only
// ever mutates its own DOM, so closing it discards the draft with no request at
// all — there is nothing half-saved to undo (the repo's "no partial
// persistence" rule). The native <dialog> closes and initDialogFocusReturn
// (web/js/dom.js) hands focus back to the + Manual Invoice button that opened it.
export async function edCancel() {
  if (edHasChanges()
    && !(await askConfirm('Discard unsaved invoice changes?'))) return;
  edClose();
  announce('Manual invoice cancelled — nothing was saved.');
}

export async function edSave(preview = false) {
  // QA-01: a double click on Save draft must not create two drafts.
  return singleFlight($('ed-save'), () => edSaveBody(preview === true));
}

async function edSaveBody(preview = false) {
  const epoch = ed.epoch;
  // Whether this save is the transition INTO paid: the offer below only fires
  // on that transition, never on a re-save of an already settled invoice.
  const wasPaid = ed.originalStatus === 'paid';
  await ed.defaultsPromise;
  if (ed.epoch !== epoch || !$('invoice-editor').open) return;
  clearFormError($('ed-error'));
  const manual = [...$('ed-lines').querySelectorAll('tbody tr')]
    .map((r) => r.__read?.())
    .filter(Boolean);
  const lines = manual.map((m) => ({
    description: m.description, item_kind: m.item_kind,
    project_code: m.project_code,
    quantity_hundredths: m.quantity_hundredths, unit_price_minor: m.unit_price_minor,
  }));
  const taxH = parseHundredths($('ed-tax').value);
  const discH = parseHundredths($('ed-discount').value);
  if (!Number.isFinite(taxH) || !Number.isFinite(discH) || lines.some((l) => !Number.isFinite(l.quantity_hundredths) && l.quantity_hundredths !== 0)) {
    showFormError($('ed-error'), { message: 'Enter valid numbers in every line.' });
    return;
  }
  try {
    const document = {
      po_number: $('ed-po').value.trim(), invoice_date: $('ed-date').value || null,
      due_date: $('ed-due').value || null,
      payment_terms: $('ed-terms').value ? ($('ed-terms').value === 'custom' ? ed.termsOverride : { kind: $('ed-terms').value }) : null,
      subject: $('ed-subject').value || ($('ed-subject').dataset.touched || ed.documentOverrides.subject != null ? '' : null),
      notes: $('ed-notes').value || ($('ed-notes').dataset.touched || ed.documentOverrides.notes != null ? '' : null),
      // The editor has no grouping control: keep the presentation frozen when
      // the tracked-work wizard created the draft, and default to one row per
      // entry for a wholly manual invoice.
      line_grouping: ed.documentOverrides?.line_grouping || 'line',
    };
    const currency = $('ed-currency').value.trim().toUpperCase();
    let saved;
    if (!ed.id) {
      const created = await api.post('/invoices/manual', {
        document, currency,
        customer_id: $('ed-customer').value,
        tax_hundredths: taxH,
        discount_hundredths: discH,
        lines,
      });
      saved = created;
      announce(`Draft ${created.number} saved (total ${formatMoney(created.total_minor)} ${created.currency}).`);
    } else {
      const payloadLines = [
        ...ed.tracked,
        ...manual.map((m) => ({
          kind: 'fixed',
          date: new Date().toISOString().slice(0, 10),
          note: m.description,
          item_kind: m.item_kind,
          quantity_hundredths: m.quantity_hundredths,
          unit_price_minor: m.unit_price_minor,
          amount_minor: m.amount_minor,
          entry_id: null, expense_id: null, project_code: m.project_code, task_code: null,
          hours: null, rate_minor: null,
        })),
      ];
      const payload = {
        document, currency,
        lines: payloadLines, tax_hundredths: taxH, discount_hundredths: discH,
        status: $('ed-status').value || ed.originalStatus || 'draft',
      };
      // A sent/imported invoice is never rewritten: saving creates a
      // superseding revision that keeps the number, and the original stays
      // visible as history. A draft is edited in place.
      const correction = Boolean(ed.originalStatus && ed.originalStatus !== 'draft');
      const updated = correction
        ? await api.post(`/invoices/${seg(ed.id)}/revise`, payload)
        : await api.put(`/invoices/${seg(ed.id)}`, payload);
      saved = updated;
      announce(correction
        ? `Correction ${updated.number} created (${updated.status}). The original stays in history.`
        : `Draft ${updated.number} updated (total ${formatMoney(updated.total_minor)} ${updated.currency}).`);
    }
    if (ed.epoch !== epoch) return;
    edClose();
    await refreshInvoices();
    if (preview && saved) await openInvoiceDetail(saved.id);
    if (saved && saved.status === 'paid' && !wasPaid) await offerAccountantCopy(saved);
  } catch (err) {
    if (ed.epoch === epoch) showFormError($('ed-error'), err);
  }
}

