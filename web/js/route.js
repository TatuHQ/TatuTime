// route.js — TatuTime GUI module (ES-module split of web/app.js, #264).
// Moved from the original monolithic app.js; behaviour is unchanged.


import { refreshPanel, suppressPanelRefresh, switchTab } from './boot.js';
import { refreshTimeCal } from './calendar.js';
import { $ } from './dom.js';
import { closeInvoiceDetail, openInvoiceDetail, showInvoiceListPage } from './invoices.js';
import { activeReportKey, selectReport, setReportCurrent } from './reports.js';
import { releaseTemplatePreview, resumeTemplatePreview } from './settings.js';
import { refreshDay, refreshWeek } from './timesheet.js';

// #365: a tab's `focus()` scrolls it into view, which flushes layout. Module
// scripts run while `readyState` is still "loading", so focusing the selected
// tab from the boot-time route selection forced layout before the page was
// loaded — Firefox logs that as "Layout was forced before the page was fully
// loaded. If stylesheets are not yet loaded this may cause a flash of unstyled
// content." Move focus to the load event instead; a click after load still
// focuses synchronously.
function focusTab(tab) {
  if (!tab) return;
  if (tab.closest('#navigation-drawer:not([open])')) return;
  // Keyboard navigation inside a tab strip must move focus immediately (the
  // next key event is dispatched from the newly focused tab); only a focus move
  // that starts outside the strip — the boot-time route selection — is deferred.
  const strip = tab.closest('[role="tablist"]');
  const withinStrip = !!(strip && strip.contains(document.activeElement));
  if (document.readyState === 'complete' || withinStrip) {
    tab.focus();
    return;
  }
  // #624: a cold load into the invoice detail sub-page focuses the page heading
  // (openInvoiceDetail), not the rail tab — skip the deferred tab focus so the
  // two never race and drop the user on the rail instead of the document.
  if (invoiceDetailId(window.location.pathname) !== null) return;
  window.addEventListener('load', () => {
    // The user may have selected another view in the meantime: only move focus
    // onto the tab that is still selected.
    if (tab.isConnected && tab.getAttribute('aria-selected') === 'true'
      && !tab.closest('#navigation-drawer:not([open])')) {
      tab.focus({ preventScroll: true });
    }
  }, { once: true });
}

// ------------------------------------------------------- timesheet segment --
//
// #107: Day and Week are views *inside* the Timesheets section — a second,
// horizontal tablist with its own roving tabindex (the sidebar list is
// scoped to #tabs, so the two never mix).

export let segActiveId = 'ts-day';

export function activateSeg(segId, refresh = true) {
  for (const id of ['ts-day', 'ts-week', 'ts-cal']) {
    const on = id === segId;
    const tab = $(id);
    tab.setAttribute('aria-selected', String(on));
    tab.tabIndex = on ? 0 : -1;
    $(tab.getAttribute('aria-controls')).hidden = !on;
  }
  segActiveId = segId;
  syncRoute();
  if (refresh) refreshTimesheetView();
}

export function refreshTimesheetView() {
  const run =
    segActiveId === 'ts-day' ? refreshDay()
      : segActiveId === 'ts-cal' ? refreshTimeCal()
        : refreshWeek();
  run.catch?.(() => { });
}

export function initSegTabs() {
  const segs = [$('ts-day'), $('ts-week'), $('ts-cal')];
  segs.forEach((t, i) => {
    t.addEventListener('click', () => activateSeg(t.id));
    t.addEventListener('keydown', (e) => {
      let j = null;
      if (e.key === 'ArrowRight' || e.key === 'ArrowLeft') j = (i + 1) % segs.length;
      if (e.key === 'Home') j = 0;
      if (e.key === 'End') j = segs.length - 1;
      if (j !== null) {
        e.preventDefault();
        activateSeg(segs[j].id);
        segs[j].focus();
      }
    });
  });
}

export function initSettingsTabs() {
  const tabs = Array.from(document.querySelectorAll('#settings-tabs [role="tab"]'));
  function activate(tab, moveFocus = true) {
    // #365: leaving the Invoice template section must drop its framed blob PDF
    // synchronously, in the same tick as the switch. The MutationObserver below
    // that watches `hidden` runs later (as a microtask), and a blob iframe
    // still loading while the next view boots is exactly what forced layout and
    // produced Firefox's "Layout was forced before the page was fully loaded"
    // warning on the following view.
    if (tab.getAttribute('aria-controls') !== 'settings-panel-invoice-template') {
      releaseTemplatePreview();
    }
    tabs.forEach((candidate) => {
      const active = candidate === tab;
      candidate.setAttribute('aria-selected', String(active));
      candidate.tabIndex = active ? 0 : -1;
      const panel = $(candidate.getAttribute('aria-controls'));
      if (panel) panel.hidden = !active;
    });
    if (moveFocus) focusTab(tab);
    syncRoute();
  }
  tabs.forEach((tab) => {
    tab.addEventListener('click', () => activate(tab, false));
    tab.addEventListener('keydown', (event) => {
      const visibleTabs = tabs.filter((candidate) => !candidate.hidden);
      const index = visibleTabs.indexOf(tab);
      let next = null;
      if (event.key === 'ArrowRight') next = (index + 1) % visibleTabs.length;
      if (event.key === 'ArrowLeft') next = (index - 1 + visibleTabs.length) % visibleTabs.length;
      if (event.key === 'Home') next = 0;
      if (event.key === 'End') next = visibleTabs.length - 1;
      if (next !== null) {
        event.preventDefault();
        activate(visibleTabs[next]);
      }
    });
  });
  const firstVisibleTab = tabs.find((tab) => !tab.hidden);
  if (firstVisibleTab) activate(firstVisibleTab, false);
}

// Opens the Timesheets section with a given segment (used by jump-to-entry
// and the week grid's "track time" flow).
export function showTimesheet(segId) {
  if ($('tab-timesheet').getAttribute('aria-selected') !== 'true') {
    suppressPanelRefresh = true;
    $('tab-timesheet').click();
    suppressPanelRefresh = false;
  }
  activateSeg(segId, false);
}

// ------------------------------------------------------------- url router ---
//
// Every view has a stable, case-insensitive path (e.g. /timesheets/week,
// /settings/users) so a screen can be bookmarked or referenced in a review.
// The server serves the same shell for these paths (`spa_page` in lib.rs);
// this router maps a path back to the tab/segment/panel and keeps the address
// bar in step. Keep the route table in sync with `spa_page`.

export let routerReady = false;

export const DEFAULT_ROUTE = '/timesheets/day';
export const TAB_ROUTES = {
  'tab-timesheet': {
    'ts-day': '/timesheets/day',
    'ts-week': '/timesheets/week',
    'ts-cal': '/timesheets/calendar',
  },
  'tab-customers': '/customers',
  'tab-projects': '/projects',
  'tab-tasks': '/tasks',
  'tab-invoices': '/invoices',
  'tab-expenses': '/expenses',
  'tab-submissions': '/approvals',
  'tab-reports': {
    'time-by-month': '/reports/time-by-month',
    unbilled: '/reports/unbilled',
    receivables: '/reports/receivables',
    projects: '/reports/projects',
    profitability: '/reports/profitability',
    budgets: '/reports/budgets',
    invoices: '/reports/invoices',
  },
  'tab-settings': {
    'settings-tab-users': '/settings/users',
    'settings-tab-import': '/settings/import',
    'settings-tab-company': '/settings/company',
    'settings-tab-backup': '/settings/backup',
    'settings-tab-invoice-template': '/settings/invoice-template',
    'settings-tab-catalog': '/settings/catalog',
    'settings-tab-expenses': '/settings/expenses',
    'settings-tab-email': '/settings/email',
    'settings-tab-security': '/settings/security',
  },
};
export const KNOWN_ROUTES = new Set(
  Object.values(TAB_ROUTES).flatMap((routes) =>
    (typeof routes === 'string' ? [routes] : Object.values(routes))),
);

// #624: dynamic page routes — a literal prefix plus a `:param` segment. The
// server serves the same shell for any matching path (`spa_page`'s `/invoices/`
// prefix rule in lib.rs); the client parses the id out of `location.pathname`
// and renders the dedicated detail view. Keep this in step with `SPA_PREFIXES`.
export const DYNAMIC_ROUTES = ['/invoices/:id'];

// The id of the invoice detail currently shown, or null when the register
// list (or another view) is on screen. `currentRoute` reads it so the address
// bar tracks the detail sub-page and Back returns to `/invoices`.
let activeInvoiceDetailId = null;

/// The invoice id a pathname names, or null when it is not an invoice detail
/// route. The id is preserved verbatim (uuids are hex, but the router never
/// rewrites a path segment it does not own).
export function invoiceDetailId(pathname) {
  const m = /^\/invoices\/([^/]+)$/i.exec((pathname || '').split('?')[0].replace(/\/+$/, ''));
  return m && m[1] ? m[1] : null;
}

export function setActiveInvoiceDetail(id) {
  activeInvoiceDetailId = id || null;
}

export function activeTabId(tablist) {
  const tab = document.querySelector(`${tablist} [role="tab"][aria-selected="true"]`);
  return tab ? tab.id : '';
}

// The canonical path for the view currently shown.
export function currentRoute() {
  const tab = activeTabId('#tabs');
  // #624: the invoice detail sub-page owns its own URL while the Invoices
  // section is selected; any other tab wins regardless of stale detail state.
  if (tab === 'tab-invoices' && activeInvoiceDetailId) return `/invoices/${activeInvoiceDetailId}`;
  const routes = TAB_ROUTES[tab];
  if (typeof routes === 'string') return routes;
  if (tab === 'tab-timesheet') return routes[segActiveId] || DEFAULT_ROUTE;
  if (tab === 'tab-reports') return routes[activeReportKey()] || '/reports/time-by-month';
  if (tab === 'tab-settings') return routes[activeTabId('#settings-tabs')] || '/settings/security';
  return DEFAULT_ROUTE;
}

// The pinned phone action follows the section: Timesheets create time,
// Expenses create an expense, Invoices raise an invoice. The bar is a phone
// affordance; wider screens keep the section's own action row, and the phone
// hides that copy so the same control never appears twice.
const MOBILE_ACTIONS = {
  timesheets: { target: 'day-add', label: 'Track time' },
  expenses: { target: 'expense-new', label: 'Expense' },
  invoices: { target: 'invoice-new', label: 'Invoice' },
};

function syncMobileAction(path) {
  const bar = $('mobile-actions');
  const button = $('mobile-primary');
  const label = $('mobile-primary-label');
  if (!bar || !button || !label) return;
  const action = MOBILE_ACTIONS[path.split('/')[1]];
  const target = action && $(action.target);
  // A hidden or disabled target (a member without the invoice tools, a closed
  // panel) must not leave a dead button in the bar.
  const available = !!(action && target && !target.disabled && !target.hidden
    && !target.closest('[hidden]'));
  bar.hidden = !available;
  button.dataset.target = available ? action.target : '';
  if (available) label.textContent = action.label;
}

// Reflect the current view in the address bar. Sub-navigation inside a
// section replaces the entry (so Back leaves the section, not each segment);
// moving to a different section pushes a new one.
export function syncRoute(forceReplace = false) {
  if (!routerReady) return;
  const path = currentRoute();
  const shortcut = {
    '/timesheets/day': 'mobile-time',
    '/expenses': 'mobile-expenses',
    '/invoices': 'mobile-invoices',
  }[path];
  document.querySelectorAll('#mobile-navigation button').forEach((button) => {
    if (button.id === shortcut) button.setAttribute('aria-current', 'page');
    else button.removeAttribute('aria-current');
  });
  syncMobileAction(path);
  if (window.location.pathname === path) return;
  const sameSection = window.location.pathname.split('/')[1] === path.split('/')[1];
  const replace = forceReplace || sameSection;
  history[replace ? 'replaceState' : 'pushState']({ path }, '', path);
}

// Canonical route for a pathname, or null when it names no known view.
export function normaliseRoute(pathname) {
  const raw = (pathname || '/').split('?')[0].replace(/\/+$/, '');
  const p = raw.toLowerCase();
  if (p === '' || p === '/') return DEFAULT_ROUTE;
  if (p === '/timesheets') return '/timesheets/day';
  if (p === '/reports') return '/reports/time-by-month';
  if (p === '/settings') return '/settings/security';
  // #624: /invoices/<uuid> is the invoice detail sub-page (the id is kept as
  // written; the prefix is matched case-insensitively like every other route).
  const detailId = invoiceDetailId(raw);
  if (detailId !== null) return `/invoices/${detailId}`;
  return KNOWN_ROUTES.has(p) ? p : null;
}

// Select the view named by `route` (already canonical). Returns false when
// the view is unavailable (e.g. an admin-only panel for a member).
export function applyRoute(route) {
  // #624: an invoice detail route renders the dedicated sub-page. The render
  // switches to the Invoices section and pushes the URL itself, so Back lands
  // on the register.
  const detailId = invoiceDetailId(route);
  if (detailId !== null) {
    return openInvoiceDetail(detailId);
  }
  // Any non-detail route drops the detail state, so the address bar and the
  // list view agree after Back or a tab switch.
  setActiveInvoiceDetail(null);
  const [, top, sub] = route.split('/');
  const tabFor = {
    timesheets: 'tab-timesheet',
    customers: 'tab-customers',
    projects: 'tab-projects',
    tasks: 'tab-tasks',
    invoices: 'tab-invoices',
    expenses: 'tab-expenses',
    approvals: 'tab-submissions',
    reports: 'tab-reports',
    settings: 'tab-settings',
  }[top];
  const tab = tabFor && $(tabFor);
  if (!tab || tab.hidden) return false;
  // Reports share one section tab: pick the report before switching, so the
  // panel's first refresh loads the report the URL names.
  if (top === 'reports') selectReport(sub || 'time-by-month');
  switchTab(tabFor);
  // #624: Back into /invoices tears the detail down properly (releases the
  // framed PDF, clears `invoicePreview`, returns focus to the row/tab), not
  // just hide the detail page — a bare showInvoiceListPage leaves the stale
  // preview state for the next refresh to re-fetch.
  if (top === 'invoices') closeInvoiceDetail();
  if (tabFor === 'tab-timesheet') {
    const seg = { day: 'ts-day', week: 'ts-week', calendar: 'ts-cal' }[sub || 'day'];
    activateSeg(seg || 'ts-day', false);
  } else if (tabFor === 'tab-settings') {
    const settingsId = {
      users: 'settings-tab-users',
      company: 'settings-tab-company',
      backup: 'settings-tab-backup',
      'invoice-template': 'settings-tab-invoice-template',
      catalog: 'settings-tab-catalog',
      expenses: 'settings-tab-expenses',
      email: 'settings-tab-email',
      import: 'settings-tab-import',
      security: 'settings-tab-security',
    }[sub || 'security'];
    const target = $(settingsId || 'settings-tab-security');
    if (target && !target.hidden) target.click();
  }
  // #506: Reports render from data, and `switchTab` suppresses the show-refresh
  // it would otherwise trigger. A deep link, a reload or Back therefore has to
  // ask for the report the URL names here — otherwise the panel keeps whatever
  // body it had (empty on a cold load) while the rail moves on.
  if (tabFor === 'tab-reports') refreshPanel('tab-reports');
  return true;
}

// Applies the initial URL (or the default view) and wires Back/Forward.
export function initRouter() {
  routerReady = true;
  applyRoute(normaliseRoute(window.location.pathname) || DEFAULT_ROUTE);
  syncRoute(true); // canonicalise, e.g. '/' -> '/timesheets/day'
  window.addEventListener('popstate', () => {
    applyRoute(normaliseRoute(window.location.pathname) || DEFAULT_ROUTE);
  });
}
// ---------------------------------------------------------------- tabs ---

// Resolves the sibling a roving-tabindex tablist should move to for a key,
// honouring the list's declared orientation (#258): a vertical tablist
// navigates with Up/Down, a horizontal one with Left/Right. Per the WAI-ARIA
// tabs pattern the default orientation is horizontal when `aria-orientation`
// is absent. Home/End always jump to the ends; returns `null` for any key
// that does not navigate this list.
export function nextTabIndex(key, index, count, orientation) {
  const vertical = orientation === 'vertical';
  if (key === (vertical ? 'ArrowDown' : 'ArrowRight')) return (index + 1) % count;
  if (key === (vertical ? 'ArrowUp' : 'ArrowLeft')) return (index - 1 + count) % count;
  if (key === 'Home') return 0;
  if (key === 'End') return count - 1;
  return null;
}

// The phone shell is sized to what the user can actually see. `100dvh` is the
// CSS-only answer, but Chrome Android can lag behind its own URL-bar animation
// and leave a blank strip under the quick navigation. `visualViewport.height`
// is the visible height, so mirror it into `--app-height`; browsers without
// `visualViewport` keep the `100dvh` fallback.
export function initViewportHeight() {
  const viewport = window.visualViewport;
  if (!viewport || !document.documentElement) return;
  const apply = () => {
    document.documentElement.style.setProperty('--app-height', `${Math.round(viewport.height)}px`);
  };
  apply();
  viewport.addEventListener('resize', apply);
  window.addEventListener('orientationchange', apply);
}

export function initResponsiveNavigation() {
  const drawer = $('navigation-drawer');
  const sidebar = $('sidebar');
  const opener = $('navigation-open');
  if (!drawer || !sidebar || !opener || !window.matchMedia || drawer.dataset.navigationWired) return;
  drawer.dataset.navigationWired = '1';
  const narrow = window.matchMedia('(width < 1036px)');
  const content = document.querySelector('.content');
  const close = () => {
    if (drawer.open) drawer.close();
    opener.setAttribute('aria-expanded', 'false');
  };
  const sync = () => {
    const focused = document.activeElement;
    close();
    if (narrow.matches) {
      drawer.append(sidebar);
      if (sidebar.contains(focused)) opener.focus({ preventScroll: true });
    } else {
      content.before(sidebar);
      if (focused === opener || sidebar.contains(focused)) {
        sidebar.querySelector('[role="tab"][aria-selected="true"]')?.focus({ preventScroll: true });
      }
    }
  };
  opener.addEventListener('click', () => {
    if (!narrow.matches || drawer.open) return;
    opener.focus({ preventScroll: true });
    drawer.showModal();
    opener.setAttribute('aria-expanded', 'true');
  });
  $('navigation-close').addEventListener('click', close);
  drawer.addEventListener('close', () => opener.setAttribute('aria-expanded', String(drawer.open)));
  drawer.addEventListener('keydown', (event) => {
    if (event.key === 'Escape') {
      event.preventDefault();
      close();
    }
  });
  drawer.addEventListener('click', (event) => {
    const bounds = drawer.getBoundingClientRect();
    if (event.target === drawer && (event.clientX < bounds.left || event.clientX > bounds.right
      || event.clientY < bounds.top || event.clientY > bounds.bottom)) close();
  });
  sidebar.addEventListener('click', (event) => {
    if (!drawer.open) return;
    const action = event.target.closest('[role="tab"], .report-link, #wizard-open, #logout');
    if (!action) return;
    close();
    if (action.matches('[role="tab"], .report-link')) {
      queueMicrotask(() => $('main').focus({ preventScroll: true }));
    }
  }, true);
  window.addEventListener('popstate', close);
  narrow.addEventListener('change', sync);
  sync();
}

// ------------------------------------------------------- collapsible groups --
//
// Each rail section is a heading plus a toggle that folds its tabs away. The
// heading of Reports is itself the `tab-reports` tab (it owns the shared
// panel), so its chevron is the disclosure control; every other heading is a
// label beside its chevron. Setup starts folded.

function navGroupToggle(group) {
  return group.querySelector('.nav-group__toggle');
}

function syncRovingTabStop() {
  // A collapsed section can hide the selected tab. Keep exactly one visible
  // tab stop so the rail still opens from Tab: the selected tab when it is
  // shown, otherwise the first tab that is.
  const tabs = Array.from(document.querySelectorAll('#tabs [role="tab"]'));
  const visible = tabs.filter((t) => !t.hidden && !t.closest('[hidden]'));
  const selected = tabs.find((t) => t.getAttribute('aria-selected') === 'true');
  const stop = selected && visible.includes(selected) ? selected : visible[0];
  for (const tab of tabs) tab.tabIndex = tab === stop ? 0 : -1;
}

function setNavGroupExpanded(group, expanded) {
  const toggle = navGroupToggle(group);
  if (!toggle) return;
  const items = $(toggle.getAttribute('aria-controls'));
  const label = toggle.dataset.label || '';
  const action = `${expanded ? 'Collapse' : 'Expand'} ${label}`;
  toggle.setAttribute('aria-expanded', String(expanded));
  toggle.setAttribute('aria-label', action);
  toggle.setAttribute('title', action);
  const icon = toggle.querySelector('i');
  if (icon) {
    icon.classList.toggle('p-icon--chevron-up', expanded);
    icon.classList.toggle('p-icon--chevron-down', !expanded);
  }
  if (items) items.hidden = !expanded;
  syncRovingTabStop();
}

function expandNavGroupFor(tab) {
  const group = tab.closest('[data-nav-group]');
  if (group) setNavGroupExpanded(group, true);
}

function initNavGroups() {
  for (const group of document.querySelectorAll('#tabs [data-nav-group]')) {
    const toggle = navGroupToggle(group);
    if (!toggle || toggle.dataset.wired === '1') continue;
    toggle.dataset.wired = '1';
    setNavGroupExpanded(group, toggle.getAttribute('aria-expanded') !== 'false');
    toggle.addEventListener('click', () => {
      setNavGroupExpanded(group, toggle.getAttribute('aria-expanded') === 'false');
    });
  }
}

export function initTabs() {
  initViewportHeight();
  initResponsiveNavigation();
  initNavGroups();
  $('mobile-primary')?.addEventListener('click', () => {
    const target = $('mobile-primary').dataset.target;
    if (target) $(target)?.click();
  });
  for (const [id, route] of Object.entries({
    'mobile-time': '/timesheets/day',
    'mobile-expenses': '/expenses',
    'mobile-invoices': '/invoices',
  })) {
    $(id).addEventListener('click', () => {
      if ($(id).hidden) return;
      if (applyRoute(route)) {
        refreshPanel(activeTabId('#tabs'));
        $('main').focus({ preventScroll: true });
      }
    });
  }
  for (const region of document.querySelectorAll('.table-scroll, .invoice-table-scroll')) {
    const table = region.querySelector('table');
    region.tabIndex = 0;
    region.setAttribute('role', 'region');
    region.setAttribute('aria-label', table?.caption?.textContent.trim()
      || table?.getAttribute('aria-label') || 'Scrollable table');
  }
  const tabs = Array.from(document.querySelectorAll('#tabs [role="tab"]'));
  // A tab inside a collapsed disclosure is neither visible nor focusable, so the
  // roving focus must skip it: otherwise arrow keys move the user's focus onto
  // something they cannot see (#258). Every tab still keeps its ARIA state.
  const reachable = (tablist) => Array.from(tablist.querySelectorAll('[role="tab"]'))
    .filter((t) => !t.hidden && !t.closest('details:not([open])') && !t.closest('[hidden]'));
  function activate(tab) {
    const tablist = tab.closest('[role="tablist"]');
    const siblings = Array.from(tablist.querySelectorAll('[role="tab"]'));
    // The rail shows where you are even when the tab is behind the disclosure
    // (a deep link, or a keyboard jump onto it).
    const group = tab.closest('details');
    if (group) group.open = true;
    expandNavGroupFor(tab);
    siblings.forEach((t) => {
      const on = t === tab;
      t.setAttribute('aria-selected', String(on));
      t.tabIndex = on ? 0 : -1;
    });
    tabs.forEach((t) => {
      const panel = $(t.getAttribute('aria-controls'));
      if (panel) panel.hidden = t !== tab;
    });
    // The report rail entry is marked `aria-current` while Reports is the
    // selected section; leaving the section must drop the marker, or the last
    // report (e.g. "Time by month") keeps looking selected everywhere.
    setReportCurrent(tab.id === 'tab-reports');
    // #624: activating any rail tab drops the stale detail id (re-entering
    // Invoices via the rail lands on the register list, never a detail the URL
    // no longer names); the detail sub-page is reached only through its route.
    setActiveInvoiceDetail(null);
    if (tab.id === 'tab-invoices') showInvoiceListPage();
    const title = $('page-title');
    if (title) title.textContent = tab.textContent.trim();
    // #365: the sidebar hides the whole Settings section without touching any
    // inner panel's `hidden`, so the preview's own observer never sees this
    // switch. Release the frame when leaving Settings, and re-arm it when the
    // section comes back (a still-loaded template renders itself again).
    if (tab.id === 'tab-settings') resumeTemplatePreview();
    else releaseTemplatePreview();
    focusTab(tab);
    syncRoute();
    // Re-pull the panel's data on show so it reflects changes made elsewhere
    // (e.g. an invoice issued via the API) without a full reload.
    refreshPanel(tab.id);
  }
  tabs.forEach((t) => {
    t.addEventListener('click', () => activate(t));
    t.addEventListener('keydown', (e) => {
      const tablist = t.closest('[role="tablist"]');
      const siblings = reachable(tablist);
      const i = siblings.indexOf(t);
      // #258: the sidebar is a *vertical* tablist (aria-orientation="vertical"),
      // so navigate along its declared axis (Up/Down) — not Left/Right.
      const j = nextTabIndex(e.key, i, siblings.length, tablist.getAttribute('aria-orientation'));
      if (j !== null) { e.preventDefault(); activate(siblings[j]); }
    });
  });
}

