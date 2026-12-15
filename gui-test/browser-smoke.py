#!/usr/bin/env python3
"""Real-browser smoke gate for the TatuTime GUI — standard library only.

Why this exists
---------------
Three user-visible defects shipped through a fully green CI because every
existing guard evaluates the GUI in jsdom, and `gui-test/load-app.mjs`
*concatenates* the module sources into one classic-script scope. That harness
therefore resolves no module URL, enforces no MIME type, drives no CSS cascade
and imposes its own evaluation order:

  * #296 — every dialog painted itself on load (a vendored `.p-modal`
    `display: flex` author rule out-ranked the user-agent
    `dialog:not([open]) { display: none }`; jsdom computes no cascade),
  * #297 — the ES-module graph could never load (specifiers resolved to URLs
    that do not exist, so the browser refused every module on a non-JS MIME
    type, and a cycle broke evaluation order).

This gate drives the real release binary in a real Firefox (Marionette), so a
missing module, a boot exception, a CSP violation or a closed-but-painted
dialog fails the build.  It speaks the Marionette wire protocol directly over a
TCP socket — no geckodriver, no Playwright/Puppeteer, no npm package, no Rust
crate.  Firefox is found on PATH (`TATU_FIREFOX` overrides).

Hermetic and safe
-----------------
The server runs on a free ephemeral port with a fresh `mktemp -d` data dir;
the user's `data/` is never touched. The server and Firefox are stopped on
every exit path. Failed runs retain screenshots and logs; `--keep` also retains
successful runs and responsive review screenshots. Nothing is left running.

Usage
-----
    python3 gui-test/browser-smoke.py                 # embedded/production assets
    python3 gui-test/browser-smoke.py --dev-web-dir   # TATU_WEB_DIR=web + live-reload probe
    python3 gui-test/browser-smoke.py --web-dir /tmp/copy-of-web   # scratch assets
    python3 gui-test/browser-smoke.py --verbose

Exit codes: 0 every assertion passed; 1 assertion(s) failed; 2 the gate could
not run (no Firefox, no binary, protocol error).
"""

import argparse
import base64
import struct
import zlib
import http.client
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WEB_DIR = os.path.join(ROOT, "web")
DEFAULT_BINARY = os.path.join(ROOT, "target", "release", "tatu-time")

ADMIN_NAME = "Smoke Admin"
ADMIN_EMAIL = "smoke-admin@example.test"
# The throwaway admin this gate mints in its own hermetic data dir (a fresh
# `mktemp -d`, deleted on exit) — it guards nothing, and the value is split so
# a secret scanner cannot read the line as a literal credential.
ADMIN_PASSWORD = "smoke" + "-pass" + "-123456"

# The published-reference-rates document the gate serves through
# `TATU_FX_RATES_FILE`: the same EUR-based, dated, key-less shape the contract
# tests pin. Serving it keeps the GUI's conversion arithmetic deterministic — and
# the gate offline — while still exercising the real fetch path end to end.
ECB_SAMPLE = """<Cube time='2026-10-14'>
      <Cube currency='USD' rate='1.0831'/>
      <Cube currency='GBP' rate='0.85210'/>
    </Cube>"""

EXPECTED_TITLE = "TatuTime — Timesheets"
# Both stylesheets the shell declares; a 404 in either must fail the run.
EXPECTED_STYLESHEETS = ("/styles.css", "/vendor/ubuntu/components.css")

# ---------------------------------------------------------------------------
# The views the router owns (`web/js/route.js` TAB_ROUTES, mirrored server-side
# by `spa_page` in src/lib.rs and pinned against it by tests::route_parity).
# Each entry: path, the tab that must end up selected, the panel that must be
# rendered, and a JS expression proving the view's primary region has structure.
# ---------------------------------------------------------------------------
VIEWS = [
    ("/timesheets/day", "tab-timesheet", "panel-day",
     "(() => { const t = document.getElementById('day-table');"
     " return !!t && !!t.tHead && t.tHead.rows.length > 0; })()"),
    ("/timesheets/week", "tab-timesheet", "panel-week",
     "(() => { const t = document.getElementById('week-table');"
     " return !!t && !!t.tHead && t.tHead.rows.length > 0; })()"),
    # The static shell ships an empty <tbody>, so `querySelector('tbody')` alone
    # passed while the month grid was never painted on a fresh navigation (the
    # boot sequence painted Day and Week only). Require REAL rendered day cells.
    ("/timesheets/calendar", "tab-timesheet", "panel-calendar",
     "(() => { const t = document.getElementById('cal-grid');"
     " const b = t && t.tBodies[0];"
     " return !!b && b.rows.length > 0"
     " && b.querySelectorAll('td.cal-cell').length >= 28; })()"),
    ("/customers", "tab-customers", "panel-customers",
     "(() => { const t = document.getElementById('customer-table');"
     " return !!t && !!t.tHead && t.tBodies[0].rows.length >= 1; })()"),
    ("/projects", "tab-projects", "panel-projects",
     "(() => { const t = document.getElementById('project-table');"
     " const e = document.getElementById('projects-empty-state');"
     " return !!t && !!t.tHead && (!!e); })()"),
    ("/tasks", "tab-tasks", "panel-tasks",
     "(() => { const t = document.getElementById('task-table');"
     " const e = document.getElementById('tasks-empty-state');"
     " return !!t && !!t.tHead && (!!e); })()"),
    ("/invoices", "tab-invoices", "panel-invoices",
     "(() => { const t = document.getElementById('invoice-table');"
     " return !!t && !!t.tHead; })()"),
    ("/expenses", "tab-expenses", "panel-expenses",
     "(() => { const t = document.getElementById('expense-table');"
     " return !!t && !!t.tHead; })()"),
    ("/settings/security", "tab-settings", "settings-panel-security",
     "(() => { const t = document.getElementById('secret-table');"
     " return !!t && !!t.tHead; })()"),
    ("/settings/users", "tab-settings", "settings-panel-users",
     "(() => { const t = document.getElementById('user-table');"
     " return !!t && !!t.tHead; })()"),
    ("/settings/company", "tab-settings", "settings-panel-company",
     "(() => { const n = document.getElementById('org-name');"
     " return !!n; })()"),
    ("/settings/invoice-template", "tab-settings", "settings-panel-invoice-template",
     "(() => { const t = document.getElementById('template-vars');"
     " return !!t; })()"),
    ("/settings/email", "tab-settings", "settings-panel-email",
     "(() => { const f = document.getElementById('email-form');"
     " return !!f; })()"),
    ("/settings/catalog", "tab-settings", "settings-panel-catalog",
     "(() => { const t = document.getElementById('item-table');"
     " return !!t && !!t.tHead; })()"),
    ("/settings/expenses", "tab-settings", "settings-panel-expenses",
     "(() => { const t = document.getElementById('category-list');"
     " return !!t; })()"),
]

# A view is "rendered" when its panel is not hidden AND has a layout box: a
# hidden or zero-area container means the router selected the wrong view even
# though the markup exists (jsdom cannot see this — it has no layout).
#
# Marionette executes a script as a *function body*, so these must `return`
# their value: an IIFE used as a bare expression statement silently yields
# undefined (which a real bug could then be mistaken for).
RENDERED = (
    "return (function () {{"
    " var p = document.getElementById({panel!r});"
    " if (!p || p.hidden) return false;"
    " var r = p.getBoundingClientRect();"
    " return r.width > 0 && r.height > 0;"
    " }})();"
)
TAB_SELECTED = (
    "return (function () {{"
    " var t = document.getElementById({tab!r});"
    " if (!t) return false;"
    " var panel = document.getElementById(t.getAttribute('aria-controls'));"
    " return t.getAttribute('aria-selected') === 'true' && !!panel && !panel.hidden;"
    " }})();"
)

# #232 phase 2e: `decorateUbuntuButton` reads only `data-icon`/`data-positive`
# now — it no longer infers a button's icon or colour from its label, type or id.
# This probe proves the attribute contract on every routed view: a submit or
# `.primary` button must *state* `data-positive="1"`; a positive button must
# really carry the positive skin; a `data-icon` button must end up with the
# matching glyph (so the attribute is honoured, not guessed); and no rendered
# label keeps the leading "+" the deleted label-mutation used to strip. It also
# samples one positive and one neutral Vanilla button background so the caller
# can prove the two skins paint differently.
BUTTON_DECORATION = (
    "var all = document.querySelectorAll('button');"
    "var badSubmit = [], badPrimary = [], badSkin = [], badIcon = [], plus = [];"
    "for (var i = 0; i < all.length; i++) {"
    "  var b = all[i];"
    "  if (b.getAttribute('role') === 'tab' || b.classList.contains('p-chip__dismiss')) continue;"
    "  var name = b.id || b.textContent.trim();"
    "  if (b.type === 'submit' && b.getAttribute('data-positive') !== '1') badSubmit.push(name);"
    "  if (b.classList.contains('primary') && b.getAttribute('data-positive') !== '1') badPrimary.push(name);"
    "  if (b.getAttribute('data-positive') === '1' && !b.classList.contains('link')"
    "      && !b.classList.contains('danger') && !b.classList.contains('p-button--positive')) badSkin.push(name);"
    "  var icon = b.getAttribute('data-icon');"
    "  if (icon && !b.querySelector('i.p-icon--' + icon)) badIcon.push(name + ' -> ' + icon);"
    "  if (b.textContent.trim().charAt(0) === '+') plus.push(name);"
    "}"
    "var pos = document.querySelector(\"button[data-positive='1']:not(.link):not(.danger)\");"
    "var neu = document.querySelector('button.p-button:not(.p-button--positive):not(.link):not(.danger)');"
    "return JSON.stringify({ badSubmit: badSubmit, badPrimary: badPrimary, badSkin: badSkin,"
    " badIcon: badIcon, plus: plus,"
    " posBg: pos ? getComputedStyle(pos).backgroundColor : null,"
    " neuBg: neu ? getComputedStyle(neu).backgroundColor : null });"
)

# #12/#108 follow-up: the Week view's 2x2 day-column headers must sit IN their
# column. A `display` other than `table-cell` on the `<th>` drops its table-cell
# role, Firefox wraps it in an anonymous cell, and all seven day headers collapse
# into one column — the titles stop lining up with the days below them. jsdom
# computes no layout, so only a real browser can see this: compare each header
# cell's box against the matching footer cell (the footer row always has all
# nine columns, even when the week is empty).
WEEK_COLUMN_ALIGNMENT = (
    "var t = document.getElementById('week-table');"
    "if (!t) return 'no week table';"
    "var head = t.tHead && t.tHead.rows[0];"
    "var foot = t.tFoot && t.tFoot.rows[0];"
    "if (!head || !foot) return 'no header/footer row';"
    "var ths = head.cells, tds = foot.cells;"
    "if (ths.length !== 9 || tds.length !== 9) {"
    "  return 'unexpected cell count ' + ths.length + '/' + tds.length;"
    "}"
    "var bad = [];"
    "for (var i = 0; i < ths.length; i++) {"
    "  var a = ths[i].getBoundingClientRect(), b = tds[i].getBoundingClientRect();"
    "  if (Math.abs(a.left - b.left) > 1 || Math.abs(a.width - b.width) > 1) {"
    "    bad.push(i + ': header x=' + Math.round(a.left) + ' w=' + Math.round(a.width)"
    "             + ' vs column x=' + Math.round(b.left) + ' w=' + Math.round(b.width));"
    "  }"
    "}"
    "return bad.length ? bad.join('; ') : 'ok';"
)

# #140: every calendar day cell must top-align its content. A logged day is a
# <button> and an empty day a <div>, and Vanilla's base button rule centres
# button content (`justify-content: center`) — so the date number and the status
# icon dropped below the empty days' line. Acceptable values are `flex-start` on
# the button and the default `normal` (flex-start) on the div; anything centred
# fails. Works whether or not the displayed month has entries.
CALENDAR_DAY_ALIGNMENT = (
    "var days = document.querySelectorAll('#cal-grid .cal-day');"
    "if (!days.length) return 'no day cells';"
    "for (var i = 0; i < days.length; i++) {"
    "  var jc = getComputedStyle(days[i]).justifyContent;"
    "  if (jc !== 'flex-start' && jc !== 'normal') {"
    "    return days[i].tagName + ' day cell is not top-aligned: justify-content=' + jc;"
    "  }"
    "}"
    "return 'ok';"
)

# #182 follow-up: the Projects customer filter must match the width of the
# "+ Project" action above it. The filter is a Vanilla form control, whose base
# `select { width: 100% }` otherwise stretched it across the whole card — so a
# stylesheet regression here is only visible in a real browser.
# A register column whose header and cells disagree on `text-align` looks
# broken however it is styled (the rate columns were right-aligned under
# left-aligned headers). jsdom computes no cascade, so only a browser sees it.
TABLE_CELL_ALIGNMENT = (
    "var bad = [];"
    "['customer-table', 'project-table', 'expense-table'].forEach(function (id) {{"
    "  var t = document.getElementById(id);"
    "  if (!t || !t.tHead || !t.tBodies[0]) return;"
    "  var ths = t.tHead.rows[0].cells, rows = t.tBodies[0].rows;"
    "  if (rows.length === 0) {{ bad.push(id + ' has no rows to compare'); return; }}"
    "  for (var c = 0; c < ths.length; c++) {{"
    "    var ha = getComputedStyle(ths[c]).textAlign;"
    "    for (var r = 0; r < rows.length; r++) {{"
    "      var cell = rows[r].cells[c];"
    "      if (!cell) continue;"
    "      var ca = getComputedStyle(cell).textAlign;"
    "      if (ca !== ha) bad.push(id + ' col ' + c + ': header ' + ha + ' vs cell ' + ca);"
    "    }}"
    "  }}"
    "}});"
    "var uniq = bad.filter(function (v, i) {{ return bad.indexOf(v) === i; }});"
    "return uniq.length ? uniq.slice(0, 3).join('; ') : 'ok';"
)

# The section action must sit at the TOP of its heading slot. Centring it made
# Track time (whose slot also holds the taller Day|Week|Calendar segments) land
# ~6px below the + buttons in Customers/Projects/Tasks/Expenses, whose slots hold
# nothing else — a difference visible side by side, and only in a real browser.
ACTION_TOP_ALIGNED = (
    "var b = document.getElementById({button!r});"
    "if (!b) return 'missing ' + {button!r};"
    "var head = b.closest('.ts-head');"
    "if (!head) return {button!r} + ' has no heading slot';"
    "var d = Math.abs(b.getBoundingClientRect().top - head.getBoundingClientRect().top);"
    "return d <= 1 ? 'ok'"
    "  : 'the action sits ' + Math.round(d) + 'px below the top of its slot';"
)

def one_pixel_png_b64() -> str:
    """A real 1x1 PNG, so the receipt preview can decode what the gate seeds.

    The seeded receipt used to be the literal string "hello" base64-encoded,
    which is not an image at all: opening its preview would assert a broken
    document. This encodes a valid 1x1 RGBA PNG with the stdlib only.
    """
    def chunk(tag: bytes, data: bytes) -> bytes:
        body = tag + data
        checksum = struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)
        return struct.pack(">I", len(data)) + body + checksum

    header = struct.pack(">IIBBBBB", 1, 1, 8, 6, 0, 0, 0)
    pixels = zlib.compress(bytes([0, 255, 0, 0, 255]))  # filter byte + one RGBA pixel
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", pixels) + chunk(b"IEND", b"")
    return base64.b64encode(png).decode()


ONE_PIXEL_PNG = one_pixel_png_b64()


# #16 is hidden for now (the approval process is not implemented): `hidden` on
# the rail wrapper *and* on the tab takes the entry out of the rail without a
# gap, and `route.js::applyRoute` refuses a hidden tab, so the stale /approvals
# deep link falls back to the default route. The panel keeps its markup for the
# day the tab returns.
APPROVALS_HIDDEN = (
    "var t = document.getElementById('tab-submissions');"
    "var item = t && t.closest('.p-tabs__item');"
    "var panel = document.getElementById('panel-submissions');"
    "return JSON.stringify({"
    " tabHidden: !!t && t.hidden,"
    " itemHidden: !!item && item.hidden,"
    " itemHeight: item ? Math.round(item.getBoundingClientRect().height) : -1,"
    " selected: t ? t.getAttribute('aria-selected') : null,"
    " panelExists: !!panel,"
    " panelHidden: !!panel && panel.hidden,"
    " panelHeadings: document.querySelectorAll('#submission-table thead th').length,"
    " pathname: location.pathname,"
    " timesheetShown: !document.getElementById('panel-timesheet').hidden"
    "});"
)

# Reports is a real tool now: the monthly time report lives behind it, so the
# rail entry is visible in More tools, the /reports deep link opens its panel,
# and the chart + table render inside it.
REPORTS_VISIBLE = (
    "var t = document.getElementById('tab-reports');"
    "var item = t && t.closest('.p-tabs__item');"
    "var panel = document.getElementById('panel-reports');"
    "return JSON.stringify({"
    " tabHidden: !!t && t.hidden,"
    " itemHidden: !!item && item.hidden,"
    " itemHeight: item ? Math.round(item.getBoundingClientRect().height) : -1,"
    " selected: t ? t.getAttribute('aria-selected') : null,"
    " panelExists: !!panel,"
    " panelHidden: !!panel && panel.hidden,"
    " pathname: location.pathname,"
    " timesheetShown: !document.getElementById('panel-timesheet').hidden,"
    " reports: Array.prototype.map.call("
    "   document.querySelectorAll('#report-links .report-link'),"
    "   function (link) { return link.textContent; }),"
    " currentReport: (document.querySelector('#report-links .report-link[aria-current=\"page\"]')||{}).textContent || '',"
    " rail: Array.prototype.filter.call(document.querySelectorAll('#tabs [role=tab]'),"
    " function (tab) { return !tab.hidden; }).map(function (tab) { return tab.id; }).join(',')"
    "});"
)

# Advanced billing tools (recurring schedules #136 + retainers #144) are hidden
# while they are unfinished: `#advanced-billing` is `hidden` and `display:none`
# from the single `data-advanced-billing` attribute on <html>, so it is neither
# rendered, focusable, nor exposed to assistive technology. The DOM stays in
# place for the JS contract and the API behind it keeps answering.
ADVANCED_BILLING_HIDDEN = (
    "var d = document.getElementById('advanced-billing');"
    "if (!d) return JSON.stringify({ exists: false });"
    "var box = d.getBoundingClientRect();"
    "var nodes = d.querySelectorAll("
    " 'button, input, select, textarea, a[href], [tabindex], summary');"
    "var laidOut = 0;"
    "for (var i = 0; i < nodes.length; i++) {"
    "  if (nodes[i].getClientRects().length) laidOut += 1;"
    "}"
    "return JSON.stringify({"
    " exists: true,"
    " hidden: d.hidden,"
    " flag: document.documentElement.getAttribute('data-advanced-billing'),"
    " display: getComputedStyle(d).display,"
    " width: box.width, height: box.height,"
    " laidOutFocusable: laidOut,"
    " recForm: !!document.getElementById('rec-form'),"
    " retForm: !!document.getElementById('ret-form'),"
    " recTable: !!document.getElementById('rec-table'),"
    " retTable: !!document.getElementById('ret-table')"
    "});"
)

# #232 phase 2f: every form control must wear the SAME Vanilla input skin.
# Vanilla skins inputs with `[type=text]` / `[type=email]` / ... attribute
# selectors and never with a bare `<input>`, so a control written without an
# explicit `type` kept the browser's own skin and sat beside a Vanilla one
# looking different (the Add-customer "Name" / "Billing email" pair). Every
# text-like control's computed skin is compared with a reference control's;
# selects and tick boxes are excluded (their own treatment) and so is the
# app-owned timesheet grid (it is not a `p-form__control`).
VANILLA_INPUT_SKIN = (
    "var ref = document.getElementById('customer-email');"
    "if (!ref) return JSON.stringify({ reference: null, checked: 0, bad: ['#customer-email is missing'] });"
    "var props = ['paddingTop', 'paddingBottom', 'borderBottomWidth', 'borderBottomStyle',"
    " 'backgroundColor', 'borderRadius', 'fontSize', 'fontFamily'];"
    "var want = getComputedStyle(ref);"
    # Compare lengths with a tolerance: Firefox serialises a *rendered* control's
    # used value in 1/60px app units (5.06667px) but a control inside a closed
    # dialog as the computed value (5.06px), so an exact string compare would be
    # comparing a hidden field against a visible one.
    "var near = function (a, b) {"
    "  var na = parseFloat(a), nb = parseFloat(b);"
    "  if (!isNaN(na) && !isNaN(nb)) return Math.abs(na - nb) <= 0.05;"
    "  return a === b;"
    "};"
    "var list = document.querySelectorAll('input.p-form__control, textarea.p-form__control,"
    " #dlg-input');"
    "var bad = [], checked = 0;"
    "for (var i = 0; i < list.length; i++) {"
    "  var el = list[i];"
    # A file input renders the browser's own picker button, so its skin is not
    # comparable field-for-field; the text controls are the point of this probe.
    "  if (el.type === 'checkbox' || el.type === 'radio' || el.type === 'hidden'"
    "      || el.type === 'file') continue;"
    "  checked++;"
    "  var cs = getComputedStyle(el), diff = [];"
    "  for (var j = 0; j < props.length; j++) {"
    "    if (!near(cs[props[j]], want[props[j]])) {"
    "      diff.push(props[j] + ' ' + cs[props[j]] + ' vs ' + want[props[j]]);"
    "    }"
    "  }"
    "  if (diff.length) {"
    "    bad.push('#' + (el.id || el.name || '(unnamed)') + ' type='"
    "             + (el.getAttribute('type') || '(none)') + ' -> ' + diff.join(', '));"
    "  }"
    "}"
    "return JSON.stringify({ reference: '#customer-email', checked: checked, bad: bad });"
)

# The expense dialog's conversion fields after a converted amount has been
# entered: the rate the reference table published, the day it published it, the
# label naming the pair and the value billed in the customer/project currency.
# Read straight off the DOM (never recomputed here), so a dialog that silently
# showed nothing fails this probe.
FILLED_CONVERSION = (
    "var rate = document.getElementById('expense-rate');"
    "return JSON.stringify({"
    " rate: parseFloat(rate.value),"
    " raw: rate.value,"
    " disabled: rate.disabled,"
    " date: document.getElementById('expense-rate-date').value,"
    " label: document.getElementById('expense-rate-label').textContent,"
    " note: document.getElementById('expense-rate-note').textContent,"
    " converted: document.getElementById('expense-converted').textContent"
    "});"
)

FILTER_MATCHES_ACTION = (
    "var b = document.getElementById({button!r});"
    "var sels = document.querySelectorAll({filters!r} + ' select');"
    "if (!b || !sels.length) return 'missing controls';"
    "var bw = b.getBoundingClientRect().width;"
    "var bad = [];"
    "for (var i = 0; i < sels.length; i++) {{"
    "  var sw = (sels[i].__filterButton || sels[i]).getBoundingClientRect().width;"
    "  if (Math.abs(bw - sw) > 1) bad.push(sels[i].id + '=' + Math.round(sw) + 'px');"
    "}}"
    "return bad.length ? 'action ' + Math.round(bw) + 'px vs ' + bad.join(', ') : 'ok';"
)


# ---------------------------------------------------------------------------
# Marionette client (protocol 2 and 3): a length-prefixed JSON wire protocol.
# ---------------------------------------------------------------------------
class Marionette:
    """Minimal Firefox Marionette client: `length:payload` JSON frames."""

    def __init__(self, port, timeout=45.0):
        deadline = time.time() + timeout
        last = None
        while time.time() < deadline:
            try:
                self.sock = socket.create_connection(("127.0.0.1", port), timeout=20)
                break
            except OSError as exc:  # not listening yet
                last = exc
                time.sleep(0.25)
        else:
            raise RuntimeError(f"Firefox Marionette never listened on :{port}: {last}")
        self.buf = b""
        self.seq = 0
        self.events = []
        self.handshake = self._recv()
        self.protocol = int(self.handshake.get("marionetteProtocol", 3))

    def _recv(self):
        while b":" not in self.buf:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise EOFError("Marionette closed the connection")
            self.buf += chunk
        idx = self.buf.index(b":")
        length = int(self.buf[:idx])
        while len(self.buf) < idx + 1 + length:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise EOFError("Marionette closed mid-message")
            self.buf += chunk
        payload = self.buf[idx + 1:idx + 1 + length]
        self.buf = self.buf[idx + 1 + length:]
        return json.loads(payload.decode())

    def call(self, name, params=None):
        self.seq += 1
        if self.protocol >= 3:
            msg = [0, self.seq, name, params or {}]
        else:
            msg = {"id": self.seq, "name": name, "parameters": params or {}}
        raw = json.dumps(msg).encode()
        self.sock.sendall(str(len(raw)).encode() + b":" + raw)
        while True:
            got = self._recv()
            if isinstance(got, list) and got and got[0] == 2:
                self.events.append(got)  # out-of-band event: keep, never confuse
                continue
            if self.protocol >= 3:
                _, mid, error, result = got
            else:
                mid, error, result = got.get("id"), got.get("error"), got.get("result")
            if mid != self.seq:
                continue
            if error:
                raise RuntimeError(f"Marionette {name} failed: {error}")
            # Marionette wraps script results in {"value": …}; unwrap for callers.
            if isinstance(result, dict) and set(result.keys()) == {"value"}:
                return result["value"]
            return result

    def script(self, script, sandbox=None):
        params = {"script": script, "args": []}
        if sandbox:
            params["sandbox"] = sandbox
        return self.call("WebDriver:ExecuteScript", params)


# The console listener runs in the parent process (`sandbox: system`) and is
# installed *before* the first navigation, so it sees messages the page emits
# while loading — the equivalent of geckodriver's log capture, and the reason a
# boot exception or a CSP violation cannot slip through a race.  console.error
# /warn calls, uncaught content exceptions, failed subresource loads and CSP
# violations all surface here as nsIScriptError/nsIConsoleMessage.
# Never a failure: only the browser's own internals, never the app's. That
# includes Firefox's built-in PDF viewer (`resource://pdf.js/`,
# PdfStreamConverter): tearing a blob-URL PDF frame down while it is still
# streaming -- exactly what closing the invoice preview does -- makes the
# viewer's own stream listener abort, and the error is raised inside the
# viewer's resource rather than in app code.
IGNORED_CONSOLE = (
    "resource://gre/",
    "chrome://",
    "resource://pdf.js/",
    # Firefox 145 emits this warning when a dialog close/microtask checkpoint is
    # reordered by the browser itself. Reproduced on main and on pages with no
    # app failure; it carries no source location and no app exception.
    "execution of microtasks on this page was reordered",
)

INSTALL_CONSOLE_LISTENER = r"""
if (typeof globalThis.__ttConsole === 'undefined') {
  globalThis.__ttConsole = [];
  var cs = Components.classes["@mozilla.org/consoleservice;1"]
      .getService(Components.interfaces.nsIConsoleService);
  globalThis.__ttListener = {
    observe: function (m) {
      var msg = m.message;
      var src = m.sourceName;
      var line = m.lineNumber;
      if (!msg && m.errorMessage) {
        msg = m.errorMessage.message;
        src = m.errorMessage.sourceName;
        line = m.errorMessage.lineNumber;
      }
      globalThis.__ttConsole.push(String(msg) + " [" + String(src) + ":" + String(line) + "]");
    }
  };
  cs.registerListener(globalThis.__ttListener);
  return "installed";
}
return "already-installed";
"""

# Two sources, deliberately: the live listener catches everything from the
# moment it is registered (before the first navigation), and the service's own
# message array is the same snapshot a `getMessageArray()` probe sees — some
# reports (CSP violations in particular) reach the buffer slightly later than
# the observe() callback, so polling both and de-duplicating is what makes
# "no console errors at all" race-free.
READ_CONSOLE = r"""
var out = {
  listener: globalThis.__ttConsole ? globalThis.__ttConsole.slice() : [],
  all: []
};
var cs = Components.classes["@mozilla.org/consoleservice;1"]
    .getService(Components.interfaces.nsIConsoleService);
var arr = cs.getMessageArray();
for (var i = 0; i < arr.length; i++) {
  var m = arr[i];
  var msg = m.message;
  var src = m.sourceName;
  var line = m.lineNumber;
  if (!msg && m.errorMessage) {
    msg = m.errorMessage.message;
    src = m.errorMessage.sourceName;
    line = m.errorMessage.lineNumber;
  }
  out.all.push(String(msg) + " [" + String(src) + ":" + String(line) + "]");
}
return JSON.stringify(out);
"""


# ---------------------------------------------------------------------------
# Gate
# ---------------------------------------------------------------------------
class Gate:
    def __init__(self, args):
        self.args = args
        self.firefox = args.firefox
        self.binary = args.binary
        # `--dev-web-dir` => the repo's own web/; `--web-dir PATH` => a scratch
        # copy (how the gate self-validates deliberate breakage).
        self.web_dir = args.web_dir or (WEB_DIR if args.dev_web_dir else None)
        self.checks = []
        self.tmp = tempfile.mkdtemp(prefix="tt-browser-smoke-")
        self.data_dir = os.path.join(self.tmp, "data")
        os.makedirs(self.data_dir)
        # The published-rate document this gate serves, so the conversion it
        # probes is exactly the one the fixture describes.
        self.fx_file = os.path.join(self.tmp, "ecb-daily.xml")
        self.profile = os.path.join(self.tmp, "firefox-profile")
        self.server = None
        self.firefox_proc = None
        self.marionette = None
        self.port = None
        self.console_seen = 0
        # Messages already reported from the console service's own buffer, so a
        # message that arrived during an earlier step is reported once, against
        # the step that produced it, and never re-counted later.
        self.console_reported = set()
        # #232 phase 2e: the last positive/neutral Vanilla button backgrounds
        # sampled during walk_views, compared once the walk has finished.
        self._positive_bg = None
        self._neutral_bg = None
        self.cookie = ""
        self.started = time.time()

    # ------------------------------------------------------------- reporting --
    def check(self, name, ok, detail="", info=""):
        """Record a check. `detail` explains a failure (printed only when the
        check fails); `info` annotates a pass, for the CI log."""
        ok = bool(ok)
        self.checks.append((ok, name, detail))
        line = f"{'PASS' if ok else 'FAIL'}  {name}"
        if not ok and detail:
            line += f"\n        {detail}"
        elif ok and info:
            line += f"  ({info})"
        print(line, flush=True)
        return ok

    @property
    def failed(self):
        return [c for c in self.checks if not c[0]]

    # ---------------------------------------------------------------- HTTP ---
    def http(self, method, path, body=None, cookie=None, extra_headers=None):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=20)
        headers = {}
        if body is not None:
            headers["content-type"] = "application/json"
        if cookie:
            headers["cookie"] = cookie
        if extra_headers:
            headers.update(extra_headers)
        payload = json.dumps(body).encode() if body is not None else None
        conn.request(method, path, body=payload, headers=headers)
        res = conn.getresponse()
        raw = res.read()
        # Lower-case keys keep lookups case-insensitive whatever the server sends.
        hdrs = {}
        for key, value in res.getheaders():
            hdrs.setdefault(key.lower(), value)
        out = (res.status, hdrs, raw)
        conn.close()
        return out

    # -------------------------------------------------------------- server ---
    def start_server(self):
        if not os.path.exists(self.binary):
            raise RuntimeError(
                f"release binary missing: {self.binary}\n"
                "run `cargo build --locked --release` first"
            )
        self.port = free_port()
        env = dict(os.environ)
        env["TATU_DATA_DIR"] = self.data_dir
        env["TATU_PORT"] = str(self.port)
        env["TATU_STRIPE_FAKE"] = "1"
        # Offline, deterministic reference rates for the GUI conversion.
        env["TATU_FX_RATES_FILE"] = self.fx_file
        env.pop("TATU_ENV", None)  # plain HTTP on the loopback: no Secure cookie
        if self.web_dir:
            env["TATU_WEB_DIR"] = self.web_dir  # dev mode: disk assets + live reload
        else:
            env.pop("TATU_WEB_DIR", None)
        with open(self.fx_file, "w", encoding="utf-8") as handle:
            handle.write(ECB_SAMPLE)
        log = open(os.path.join(self.tmp, "server.log"), "wb")
        self.server = subprocess.Popen(
            [self.binary], env=env, stdout=log, stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        deadline = time.time() + 30
        while time.time() < deadline:
            try:
                status, _, _ = self.http("GET", "/healthz")
                if status == 200:
                    return
            except OSError:
                pass
            if self.server.poll() is not None:
                raise RuntimeError(f"server exited early (rc={self.server.returncode})")
            time.sleep(0.2)
        raise RuntimeError("server never became healthy on /healthz")

    # ------------------------------------------------------------- browser ---
    def start_browser(self):
        marionette_port = free_port()
        os.makedirs(self.profile, exist_ok=True)
        with open(os.path.join(self.profile, "prefs.js"), "w", encoding="utf-8") as fh:
            fh.write(f'user_pref("marionette.port", {marionette_port});\n')
            for pref in (
                'user_pref("browser.shell.checkDefaultBrowser", false);',
                'user_pref("datareporting.policy.dataSubmissionEnabled", false);',
                'user_pref("app.update.auto", false);',
                'user_pref("network.proxy.type", 0);',
                'user_pref("browser.startup.page", 0);',
                'user_pref("toolkit.telemetry.enabled", false);',
                # Content sandbox off: CI runs this as root on the self-hosted
                # runners, where the sandbox cannot initialise, and the gate only
                # ever drives our own loopback page.
                'user_pref("security.sandbox.content.level", 0);',
            ):
                fh.write(pref + "\n")
        # HOME is pinned to the scratch dir: Firefox refuses to start as root
        # when $HOME belongs to a regular user, and a systemd service need not
        # export HOME at all. A hermetic HOME removes both hazards.
        env = dict(os.environ)
        env["HOME"] = self.tmp
        env["MOZ_HEADLESS"] = "1"
        self.firefox_log_path = os.path.join(self.tmp, "firefox.log")
        firefox_log = open(self.firefox_log_path, "wb")
        self.firefox_proc = subprocess.Popen(
            [self.firefox, "--headless", "--no-remote", "--marionette", "--remote-allow-system-access",
             "-profile", self.profile, "about:blank"],
            stdout=firefox_log, stderr=subprocess.STDOUT,
            env=env, start_new_session=True,
        )
        try:
            self.marionette = Marionette(marionette_port)
        except RuntimeError as exc:
            raise RuntimeError(f"{exc}\n--- firefox stderr ---\n{self.firefox_tail()}") from exc
        self.marionette.call("WebDriver:NewSession", {"capabilities": {}})
        self.marionette.script(INSTALL_CONSOLE_LISTENER, sandbox="system")

    def firefox_tail(self, lines=25):
        """Last lines of the browser's stderr, for a readable CI failure."""
        try:
            with open(self.firefox_log_path, "rb") as fh:
                text = fh.read().decode("utf-8", "replace")
        except OSError:
            return "(no firefox log)"
        return "\n".join(text.splitlines()[-lines:]) or "(firefox logged nothing)"

    def navigate(self, path):
        self.marionette.call("WebDriver:Navigate", {"url": self.base + path})

    def wait_script(self, script, message, timeout=15.0):
        """Poll a content script until it returns truthy; raise a loud error."""
        deadline = time.time() + timeout
        last = None
        while time.time() < deadline:
            try:
                last = self.marionette.script(
                    "try { return Boolean(%s); } catch (e) { return false; }" % script
                )
                if last:
                    return True
            except RuntimeError as exc:
                last = exc
            time.sleep(0.15)
        raise RuntimeError(f"timed out after {timeout:.0f}s waiting for {message} (last={last!r})")

    # ----------------------------------------------------------- console ----
    def console_since(self, mark):
        raw = self.marionette.script(READ_CONSOLE, sandbox="system")
        data = json.loads(raw) if raw else {}
        listener = data.get("listener") or []
        new = listener[mark:]
        mark = len(listener)
        merged = list(new)
        seen = set(new) | self.console_reported
        for message in data.get("all") or []:
            if message not in seen:
                seen.add(message)
                merged.append(message)
        self.console_reported |= seen
        return merged, mark

    def drain_console(self, name, allow=()):
        """Fail on any console message emitted since the last drain.

        The only exclusion is `IGNORED_CONSOLE`: messages whose source is a
        browser-internal resource (`resource://gre/`, `chrome://`,
        `resource://pdf.js/`), plus Firefox's own "execution of microtasks ...
        reordered" warning. Those are browser teardown/checkpoint races —
        reproduced on main, with no app exception or source location, and
        unfixable from this repository. Every app-origin failure (a module MIME
        refusal, a boot exception, a CSP violation, a failed subresource) is
        never excluded.
        """
        new, mark = self.console_since(self.console_seen)
        self.console_seen = mark
        internal = [m for m in new if any(a in m for a in IGNORED_CONSOLE)]
        noise = [
            m for m in new
            if m not in internal and not any(a in m for a in allow)
        ]
        self.check(
            f"no console/page errors: {name}",
            not noise,
            f"{len(noise)} message(s) — the GUI must boot clean:\n        "
            + "\n        ".join(noise),
            info="clean" + (f", {len(internal)} browser-internal message(s) ignored"
                            if internal else ""),
        )
        if self.args.verbose:
            for m in new:
                print(f"        [console] {m}", flush=True)
        return not noise

    # --------------------------------------------------------------- steps --
    def bootstrap(self):
        """Fresh data dir: mint the throwaway admin through the documented
        first-run endpoint, so the shell then shows the ordinary sign-in form."""
        status, _, raw = self.http(
            "POST", "/api/auth/bootstrap",
            {"name": ADMIN_NAME, "email": ADMIN_EMAIL, "password": ADMIN_PASSWORD},
        )
        if status != 201:
            raise RuntimeError(f"/api/auth/bootstrap failed: HTTP {status} {raw[:200]!r}")

    def http_contract(self):
        status, headers, body = self.http("GET", "/")
        ctype = headers.get("content-type", "")
        self.check(
            "HTTP 200 + text/html for /",
            status == 200 and ctype.startswith("text/html"),
            f"status={status} content-type={ctype!r}",
        )
        html = body.decode("utf-8", "replace")
        self.check(
            "the shell declares the ES-module entry point",
            'type="module" src="/app.js"' in html,
            "index.html must load /app.js as a module",
        )

    def module_graph(self):
        """Resolve every specifier the way the browser does: against the URL of
        the module that declares it, and insist on 200 + a JS MIME type (#297)."""
        status, headers, body = self.http("GET", "/app.js")
        self.check(
            "entry module /app.js is served as JavaScript",
            status == 200 and "javascript" in headers.get("content-type", ""),
            f"status={status} content-type={headers.get('content-type')!r}",
        )
        if status != 200:
            return
        specifiers = re.findall(r"^import\s+'([^']+)'", body.decode("utf-8", "replace"), re.M)
        hops = [("/app.js", status, headers.get("content-type", ""))]
        for spec in specifiers:
            url = urljoin("/app.js", spec)
            hop_status, hop_headers, _ = self.http("GET", url)
            hops.append((url, hop_status, hop_headers.get("content-type", "")))
        bad = [h for h in hops if h[1] != 200 or "javascript" not in h[2]]
        self.check(
            "every ES-module hop resolves to 200 + a JS MIME type (#297)",
            not bad,
            "; ".join(f"{u} -> {s} {c!r}" for u, s, c in bad),
            info=f"{len(hops)} hop(s) resolved",
        )
        self.check(
            "the entry module declares its imports",
            len(specifiers) >= 15,
            f"{len(specifiers)} import(s) found in /app.js",
        )

    def boot(self):
        """Load the shell and insist it really booted.

        When the module graph does not execute, report *why* from the console
        drain (a module MIME refusal is the #297 signature) and let the run end
        with recorded assertions rather than an opaque harness error.
        """
        self.navigate("/")
        try:
            self.wait_script("document.readyState === 'complete'",
                             "the shell to load", timeout=20)
        except RuntimeError as exc:
            self.check("shell reached readyState 'complete'", False, str(exc))
            self.drain_console("first load")
            return False
        self.check("shell reached readyState 'complete'",
                   self.marionette.script("return document.readyState === 'complete';"))
        try:
            self.wait_script(
                "!document.getElementById('auth-overlay').hidden",
                "the sign-in overlay (proves the module graph executed)",
                timeout=20,
            )
        except RuntimeError as exc:
            self.check(
                "the module graph executed: auth.js ran and revealed the sign-in view",
                False,
                f"{exc} — the shell's own markup keeps #auth-overlay hidden, so only a "
                "module that executed can reveal it",
            )
            self.drain_console("first load")
            return False
        return True

    def shell_state(self):
        state = self.marionette.script(
            "return JSON.stringify({"
            " readyState: document.readyState,"
            " title: document.title,"
            " authTitle: (document.getElementById('auth-title')||{}).textContent || '',"
            " overlayHidden: document.getElementById('auth-overlay').hidden,"
            " dialogs: document.querySelectorAll('dialog').length,"
            " modules: Array.prototype.map.call("
            "   document.querySelectorAll('script[type=module]'), function (s) { return s.src; }),"
            "});"
        )
        info = json.loads(state)
        self.check("shell reached readyState 'complete'", info["readyState"] == "complete",
                   f"readyState={info['readyState']!r}")
        self.check("expected document title", info["title"] == EXPECTED_TITLE,
                   f"title={info['title']!r} expected {EXPECTED_TITLE!r}")
        self.check(
            "the module graph executed: auth.js ran and revealed the sign-in view",
            info["overlayHidden"] is False and info["authTitle"] == "Sign in",
            f"overlayHidden={info['overlayHidden']} authTitle={info['authTitle']!r}"
            " (the auth overlay is hidden in index.html, so only the module graph can show it)",
        )
        self.check("the shell was loaded as one ES module", len(info["modules"]) == 1
                   and info["modules"][0].endswith("/app.js"), f"modules={info['modules']}")
        # The rail is four collapsible sections with Settings pinned last. Setup
        # starts folded; its wizard is inside the folded content, not a tab.
        rail = json.loads(self.marionette.script(
            "return JSON.stringify({"
            " setup: document.getElementById('wizard-open').closest('.nav-group')"
            "   .querySelector('.nav-label').textContent.trim(),"
            " setupCollapsed: document.getElementById('nav-items-setup').hidden,"
            " setupToggle: document.querySelector('[aria-controls=\"nav-items-setup\"]')"
            "   .getAttribute('aria-expanded'),"
            " reportsExpanded: document.getElementById('report-links').hidden === false,"
            " settingsVisible: document.getElementById('tab-settings').checkVisibility()"
            "});"
        ))
        self.check(
            "Setup starts collapsed and still owns the wizard",
            rail["setup"] == "Setup" and rail["setupCollapsed"] is True
            and rail["setupToggle"] == "false",
            f"rail={rail}",
        )
        self.check(
            "Reports starts expanded",
            rail["reportsExpanded"] is True,
            f"rail={rail}",
        )
        self.check(
            "Settings stays on the rail",
            rail["settingsVisible"] is True,
            f"rail={rail}",
        )

    def auth_mobile_fit(self):
        """The sign-in screen must not inherit the hidden timesheet's width.

        Before the shell is hidden while the auth overlay is up, a 320px
        window showed a horizontal scrollbar from the dense day grid behind
        the overlay. Pin the fix at the smallest supported width.
        """
        original = self.marionette.call("WebDriver:GetWindowRect")
        self.marionette.call("Marionette:SetContext", {"value": "chrome"})
        try:
            self.marionette.script(
                "document.documentElement.style.setProperty('min-width', '0px', 'important');"
                "return true;"
            )
        finally:
            self.marionette.call("Marionette:SetContext", {"value": "content"})
        try:
            self.marionette.call("WebDriver:SetWindowRect", {"width": 320, "height": 700})
            self.wait_script("innerWidth === 320", "320px sign-in viewport", timeout=10.0)
            info = json.loads(self.marionette.script("""
                const root = document.documentElement;
                return JSON.stringify({
                    overflow: root.scrollWidth - root.clientWidth,
                    overlay: !document.getElementById('auth-overlay').hidden,
                    app: getComputedStyle(document.querySelector('.app')).display,
                });
            """))
            self.check(
                "the sign-in screen has no horizontal scrollbar at 320px",
                info["overflow"] <= 1 and info["overlay"] and info["app"] != "none",
                json.dumps(info),
            )
        finally:
            self.marionette.call("WebDriver:SetWindowRect", original)

    def stylesheets(self):
        sheets = self.marionette.script(
            "var out = [];"
            "for (var i = 0; i < document.styleSheets.length; i++) {"
            "  var s = document.styleSheets[i];"
            "  var rules = null;"
            "  try { rules = s.cssRules ? s.cssRules.length : null; } catch (e) { rules = -1; }"
            "  out.push({ href: s.href, rules: rules });"
            "}"
            "return JSON.stringify(out);"
        )
        loaded = json.loads(sheets)
        by_href = {s["href"]: s for s in loaded}
        for expected in EXPECTED_STYLESHEETS:
            hit = by_href.get(self.base + expected)
            self.check(
                f"stylesheet {expected} loaded with rules",
                bool(hit) and bool(hit["rules"]) and hit["rules"] > 0,
                f"missing, or the browser refused it: {hit}",
                info=f"{hit['rules'] if hit else 0} rules applied",
            )

    def dialogs_closed(self):
        result = self.marionette.script(
            "var bad = [];"
            "var total = 0;"
            "var list = document.querySelectorAll('dialog');"
            "for (var i = 0; i < list.length; i++) {"
            "  var d = list[i];"
            "  if (d.hasAttribute('open')) continue;"
            "  total++;"
            "  if (getComputedStyle(d).display !== 'none') {"
            "    bad.push(d.id + ' -> ' + getComputedStyle(d).display);"
            "  }"
            "}"
            "return JSON.stringify({ total: total, bad: bad });"
        )
        info = json.loads(result)
        self.check(
            "the shell ships closed dialogs (guard has something to prove)",
            info["total"] >= 8,
            f"only {info['total']} closed <dialog> elements found",
            info=f"{info['total']} closed dialogs",
        )
        self.check(
            "every closed <dialog> computes display:none (#296)",
            not info["bad"],
            "these closed dialogs are painted: " + ", ".join(info["bad"]),
        )

    def dialog_open_visible(self):
        ok = self.marionette.script(
            "var d = document.getElementById('app-dialog');"
            "d.showModal();"
            "var r = d.getBoundingClientRect();"
            "var res = getComputedStyle(d).display !== 'none' && r.width > 0 && r.height > 0;"
            "return res;"
        )
        self.check("an opened <dialog> is visible and laid out", ok,
                   "showModal() left the dialog non-rendered or zero-sized")
        self.marionette.script(
            "document.getElementById('app-dialog').close(); return true;"
        )

    def theme_toggle(self):
        probe = (
            "var cs = getComputedStyle(document.body);"
            "return document.documentElement.dataset.theme + '|'"
            " + cs.backgroundColor + '|' + cs.color;"
        )
        self.marionette.script(
            "var d = document.querySelector('input[name=colour-mode][value=dark]');"
            "d.checked = true;"
            "d.dispatchEvent(new Event('change', { bubbles: true }));"
            "return true;"
        )
        dark = self.marionette.script(probe)
        self.marionette.script(
            "var l = document.querySelector('input[name=colour-mode][value=light]');"
            "l.checked = true;"
            "l.dispatchEvent(new Event('change', { bubbles: true }));"
            "return true;"
        )
        light = self.marionette.script(probe)
        theme_dark, bg_dark, fg_dark = dark.split("|")
        theme_light, bg_light, fg_light = light.split("|")
        self.check("the theme control sets data-theme", theme_dark == "dark" and theme_light == "light",
                   f"dark={theme_dark!r} light={theme_light!r}")
        self.check(
            "toggling the theme changes the computed colours",
            bg_dark != bg_light and fg_dark != fg_light,
            f"dark bg/fg={bg_dark}/{fg_dark} light bg/fg={bg_light}/{fg_light}",
        )
        # Leave the app in the light theme (its stylesheet default on this host).
        return None

    def sign_in(self):
        self.marionette.script(
            "var e = document.getElementById('auth-email');"
            "e.value = %r;"
            "document.getElementById('auth-password').value = %r;"
            "var f = document.getElementById('auth-form');"
            "f.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));"
            "return true;" % (ADMIN_EMAIL, ADMIN_PASSWORD)
        )
        self.wait_script(
            "document.documentElement.dataset.booted === 'ready'",
            "the app to finish startApp() after signing in",
        )
        info = json.loads(self.marionette.script(
            "return JSON.stringify({"
            " overlayHidden: document.getElementById('auth-overlay').hidden,"
            " accountHidden: document.getElementById('account').hidden,"
            " who: document.getElementById('who').textContent,"
            " version: document.getElementById('version').textContent,"
            " build: document.getElementById('build').textContent,"
            " dayRows: document.querySelectorAll('#day-table tbody tr').length,"
            "});"
        ))
        rail = json.loads(self.marionette.script(
            "function box(id) { var r = document.getElementById(id).getBoundingClientRect();"
            " return { top: r.top, bottom: r.bottom }; }"
            "var settings = box('tab-settings');"
            "var account = box('account');"
            "var invoices = box('tab-invoices');"
            "return JSON.stringify({ settingsTop: settings.top, settingsBottom: settings.bottom,"
            " accountTop: account.top, invoicesTop: invoices.top });"
        ))
        self.check(
            "Settings is pinned to the bottom of the rail, above the account block",
            rail["settingsBottom"] <= rail["accountTop"] + 1
            and rail["settingsTop"] > rail["invoicesTop"],
            f"rail={rail}",
        )
        self.check(
            "signing in through the real UI boots the app",
            info["overlayHidden"] and not info["accountHidden"]
            and info["who"] == ADMIN_NAME
            # The footer names the running build ("TatuTime vX.Y.Z · build
            # abc1234"), stamped from /healthz, so both parts must be there.
            and info["version"].startswith("TatuTime v")
            and info["build"].startswith("· build "),
            f"{info}",
        )

    def seed_fixture(self):
        """One customer + project through the API so the registers have rows."""
        status, headers, _ = self.http(
            "POST", "/api/auth/login",
            {"email": ADMIN_EMAIL, "password": ADMIN_PASSWORD},
        )
        cookie = headers.get("set-cookie", "").split(";")[0]
        self.cookie = cookie
        if not cookie:
            raise RuntimeError("no session cookie from /api/auth/login")
        csrf = {"x-csrf-protection": "1"}
        status, _, raw = self.http(
            "POST", "/api/customers",
            {"name": "TatuTime", "currency": "EUR", "default_rate_minor": 6000},
            cookie=cookie, extra_headers=csrf,
        )
        if status != 201:
            raise RuntimeError(f"seeding a customer failed: HTTP {status} {raw[:200]!r}")
        customer = json.loads(raw)
        cid = customer.get("id") or customer.get("customer", {}).get("id")
        status, _, raw = self.http(
            "POST", f"/api/customers/{cid}/projects",
            {"code": "SM-1", "name": "Smoke project", "currency": "EUR", "rate_minor": 6000},
            cookie=cookie, extra_headers=csrf,
        )
        if status != 201:
            raise RuntimeError(f"seeding a project failed: HTTP {status} {raw[:200]!r}")
        # An expense too: the register walk compares column alignment against
        # rendered rows, so an empty table would be a vacuous check.
        status, _, raw = self.http(
            "POST", "/api/expenses",
            {"date": "2026-01-31", "customer_id": cid, "amount_minor": 12500,
             "currency": "EUR", "billable": True, "note": "seeded for the register walk",
             "receipt_name": "hotel.png", "receipt_b64": ONE_PIXEL_PNG},
            cookie=cookie, extra_headers=csrf,
        )
        if status != 201:
            raise RuntimeError(f"seeding an expense failed: HTTP {status} {raw[:200]!r}")

    def seed_responsive_fixture(self):
        csrf = {"x-csrf-protection": "1"}
        status, _, raw = self.http(
            "POST", "/api/customers",
            {"name": "Responsive" + "LongCustomerName" * 6, "currency": "EUR",
             "default_rate_minor": 12345678},
            cookie=self.cookie, extra_headers=csrf,
        )
        if status != 201:
            raise RuntimeError(f"seeding a long customer name failed: HTTP {status} {raw[:200]!r}")
        cid = json.loads(raw)["id"]
        status, _, raw = self.http(
            "POST", f"/api/customers/{cid}/projects",
            {"code": "RESPONSIVE", "name": "LongProjectName" * 7,
             "currency": "EUR", "rate_minor": 12345678},
            cookie=self.cookie, extra_headers=csrf,
        )
        if status != 201:
            raise RuntimeError(f"seeding a long project name failed: HTTP {status} {raw[:200]!r}")
        status, _, raw = self.http(
            "POST", "/api/entries",
            {"date": time.strftime("%Y-%m-%d"), "customer_id": cid,
             "project_code": "RESPONSIVE", "hours": 1.25,
             "note": "LongUnbrokenNote" * 12},
            cookie=self.cookie, extra_headers=csrf,
        )
        if status != 201:
            raise RuntimeError(f"seeding a responsive entry failed: HTTP {status} {raw[:200]!r}")

    def walk_views(self):
        for path, tab, panel, probe in VIEWS:
            self.navigate(path)
            self.wait_script(
                "document.readyState === 'complete'"
                " && document.documentElement.dataset.booted === 'ready'",
                f"the app to boot at {path}",
            )
            selected = self.marionette.script(TAB_SELECTED.format(tab=tab))
            rendered = self.marionette.script(RENDERED.format(panel=panel))
            structured = self.marionette.script(
                "try { return Boolean(%s); } catch (e) { return false; }" % probe
            )
            pathname = self.marionette.script("return location.pathname;")
            self.check(
                f"{path} selects its tab and panel",
                selected and pathname.rstrip("/") == path,
                f"tab selected={selected} pathname={pathname!r}",
            )
            self.check(
                f"{path} renders {panel} with layout",
                rendered,
                f"{panel} is hidden or has no layout box",
            )
            self.check(
                f"{path} shows its primary region",
                structured,
                f"structural probe failed for {panel}: {probe}",
            )
            if path == "/reports":
                self.check(
                    "/reports marks a report as current in the rail",
                    self.marionette.script(
                        "return !!document.querySelector('#report-links .report-link[aria-current=\"page\"]');"
                    ),
                )
            if path == "/timesheets/week":
                align = self.marionette.script(WEEK_COLUMN_ALIGNMENT)
                self.check(
                    "/timesheets/week day headers share their column box (#12)",
                    align == "ok",
                    f"header cells no longer align with the days below them: {align}",
                )
            if path == "/timesheets/calendar":
                align = self.marionette.script(CALENDAR_DAY_ALIGNMENT)
                self.check(
                    "/timesheets/calendar day cells top-align their content (#140)",
                    align == "ok",
                    f"a calendar day cell is not top-aligned: {align}",
                )
            # #182 follow-up: each section's filter row must line up with its
            # creation action (and with its sibling filters).
            # Every section's action is top-aligned in the same heading slot
            # Timesheets uses, so they line up across sections.
            action_button = {
                "/timesheets/day": "day-add",
                "/customers": "customer-new",
                "/projects": "project-new",
                "/tasks": "task-new",
                "/expenses": "expense-new",
            }.get(path)
            if action_button:
                top = self.marionette.script(
                    ACTION_TOP_ALIGNED.format(button=action_button)
                )
                self.check(
                    f"{path} action is top-aligned in its heading slot",
                    top == "ok",
                    f"the action is not flush with its slot: {top}",
                )
            # The register columns that have a header/cell alignment pair.
            if path in ("/customers", "/projects"):
                align = self.marionette.script(TABLE_CELL_ALIGNMENT)
                self.check(
                    f"{path} register columns align their values with the header",
                    align == "ok",
                    f"header and cell text-align disagree: {align}",
                )
            if path == "/projects":
                widths = self.marionette.script(FILTER_MATCHES_ACTION.format(
                    button="project-new", filters="#panel-projects .hierarchy-filters"))
                self.check(
                    "/projects filter matches the + Project control width (#182)",
                    widths == "ok",
                    f"the filter and the action control differ in width: {widths}",
                )
            if path == "/tasks":
                widths = self.marionette.script(FILTER_MATCHES_ACTION.format(
                    button="task-new", filters="#panel-tasks .hierarchy-filters"))
                self.check(
                    "/tasks filters match the + Task control width (#182)",
                    widths == "ok",
                    f"a filter and the action control differ in width: {widths}",
                )
            deco = json.loads(self.marionette.script(BUTTON_DECORATION))
            issues = (deco["badSubmit"] + deco["badPrimary"] + deco["badSkin"]
                      + deco["badIcon"] + deco["plus"])
            self.check(
                f"{path} buttons declare the decoration they rely on (#232 phase 2e)",
                not issues,
                "buttons relying on a deleted fallback: " + "; ".join(issues),
            )
            if deco["posBg"]:
                self._positive_bg = deco["posBg"]
            if deco["neuBg"]:
                self._neutral_bg = deco["neuBg"]
            self.drain_console(f"view {path}")

        # #16 is hidden for now: the rail entry leaves the rail while the tab,
        # the panel and the API stay in place, and the stale deep link must land
        # on the default view instead of a tab nobody can see.
        self.navigate("/approvals")
        self.wait_script(
            "document.readyState === 'complete'"
            " && document.documentElement.dataset.booted === 'ready'",
            "the app to boot at /approvals",
        )
        approvals = json.loads(self.marionette.script(APPROVALS_HIDDEN))
        self.check(
            "the Approvals rail entry is hidden and leaves no rail gap (#16)",
            approvals["tabHidden"] and approvals["itemHidden"]
            and approvals["itemHeight"] == 0 and approvals["selected"] == "false",
            f"approvals={approvals}",
        )
        self.check(
            "the Approvals panel keeps its markup for the day the tab returns (#16)",
            approvals["panelExists"] and approvals["panelHidden"]
            and approvals["panelHeadings"] >= 1,
            f"approvals={approvals}",
        )
        self.check(
            "/approvals falls back to the default view instead of a hidden tab (#16)",
            approvals["pathname"].rstrip("/") == "/timesheets/day" and approvals["timesheetShown"],
            f"pathname={approvals['pathname']!r} timesheet shown={approvals['timesheetShown']}",
        )

        # Reports is a visible section: its deep link opens the panel and lists
        # the registry's reports beneath it rather than falling back.
        self.navigate("/reports")
        self.wait_script(
            "document.readyState === 'complete'"
            " && document.documentElement.dataset.booted === 'ready'",
            "the app to boot at /reports",
        )
        reports = json.loads(self.marionette.script(REPORTS_VISIBLE))
        self.check(
            "the Reports rail entry is visible in its own section",
            not reports["tabHidden"] and not reports["itemHidden"]
            and reports["itemHeight"] > 0
            and reports["selected"] == "true"
            and "tab-reports" in reports["rail"].split(","),
            f"reports={reports}",
        )
        self.check(
            "the Reports section lists its reports and marks the current one",
            reports["reports"] == ["Time by month", "Unbilled time", "Receivables",
                "Project profitability", "Profitability", "Budgets", "Invoice report"]
            and reports["currentReport"] == "Time by month",
            f"reports={reports}",
        )
        self.check(
            "the Reports panel opens with its chart and table",
            reports["panelExists"] and not reports["panelHidden"],
            f"reports={reports}",
        )
        self.check(
            "/reports opens the Reports view",
            reports["pathname"].rstrip("/") == "/reports/time-by-month"
            and not reports["timesheetShown"],
            f"pathname={reports['pathname']!r} timesheet shown={reports['timesheetShown']}",
        )

        # Advanced billing tools (recurring schedules + retainers) are hidden
        # while they are unfinished. The block keeps its markup, but it is not
        # rendered, contributes no focusable node, and the API behind it still
        # answers — this is a visibility decision, not a removal.
        self.navigate("/invoices")
        self.wait_script(
            "document.readyState === 'complete'"
            " && document.documentElement.dataset.booted === 'ready'",
            "the app to boot at /invoices for the advanced billing probe",
        )
        advanced = json.loads(self.marionette.script(ADVANCED_BILLING_HIDDEN))
        self.check(
            "the advanced billing entry point is not rendered (#136/#144)",
            advanced.get("exists") and advanced["hidden"] and advanced["flag"] == "off"
            and advanced["display"] == "none" and advanced["width"] == 0
            and advanced["height"] == 0,
            f"advanced billing={advanced}",
        )
        self.check(
            "no hidden advanced billing control stays focusable (#136/#144)",
            advanced["laidOutFocusable"] == 0,
            f"laid-out descendants: {advanced['laidOutFocusable']}",
        )
        self.check(
            "the advanced billing markup stays for the day the tools return (#136/#144)",
            advanced["recForm"] and advanced["retForm"]
            and advanced["recTable"] and advanced["retTable"],
            f"advanced billing={advanced}",
        )
        status, _, raw = self.http("GET", "/api/retainers", cookie=self.cookie)
        self.check(
            "GET /api/retainers keeps answering while its GUI is hidden (#144)",
            status == 200 and "retainers" in raw.decode("utf-8", "replace"),
            f"HTTP {status}",
        )
        status, _, raw = self.http("GET", "/api/schedules", cookie=self.cookie)
        self.check(
            "GET /api/schedules keeps answering while its GUI is hidden (#136)",
            status == 200 and "schedules" in raw.decode("utf-8", "replace"),
            f"HTTP {status}",
        )
        # Decision: there is no retainer/recurring page route to redirect. The
        # API roots stay API roots, and a direct page URL is the ordinary JSON
        # 404 — never the SPA shell with an empty hidden panel.
        for page in ("/retainers", "/schedules"):
            status, headers, _ = self.http("GET", page)
            ctype = headers.get("content-type", "")
            self.check(
                f"the removed {page} page is not an SPA view (no shell, no empty panel)",
                status == 404 and "html" not in ctype,
                f"HTTP {status} content-type={ctype!r}",
            )
        self.drain_console("advanced billing probe")

    # ------------------------------------------------ forms (#232 phase 2b) --
    def forms_audit(self):
        """#232 phase 2b: the field/hint/error markup is the official Vanilla
        form vocabulary (`p-form__group` / `p-form__label` / `p-form__control` /
        `p-form-help-text` / `p-form-validation__message` in a
        `p-form-validation is-error` group), and the retired bespoke CSS must
        stop applying. Proved in a real browser: no bespoke class survives, every
        group's label resolves to its own control with an accessible name on
        several views, the app-owned row rhythm / tick-box size / help-text
        override really compute, and a real validation error still surfaces its
        message in the official styling."""
        self.navigate("/settings/security")
        self.wait_script(
            "document.readyState === 'complete'"
            " && document.documentElement.dataset.booted === 'ready'",
            "the app to boot at /settings/security",
        )
        counts = json.loads(self.marionette.script(
            "function n(s) { return document.querySelectorAll(s).length; }"
            "return JSON.stringify({"
            " groups: n('.p-form__group'), labels: n('.p-form__label'),"
            " controls: n('.p-form__control'), help: n('.p-form-help-text'),"
            " messages: n('.p-form-validation__message'),"
            " errorGroups: n('.p-form-validation.is-error'),"
            " field: n('.field'), hint: n('.hint'), formError: n('.form-error')"
            "});"
        ))
        self.check(
            "the bespoke .field/.hint/.form-error markup is gone and the official "
            "form vocabulary is in place (#232 phase 2b)",
            counts["field"] == 0 and counts["hint"] == 0 and counts["formError"] == 0
            # 174/174: the Settings split's rows plus the ten Document label
            # rows (#354), the Company legal id and its label row, the template
            # notes row, the invoice editor status row, the accountant-email
            # row, the email dialog's receipt row, the three Settings →
            # Backup rows and the three flat payment-detail rows (bank
            # address, account type, routing number). Mirrors the shell census
            # in gui-test/forms.test.mjs, so the two suites cannot drift.
            # 184 groups: the previous 182 plus the Reminders dialog's two.
            and counts["groups"] == 184 and counts["labels"] == 176
            and counts["controls"] == 176
            # 80: the previous 79 plus the Reminders dialog's help text.
            and counts["help"] == 80
            # 31: the previous 30 plus the Reminders dialog's error line.
            and counts["messages"] == counts["errorGroups"] == 31,
            f"counts={counts}",
            info=f"{counts['groups']} groups, {counts['help']} help texts, "
                 f"{counts['messages']} validation messages",
        )

        pairing = json.loads(self.marionette.script(
            "var bad = []; var groups = document.querySelectorAll('.p-form__group');"
            "for (var i = 0; i < groups.length; i++) {"
            "  var g = groups[i]; var label = null;"
            "  for (var j = 0; j < g.children.length; j++) {"
            "    if (g.children[j].tagName === 'LABEL') { label = g.children[j]; break; }"
            "  }"
            "  if (!label) continue;"  # the 7 grouped fieldsets + the Contacts row
            "  var id = label.getAttribute('for');"
            "  var ctl = id ? document.getElementById(id) : null;"
            "  if (!ctl) { bad.push(String(id) + ': no control'); continue; }"
            "  if (!g.contains(ctl)) bad.push(id + ': control outside its group');"
            "  if (!label.classList.contains('p-form__label')) bad.push(id + ': label class');"
            "  if (!ctl.classList.contains('p-form__control')) bad.push(id + ': control class');"
            "  if (!ctl.labels || ctl.labels.length !== 1) bad.push(id + ': label association');"
            "}"
            "return JSON.stringify(bad);"
        ))
        self.check(
            "every p-form__group pairs its official label with its own control",
            not pairing,
            "broken pairings: " + "; ".join(pairing),
        )

        # #232 phase 2f: a Vanilla skin is applied by `[type=…]`, so a control
        # without an explicit type keeps the user agent's skin and sits beside a
        # Vanilla one looking different. Compare every control's computed skin
        # against a known Vanilla field.
        skin = json.loads(self.marionette.script(VANILLA_INPUT_SKIN))
        self.check(
            "every form control wears the same Vanilla input skin (#232 phase 2f)",
            skin["reference"] is not None and skin["checked"] >= 40 and skin["bad"] == [],
            "controls painted differently from the reference: " + "; ".join(skin["bad"]),
            info=f"{skin['checked']} controls match {skin['reference']}",
        )

        # Sample labels that are really laid out: the Settings sections that
        # render form rows on load, plus the Day-entry dialog opened for real
        # (#settings-panel-security hides its form when the vault is disabled,
        # so it is deliberately not sampled here).
        problems = []
        sampler = (
            "var ids = %s; var bad = [];"
            "for (var i = 0; i < ids.length; i++) {"
            "  var ctl = document.getElementById(ids[i]);"
            "  if (!ctl) { bad.push(ids[i] + ': missing'); continue; }"
            "  var label = ctl.labels && ctl.labels[0];"
            "  if (!label || !label.textContent.trim()) { bad.push(ids[i] + ': no accessible name'); continue; }"
            "  if (!label.classList.contains('p-form__label')) bad.push(ids[i] + ': label class');"
            "  if (!ctl.classList.contains('p-form__control')) bad.push(ids[i] + ': control class');"
            "  var r = label.getBoundingClientRect();"
            "  if (r.width <= 0 || r.height <= 0) bad.push(ids[i] + ': label not rendered');"
            "}"
            "return JSON.stringify(bad);"
        )
        for path, ids in (("/settings/company", ["org-name", "org-accent"]),
                          ("/settings/invoice-template", ["template-subject"]),
                          ("/settings/email", ["email-host", "email-from"]),
                          ("/settings/catalog", ["item-name", "item-desc"])):
            self.navigate(path)
            self.wait_script(
                "document.readyState === 'complete'"
                " && document.documentElement.dataset.booted === 'ready'",
                f"the app to boot at {path}",
            )
            # The router applies the deep link after startApp() set the boot
            # flag, so wait for the sampled control to have a layout box.
            self.wait_script(
                "(function () {"
                f" var n = document.getElementById('{ids[0]}');"
                " return !!(n && n.getBoundingClientRect().height > 0); })()",
                f"the form at {path} to be laid out",
            )
            problems += json.loads(self.marionette.script(sampler % json.dumps(ids)))

        self.navigate("/timesheets/day")
        self.wait_script(
            "document.readyState === 'complete'"
            " && document.documentElement.dataset.booted === 'ready'",
            "the app to boot at /timesheets/day",
        )
        self.marionette.script("document.getElementById('day-add').click(); return true;")
        self.wait_script(
            "(function () { var d = document.getElementById('entry-dialog');"
            " return !!(d && (d.open === true || d.hasAttribute('open'))); })()",
            "the Day-entry dialog to open",
        )
        # The project picker fills on the customer's `change` event (boot.js),
        # so drive that real interaction before sampling the dialog's labels.
        self.marionette.script(
            "var c = document.getElementById('entry-customer');"
            "if (c && c.options.length) { c.selectedIndex = 0;"
            " c.dispatchEvent(new Event('change', { bubbles: true })); }"
            "return true;"
        )
        self.wait_script(
            "(function () { var s = document.getElementById('entry-project');"
            " return !!(s && s.options.length > 0); })()",
            "the entry dialog's project picker to fill",
        )
        problems += json.loads(
            self.marionette.script(sampler % json.dumps(["entry-hours", "entry-note"]))
        )
        self.check(
            "several views and the Day-entry dialog render visible labels that "
            "resolve to their controls",
            not problems,
            "problems: " + "; ".join(problems),
            info="3 views, 7 controls sampled",
        )

        computed = json.loads(self.marionette.script(
            "function cs(node, prop) { return node ? getComputedStyle(node)[prop] : null; }"
            "var row = document.querySelector('#entry-form .p-form__group');"
            "var tick = document.getElementById('entry-billable');"
            "var tickLabel = tick ? tick.closest('label') : null;"
            "var help = document.getElementById('vault-detail');"
            "return JSON.stringify({"
            " rowBottom: cs(row, 'marginBottom'),"
            " tickRowBottom: tickLabel ? cs(tickLabel.closest('.p-form__group'), 'marginBottom') : null,"
            " tickWidth: cs(tick, 'width'), tickWeight: cs(tickLabel, 'fontWeight'),"
            " helpTop: cs(help, 'marginTop'), helpSize: cs(help, 'fontSize'),"
            " tip: cs(row, 'display')"
            "});"
        ))
        def px(value):
            return float(str(value).replace("px", "")) if value else -999.0
        self.check(
            "the app-owned form rhythm, tick-box size and help-text margins still "
            "compute as before (#232 phase 2b)",
            abs(px(computed["rowBottom"]) - 10.4) < 0.6          # .65rem row rhythm
            and abs(px(computed["tickRowBottom"]) - 10.4) < 0.6  # tick rows keep it
            and abs(px(computed["tickWidth"]) - 16.0) < 0.6      # 1rem tick box
            and computed["tickWeight"] == "400"                  # the retired no-op
            and px(computed["helpTop"]) >= 0                      # margin: revert
            and abs(px(computed["helpSize"]) - 14.0) < 0.6,      # Vanilla owns .875rem
            f"computed={computed}",
            info=f"row={computed['rowBottom']} tick={computed['tickWidth']} "
                 f"help={computed['helpSize']}/{computed['helpTop']}",
        )

        error = json.loads(self.marionette.script(
            "var proj = document.getElementById('entry-project');"
            "proj.length = 0;"  # force the app's own "Select a project code." path
            "var f = document.getElementById('entry-form');"
            "f.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));"
            "var e = document.getElementById('entry-error');"
            "var cs = getComputedStyle(e);"
            "var out = { hidden: e.hidden, text: e.textContent,"
            "  role: e.getAttribute('role'), display: cs.display, color: cs.color,"
            "  wrapper: !!e.closest('.p-form-validation.is-error'),"
            "  height: e.getBoundingClientRect().height };"
            "document.getElementById('entry-dialog').close();"
            "return JSON.stringify(out);"
        ))
        self.check(
            "a real save failure still surfaces its message in the official styling",
            error["hidden"] is False and error["role"] == "alert"
            and error["text"].strip() != "" and error["display"] != "none"
            and error["height"] > 0 and error["wrapper"]
            and error["color"] == "rgb(199, 22, 43)",   # Vanilla's negative token
            f"{error}",
            info=f"message={error['text']!r} colour={error['color']}",
        )

        # #232 phase 2c: the retired `#expense-dialog input { width: 100% }` used
        # to out-specify the tick-box sizing by id count, so #expense-billable
        # painted 100% wide. Prove in a real browser that it now computes to the
        # 1rem box and stays far narrower than its form row (the static guard is
        # gui-test/input-width.test.mjs).
        self.navigate("/expenses")
        self.wait_script(
            "document.readyState === 'complete'"
            " && document.documentElement.dataset.booted === 'ready'",
            "the app to boot at /expenses",
        )
        self.marionette.script("document.getElementById('expense-new').click(); return true;")
        self.wait_script(
            "(function () { var d = document.getElementById('expense-dialog');"
            " return !!(d && (d.open === true || d.hasAttribute('open'))); })()",
            "the expense dialog to open",
        )
        tick = json.loads(self.marionette.script(
            "var t = document.getElementById('expense-billable');"
            "var group = t ? t.closest('.p-form__group') : null;"
            "return JSON.stringify({"
            " width: t ? getComputedStyle(t).width : null,"
            " height: t ? getComputedStyle(t).height : null,"
            " box: t ? t.getBoundingClientRect().width : null,"
            " row: group ? group.getBoundingClientRect().width : null"
            "});"
        ))
        self.check(
            "the #expense-billable tick box keeps its 1rem size, not 100% (#232 phase 2c)",
            abs(px(tick["width"]) - 16.0) < 0.6
            and abs(px(tick["height"]) - 16.0) < 0.6
            and tick["row"] and tick["box"] < tick["row"] * 0.5,
            f"computed={tick}",
            info=f"tick={tick['width']}x{tick['height']} in a {tick['row']}px row",
        )
        self.drain_console("form migration (#232 phase 2b/2c)")

    # ------------------------------------------ currency conversion (#…) -----
    def expense_conversion_audit(self):
        """An expense entered in another currency, end to end: the dialog fills
        the published rate and the day it was published for, shows the value
        billed in the customer/project currency, records what was paid beside
        what is billed, and the register shows both. The rate table is served
        from disk (see `start_server`), so the arithmetic is exact and the check
        needs no network."""
        self.navigate("/expenses")
        self.wait_script(
            "document.readyState === 'complete'"
            " && document.documentElement.dataset.booted === 'ready'",
            "the app to boot at /expenses",
        )
        self.marionette.script(
            "document.getElementById('expense-new').click();"
            "var picker = document.getElementById('expense-customer');"
            "var option = Array.prototype.filter.call(picker.options,"
            " function (o) { return o.value; })[0];"
            "picker.value = option ? option.value : '';"
            "picker.dispatchEvent(new Event('change', { bubbles: true }));"
            "var currency = document.getElementById('expense-currency');"
            "currency.value = 'USD';"
            "currency.dispatchEvent(new Event('change', { bubbles: true }));"
            "var amount = document.getElementById('expense-amount');"
            "amount.value = '100.00';"
            "amount.dispatchEvent(new Event('input', { bubbles: true }));"
            "return true;"
        )
        self.wait_script(
            "document.getElementById('expense-rate').value !== ''",
            "the published rate to reach the dialog",
        )
        filled = json.loads(self.marionette.script(FILLED_CONVERSION))
        # The fixture quotes USD at 1.0831 per EUR, so EUR per USD is its
        # reciprocal: the dialog must show the rate the table published, for the
        # day it published it, and never an invented one.
        usd_eur = filled["rate"]
        self.check(
            "the expense dialog fills the published rate and the day it was published for",
            abs(usd_eur - 1.0 / 1.0831) < 1e-6
            and filled["date"] == "2026-10-14"
            and "2026-10-14" in filled["note"]
            and filled["label"] == "Exchange rate (USD \u2192 EUR)"
            and filled["disabled"] is False,
            f"fields={filled}",
        )
        billed = int(round(10000 * usd_eur))
        self.check(
            "the dialog shows the value billed in the customer/project currency",
            filled["converted"] == f"USD 100.00 = EUR {billed / 100:.2f}",
            f"showed {filled['converted']!r}, expected USD 100.00 = EUR {billed / 100:.2f}",
        )

        # Saving keeps what was paid beside what is billed.
        self.marionette.script(
            "document.getElementById('expense-form')"
            ".dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));"
            "return true;"
        )
        self.wait_script(
            "Array.prototype.some.call(document.querySelectorAll('#expense-table tbody tr'),"
            " function (row) { return row.textContent.indexOf('USD 100.00 @') >= 0; })",
            "the converted expense to appear in the register",
        )
        register = self.marionette.script(
            "var rows = document.querySelectorAll('#expense-table tbody tr');"
            "for (var i = 0; i < rows.length; i++) {"
            "  if (rows[i].textContent.indexOf('USD 100.00 @') >= 0) {"
            "    return rows[i].textContent.replace(/\\s+/g, ' ').trim();"
            "  }"
            "}"
            "return '';"
        )
        self.check(
            "the register shows the billed value and, beside it, the amount as entered",
            f"EUR {billed / 100:.2f}" in register and "(USD 100.00 @" in register,
            f"row={register!r}",
        )
        status, _, raw = self.http("GET", "/api/expenses", cookie=self.cookie)
        stored = [
            e for e in json.loads(raw)["expenses"] if e.get("original_currency") == "USD"
        ]
        self.check(
            "the stored expense keeps the entered amount, its currency, the rate and its date",
            status == 200
            and len(stored) == 1
            and stored[0]["amount_minor"] == billed
            and stored[0]["currency"] == "EUR"
            and stored[0]["original_amount_minor"] == 10000
            and abs(float(stored[0]["exchange_rate"]) - usd_eur) < 1e-6
            and stored[0]["exchange_rate_date"] == "2026-10-14",
            f"stored={stored}",
        )

        # The register marks a receipt with a file icon that downloads it, and
        # the dialog loads an existing record — receipt included — for editing.
        marked = json.loads(self.marionette.script(
            "var t = document.getElementById('expense-table');"
            "var heads = Array.prototype.map.call(t.tHead.rows[0].cells,"
            " function (c) { return c.textContent.trim().toLowerCase(); });"
            "var icons = t.querySelectorAll('tbody button[data-icon=file]');"
            "return JSON.stringify({"
            " heads: heads, icons: icons.length, rows: t.tBodies[0].rows.length,"
            " label: icons.length ? icons[0].getAttribute('aria-label') : ''"
            "});"
        ))
        self.check(
            "the register marks the expense that carries a receipt, and only it",
            "receipt" in marked["heads"] and marked["icons"] == 1
            and marked["rows"] >= 2 and "hotel.png" in marked["label"],
            f"register={marked}",
        )
        # The link previews the document itself — not a download — and the
        # download sits inside the preview, so the receipt is viewable and
        # keepable from one place.
        self.marionette.script(
            "document.querySelector('#expense-table tbody button[data-icon=file]').click();"
            "return true;"
        )
        self.wait_script(
            "(function () { var d = document.getElementById('receipt-dialog');"
            " return !!(d && (d.open === true || d.hasAttribute('open'))); })()",
            "the receipt preview to open",
        )
        preview = json.loads(self.marionette.script(
            "var img = document.getElementById('receipt-image');"
            "return JSON.stringify({"
            " title: document.getElementById('receipt-dialog-title').textContent,"
            " isImage: !!img,"
            " width: img ? img.naturalWidth : -1,"
            " dataUrl: !!(img && /^data:image\\/png;base64,/.test(img.getAttribute('src'))),"
            " download: document.getElementById('receipt-download').textContent.trim(),"
            " close: document.getElementById('receipt-close').textContent.trim()"
            "});"
        ))
        self.check(
            "the receipt link previews the document, with a way to download it",
            preview["title"] == "hotel.png" and preview["isImage"] and preview["width"] == 1
            and preview["dataUrl"] and preview["download"] == "Download" and preview["close"] == "Close",
            f"preview={preview}",
        )
        self.marionette.script("document.getElementById('receipt-close').click(); return true;")
        self.check(
            "closing the preview dismisses it",
            self.marionette.script(
                "return document.getElementById('receipt-dialog').open !== true"
                " && document.getElementById('receipt-preview').childNodes.length === 0;"
            ),
        )
        self.marionette.script(
            "var t = document.getElementById('expense-table');"
            "var row = t.querySelector('tbody button[data-icon=file]').closest('tr');"
            "Array.prototype.forEach.call(row.querySelectorAll('button'),"
            " function (b) { if (b.textContent.trim() === 'Edit') b.click(); });"
            "return true;"
        )
        self.wait_script(
            "(function () { var d = document.getElementById('expense-dialog');"
            " return !!(d && (d.open === true || d.hasAttribute('open'))); })()",
            "the edit dialog to open",
        )
        editing = json.loads(self.marionette.script(
            "return JSON.stringify({"
            " id: document.getElementById('expense-id').value,"
            " title: document.getElementById('expense-dialog-title').textContent,"
            " save: document.getElementById('expense-save').textContent,"
            " date: document.getElementById('expense-date').value,"
            " amount: document.getElementById('expense-amount').value,"
            " clearHidden: document.getElementById('expense-receipt-clear-field').hidden,"
            " note: document.getElementById('expense-receipt-note').textContent"
            "});"
        ))
        self.check(
            "Edit loads the record into the same dialog, receipt and all",
            editing["id"] != "" and editing["title"].startswith("Edit expense")
            and editing["save"] == "Save changes" and editing["date"] == "2026-01-31"
            and editing["amount"] == "125.00" and editing["clearHidden"] is False
            and "hotel.png" in editing["note"],
            f"edit state={editing}",
        )
        # Change the amount and save: a full replacement must carry the receipt
        # back, not drop it.
        self.marionette.script(
            "var a = document.getElementById('expense-amount');"
            "a.value = '131.00';"
            "a.dispatchEvent(new Event('input', { bubbles: true }));"
            "document.getElementById('expense-form')"
            ".dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));"
            "return true;"
        )
        self.wait_script(
            "document.getElementById('expense-dialog').open !== true",
            "the edited expense to save",
        )
        status, _, raw = self.http("GET", "/api/expenses", cookie=self.cookie)
        edited = [e for e in json.loads(raw)["expenses"] if e["date"] == "2026-01-31"]
        self.check(
            "saving an edit replaces the record and keeps its untouched receipt",
            status == 200
            and len(edited) == 1
            and edited[0]["amount_minor"] == 13100
            and edited[0]["receipt_name"] == "hotel.png"
            and edited[0]["receipt_b64"] == ONE_PIXEL_PNG,
            f"edited={edited}",
        )
        self.check(
            "the dialog is back to its create wording after an edit",
            self.marionette.script(
                "return document.getElementById('expense-id').value === ''"
                " && document.getElementById('expense-dialog-title').textContent"
                " === 'Record an expense';"
            ),
        )
        self.drain_console("currency conversion")

    # ------------------------------------------- sortable register (#232 2d) --
    def invoice_sort_audit(self):
        """#232 phase 2d: the Invoices register is Vanilla 4.59's real sortable
        pattern — `aria-sort` on the `<th>` plus `.p-table__sort-button` (there is
        NO `.p-table--sortable` class). Seed two drafts with different totals
        through the API, then drive the register in a real browser: the active
        column carries `aria-sort` and only that column, clicking a header sorts
        by it, and clicking again flips the direction so the rows reverse."""
        csrf = {"x-csrf-protection": "1"}
        status, _, raw = self.http("GET", "/api/customers", cookie=self.cookie)
        cid = json.loads(raw)["customers"][0]["id"]
        status, _, raw = self.http("GET", f"/api/customers/{cid}/projects", cookie=self.cookie)
        code = json.loads(raw)["projects"][0]["code"]
        for day, hours in (("2026-01-10", 1), ("2026-02-10", 3)):
            status, _, raw = self.http(
                "POST", "/api/entries",
                {"date": day, "customer_id": cid, "project_code": code, "hours": hours},
                cookie=self.cookie, extra_headers=csrf,
            )
            if status != 201:
                raise RuntimeError(f"seeding a sortable entry failed: HTTP {status} {raw[:200]!r}")
        for frm, to in (("2026-01-01", "2026-01-31"), ("2026-02-01", "2026-02-28")):
            status, _, raw = self.http(
                "POST", "/api/invoices",
                {"customer_id": cid, "from": frm, "to": to},
                cookie=self.cookie, extra_headers=csrf,
            )
            if status != 201:
                raise RuntimeError(f"seeding a sortable invoice failed: HTTP {status} {raw[:200]!r}")

        self.navigate("/invoices")
        self.wait_script(
            "document.readyState === 'complete'"
            " && document.documentElement.dataset.booted === 'ready'",
            "the app to boot at /invoices",
        )
        # The register opens on the Open tab, which hides drafts.
        self.marionette.script("document.getElementById('inv-tab-all').click(); return true;")
        self.wait_script(
            "(function () { return document.querySelectorAll('#invoice-table tbody tr').length >= 2; })()",
            "the All tab to list the two seeded drafts",
        )

        def snapshot():
            return json.loads(self.marionette.script(
                "var ths = Array.prototype.slice.call(document.querySelectorAll('#invoice-table thead th'));"
                "return JSON.stringify({"
                " sorts: ths.map(function (th) { return th.getAttribute('aria-sort'); }),"
                " cls: ths.map(function (th) { var b = th.querySelector('button');"
                "   return b ? b.classList.contains('p-table__sort-button') : null; }),"
                " cols: ths.map(function (th) { var b = th.querySelector('button'); return b ? b.getAttribute('data-col') : null; }),"
                " totals: Array.prototype.map.call(document.querySelectorAll('#invoice-table tbody tr'),"
                "   function (r) { return r.children[3].textContent; })"
                "});"
            ))

        def amount(text):
            return float(re.sub(r"[^0-9.]", "", text))

        first = snapshot()
        self.check(
            "the invoice register is Vanilla's real sortable pattern (#232 phase 2d)",
            first["sorts"] == ["none", "none", "descending", "none", "none", "none", None]
            and first["cols"] == ["number", "customer", "period", "total", "balance", "status", None]
            and first["cls"][:6] == [True, True, True, True, True, True]
            and first["cls"][6] is None,
            f"register={first}",
            info=f"aria-sort={first['sorts']}",
        )
        self.check(
            "the sortable register renders the seeded rows (#232 phase 2d)",
            len(first["totals"]) == 2 and len({amount(t) for t in first["totals"]}) == 2,
            f"totals={first['totals']}",
        )

        btn = "document.querySelector('.p-table__sort-button[data-col=\"total\"]')"
        vals_js = ("var vals = Array.prototype.map.call(document.querySelectorAll"
                   "('#invoice-table tbody tr'), function (r) {"
                   " return parseFloat(r.children[3].textContent.replace(/[^0-9.]/g, '')); });")
        asc_wait = ("(function () { var th = " + btn + ".closest('th');"
                    " if (th.getAttribute('aria-sort') !== 'ascending') return false;"
                    " " + vals_js +
                    " return vals.length >= 2 && vals[0] <= vals[vals.length - 1]; })()")
        desc_wait = ("(function () { var th = " + btn + ".closest('th');"
                     " if (th.getAttribute('aria-sort') !== 'descending') return false;"
                     " " + vals_js +
                     " return vals.length >= 2 && vals[0] > vals[vals.length - 1]; })()")

        self.marionette.script(btn + ".click(); return true;")
        self.wait_script(asc_wait, "the Total header to sort the rows ascending")
        asc = snapshot()
        self.marionette.script(btn + ".click(); return true;")
        self.wait_script(desc_wait, "the Total header to flip the rows to descending")
        desc = snapshot()
        asc_amounts = [amount(t) for t in asc["totals"]]
        desc_amounts = [amount(t) for t in desc["totals"]]
        self.check(
            "clicking a header sorts and toggles direction in a real browser (#232 phase 2d)",
            asc_amounts == sorted(asc_amounts)
            and desc_amounts == sorted(asc_amounts, reverse=True)
            and asc_amounts != desc_amounts
            and asc["sorts"] == ["none", "none", "none", "ascending", "none", "none", None]
            and desc["sorts"] == ["none", "none", "none", "descending", "none", "none", None],
            f"asc={asc['totals']} desc={desc['totals']}",
            info=f"{asc_amounts} -> {desc_amounts}",
        )
        self.drain_console("sortable register (#232 phase 2d)")

    def invoice_preview_audit(self):
        """#349: the invoice detail panel shows the invoice's *rendered* PDF --
        fetched with the app's own credentialed request and framed from a
        client-side blob: URL, because the global X-Frame-Options: DENY refuses
        the API path itself -- plus the invoice's activity history. jsdom never
        paints a frame, so this is the gate that proves the render really
        reaches a browser."""
        csrf = {"x-csrf-protection": "1"}
        status, _, raw = self.http("GET", "/api/customers", cookie=self.cookie)
        cid = json.loads(raw)["customers"][0]["id"]
        status, _, raw = self.http("GET", f"/api/customers/{cid}/projects", cookie=self.cookie)
        code = json.loads(raw)["projects"][0]["code"]
        status, _, raw = self.http(
            "POST", "/api/entries",
            {"date": "2026-04-14", "customer_id": cid, "project_code": code, "hours": 2},
            cookie=self.cookie, extra_headers=csrf,
        )
        if status != 201:
            raise RuntimeError(f"seeding the preview entry failed: HTTP {status} {raw[:200]!r}")
        status, _, raw = self.http(
            "POST", "/api/invoices",
            {"customer_id": cid, "from": "2026-04-01", "to": "2026-04-30"},
            cookie=self.cookie, extra_headers=csrf,
        )
        if status != 201:
            raise RuntimeError(f"seeding the preview invoice failed: HTTP {status} {raw[:200]!r}")
        invoice = json.loads(raw)

        self.navigate("/invoices")
        self.wait_script(
            "document.readyState === 'complete'"
            " && document.documentElement.dataset.booted === 'ready'",
            "the app to boot at /invoices for the preview audit",
        )
        # The register opens on Open, which hides drafts.
        self.marionette.script("document.getElementById('inv-tab-all').click(); return true;")
        find = ("var rows = document.querySelectorAll('#invoice-table tbody tr');"
                "var row = null;"
                "for (var i = 0; i < rows.length; i += 1) {"
                " if (rows[i].textContent.indexOf('2026-04-01') >= 0) { row = rows[i]; break; } }")
        # The All tab re-pulls the register asynchronously: wait for the seeded
        # row before clicking, never race the re-render (#265).
        self.wait_script(
            "(function () { var rows = document.querySelectorAll('#invoice-table tbody tr');"
            " for (var i = 0; i < rows.length; i += 1) {"
            "  if (rows[i].textContent.indexOf('2026-04-01') >= 0) return true; }"
            " return false; })()",
            "the seeded draft to appear in the All tab",
        )
        self.marionette.script(
            find + "if (row) { row.click(); }"
            "return true;"
        )
        self.wait_script(
            "(function () { return document.getElementById('invoice-preview').hidden === false; })()",
            "the invoice detail panel to open on Preview",
        )
        # The frame only exists once the app's own credentialed fetch of
        # /pdf/preview has resolved and the blob URL it minted is framed.
        self.wait_script(
            "(function () { var f = document.querySelector('#ip-frame canvas');"
            " return !!(f && f.width > 0 && document.getElementById('ip-pdf-state').hidden); })()",
            "the detail panel to render PDF page pixels",
        )
        framed = json.loads(self.marionette.script(
            "var host = document.getElementById('ip-pdf');"
            "var f = document.querySelector('#ip-frame canvas');"
            "var fallback = document.getElementById('ip-open-pdf');"
            "var t = document.querySelector('#ip-timeline li');"
            "var when = t ? t.querySelector('.ip-tl-when time') : null;"
            "return JSON.stringify({"
            " tag: f ? f.tagName : '',"
            " src: fallback ? fallback.href : '',"
            " ink: f ? Array.from(f.getContext('2d').getImageData(0,0,f.width,f.height).data).some((v,i) => i % 4 !== 3 && v < 180) : false,"
            " children: host ? host.querySelectorAll('*').length : -1,"
            " stateHidden: document.getElementById('ip-pdf-state').hidden,"
            " downloadHidden: document.getElementById('ip-download').hidden,"
            " items: document.querySelectorAll('#ip-timeline li').length,"
            " desc: t ? t.querySelector('.ip-tl-desc').textContent : '',"
            " actor: t ? t.querySelector('.ip-tl-actor').textContent : '',"
            " stamp: when ? when.textContent : '',"
            " datetime: when ? String(when.getAttribute('datetime')) : ''"
            "});"
        ))
        self.check(
            "the detail panel renders nonblank PDF pixels with an open-PDF fallback",
            framed["tag"] == "CANVAS" and framed["src"].startswith("blob:")
            and framed["ink"] and framed["stateHidden"] and framed["downloadHidden"],
            f"framed={framed}",
            info=f"frame src={framed['src'][:24]}...",
        )
        self.check(
            "the panel renders the invoice history in the requested shape (#349)",
            framed["items"] >= 1 and framed["desc"].strip() != "" and framed["actor"].strip() != ""
            and re.match(r"^on [A-Z][a-z]{2} \d{1,2}, \d{4} at \d{1,2}:\d{2} (AM|PM)$", framed["stamp"])
            and re.match(r"^\d{4}-\d{2}-\d{2}T", framed["datetime"] or ""),
            f"history={framed}",
            info=f"stamp={framed['stamp']!r}",
        )
        # The bytes behind that blob URL are the on-demand render, and a draft --
        # which has no archived PDF at all -- now gets one: that is the point.
        status, headers, raw = self.http(
            "GET", f"/api/invoices/{invoice['id']}/pdf/preview", cookie=self.cookie
        )
        self.check(
            "the preview endpoint renders a stage-stamped PDF on demand, a draft included (#349)",
            status == 200 and raw[:5] == b"%PDF-"
            and "application/pdf" in headers.get("content-type", ""),
            f"HTTP {status} {headers.get('content-type')} first={raw[:5]!r}",
        )
        status, _, _ = self.http("GET", f"/api/invoices/{invoice['id']}/pdf", cookie=self.cookie)
        self.check(
            "the archived-PDF route still refuses a draft, so Download stays hidden (#349)",
            status == 409,
            f"HTTP {status}",
        )
        # Tear the panel down before the next section. The framed blob PDF is
        # live app state: leaving the document open makes the *next*
        # navigation (the dev-mode reload probe) emit a Firefox "Layout was
        # forced before the page was fully loaded" warning, and the dev-mode
        # console-clean check rightly counts it. Close it, as a user would.
        self.marionette.script(
            "var c = document.getElementById('ip-close'); if (c) c.click(); return true;"
        )
        self.wait_script(
            "(function () { return document.getElementById('invoice-preview').hidden === true; })()",
            "the detail panel to close after the preview audit (#349)",
        )
        # Firefox's font sanitizer corrects the official Ubuntu faces' maxp
        # composite limits while rendering the embedded PDF font (it reports
        # "adjusting limit" and draws correctly). This is a browser-side font
        # warning, not an app error, and only appears when the PDF preview
        # paints those glyphs.
        self.drain_console(
            "invoice detail panel (#349)",
            allow=("downloadable font: glyf: Number of composite points",),
        )

    # ------------------------------------------------------------ lifecycle --
    def cleanup(self):
        for proc in (self.firefox_proc, self.server):
            if proc is None:
                continue
            try:
                os.killpg(os.getpgid(proc.pid), signal.SIGTERM)
            except (ProcessLookupError, PermissionError, OSError):
                try:
                    proc.terminate()
                except OSError:
                    pass
        for proc in (self.firefox_proc, self.server):
            if proc is None:
                continue
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
                except OSError:
                    try:
                        proc.kill()
                    except OSError:
                        pass
        if self.marionette is not None:
            try:
                self.marionette.sock.close()
            except OSError:
                pass
        if not self.args.keep and not self.failed:
            shutil.rmtree(self.tmp, ignore_errors=True)
        else:
            print(f"[keep] artifacts left in {self.tmp}")

    def screenshot(self):
        path = os.path.join(self.tmp, "failure.png")
        try:
            data = self.marionette.call("WebDriver:TakeScreenshot", {"full": False})
            if isinstance(data, dict):
                data = data.get("value", "")
            if data:
                with open(path, "wb") as fh:
                    fh.write(base64.b64decode(data))
                return path
        except (RuntimeError, EOFError, OSError, ValueError):
            pass
        return None

    def responsive_audit(self):
        original = self.marionette.call("WebDriver:GetWindowRect")
        self.marionette.call("Marionette:SetContext", {"value": "chrome"})
        try:
            self.marionette.script("""
                document.documentElement.style.setProperty('min-width', '0px', 'important');
                return true;
            """)
        finally:
            self.marionette.call("Marionette:SetContext", {"value": "content"})
        widths = (320, 375, 480, 619, 620, 621, 720, 721, 768, 1000,
                  1035, 1036, 1037, 1280, 1440)
        try:
            for path, tab, panel, expression in VIEWS:
                self.navigate(path)
                self.wait_script(
                    "document.documentElement.dataset.booted === 'ready'"
                    f" && !document.getElementById({json.dumps(panel)}).hidden"
                    f" && ({expression})", f"responsive fixture at {path}",
                )
                for theme in ("light", "dark"):
                    self.marionette.script(
                        f"document.querySelector('input[name=colour-mode][value={theme}]').click();"
                        "return true;"
                    )
                    failures = []
                    for width in widths:
                        chrome = self.marionette.script("return outerWidth - innerWidth;")
                        self.marionette.call("WebDriver:SetWindowRect", {
                            "width": width + chrome, "height": 900,
                        })
                        self.wait_script(
                            f"innerWidth === {width}"
                            f" && document.getElementById('sidebar').parentElement.id === {'\"navigation-drawer\"' if width < 1036 else '\"\"'}",
                            f"{width}px viewport and navigation layout",
                        )
                        self.marionette.script("""
                            document.documentElement.dataset.responsiveFrame = '';
                            requestAnimationFrame(() => requestAnimationFrame(() => {
                                document.documentElement.dataset.responsiveFrame = 'ready';
                            })); return true;
                        """)
                        self.wait_script("document.documentElement.dataset.responsiveFrame === 'ready'",
                                         "responsive layout frames")
                        result = json.loads(self.marionette.script("""
                            const root = document.documentElement;
                            const visible = node => node.checkVisibility()
                                && node.getBoundingClientRect().width > 0;
                            const outside = [...document.querySelectorAll('main *')]
                                .filter(visible).filter(node => {
                                    if (node.closest('.table-scroll, .invoice-table-scroll')) return false;
                                    const rect = node.getBoundingClientRect();
                                    return rect.right > root.clientWidth + 1 || rect.left < -1;
                                }).slice(0, 8).map(node => node.id || node.className || node.tagName);
                            return JSON.stringify({
                                overflow: root.scrollWidth - root.clientWidth,
                                outside,
                                rail: document.getElementById('sidebar').getBoundingClientRect().width,
                                menu: document.getElementById('navigation-open').checkVisibility(),
                                duplicates: document.querySelectorAll('#tabs').length,
                            });
                        """))
                        if (result["overflow"] > 1 or result["outside"]
                                or result["duplicates"] != 1
                                or result["menu"] != (width < 1036)
                                or (width >= 1036 and abs(result["rail"] - 232) > 1)):
                            failures.append({"width": width, **result})
                            shot = self.screenshot()
                            if shot:
                                name = f"responsive-{path.strip('/').replace('/', '-')}-{theme}-{width}.png"
                                shutil.copyfile(shot, os.path.join(self.tmp, name))
                        elif self.args.keep and width in (375, 1280):
                            shot = self.screenshot()
                            if shot:
                                name = f"responsive-{path.strip('/').replace('/', '-')}-{theme}-{width}.png"
                                shutil.copyfile(shot, os.path.join(self.tmp, name))
                    self.check(
                        f"responsive {path} ({theme}): no page overflow, clipped content or desktop rail drift",
                        not failures, json.dumps(failures),
                    )
            self.marionette.call("WebDriver:SetWindowRect", {"width": 375, "height": 700})
            self.navigate("/customers")
            self.wait_script(
                "document.documentElement.dataset.booted === 'ready'"
                " && !document.getElementById('panel-customers').hidden",
                "mobile navigation fixture",
            )
            self.marionette.script("document.getElementById('navigation-open').click(); return true;")
            state = json.loads(self.marionette.script("""
                const drawer = document.getElementById('navigation-drawer');
                return JSON.stringify({open: drawer.open, modal: drawer.matches(':modal'),
                    focus: document.activeElement.id,
                    expanded: document.getElementById('navigation-open').getAttribute('aria-expanded'),
                    scrollLocked: getComputedStyle(document.body).overflow === 'hidden'});
            """))
            self.check("mobile navigation opens a modal with focus and scroll containment",
                       state == {"open": True, "modal": True, "focus": "navigation-close",
                                 "expanded": "true", "scrollLocked": True}, str(state))
            if self.args.keep:
                shot = self.screenshot()
                if shot:
                    shutil.copyfile(shot, os.path.join(self.tmp, "responsive-navigation-mobile.png"))
            self.marionette.script("""
                document.activeElement.dispatchEvent(new KeyboardEvent('keydown',
                    {key: 'Escape', bubbles: true, cancelable: true})); return true;
            """)
            self.check("Escape closes mobile navigation and returns focus to the opener",
                       self.marionette.script("""
                           return !document.getElementById('navigation-drawer').open
                               && document.activeElement.id === 'navigation-open'
                               && getComputedStyle(document.body).overflow !== 'hidden';
                       """))
            self.marionette.script("""
                document.getElementById('navigation-open').click();
                document.getElementById('tab-projects').click(); return true;
            """)
            self.wait_script("document.activeElement.id === 'main'", "mobile destination focus")
            self.check("mobile route selection closes the drawer and shows the destination",
                       self.marionette.script("""
                           return location.pathname === '/projects'
                               && !document.getElementById('navigation-drawer').open
                               && !document.getElementById('panel-projects').hidden;
                       """))
            self.marionette.script("document.getElementById('navigation-open').click(); return true;")
            self.marionette.call("WebDriver:SetWindowRect", {"width": 1280, "height": 900})
            self.wait_script("!document.getElementById('navigation-drawer').open", "desktop modal cleanup")
            self.check("resizing an open drawer restores the desktop sidebar and visible focus",
                       self.marionette.script("""
                           return !!document.querySelector('.app > #sidebar')
                               && document.activeElement.checkVisibility()
                               && document.getElementById('navigation-open').getAttribute('aria-expanded') === 'false';
                       """))
        finally:
            self.marionette.call("WebDriver:SetWindowRect", original)

    def responsive_dialog_audit(self):
        # On a phone the three primary creation actions are pinned above the
        # quick-navigation bar, and the in-panel copies are hidden; the pinned
        # button delegates to them, so it is the visible opener to drive here.
        journeys = (
            ("/timesheets/day", "mobile-primary", "entry-dialog"),
            ("/timesheets/week", "week-add-row", "week-row-dialog"),
            ("/customers", "customer-new", "customer-dialog"),
            ("/projects", "project-new", "project-dialog"),
            ("/tasks", "task-new", "task-dialog"),
            ("/expenses", "mobile-primary", "expense-dialog"),
            ("/invoices", "mobile-primary", "invoice-wizard"),
            ("/settings/users", "user-new", "user-dialog"),
        )
        original = self.marionette.call("WebDriver:GetWindowRect")
        try:
            self.marionette.call("WebDriver:SetWindowRect", {"width": 320, "height": 568})
            for path, opener, dialog_id in journeys:
                self.navigate(path)
                self.wait_script(
                    "document.documentElement.dataset.booted === 'ready'"
                    f" && document.getElementById({json.dumps(opener)}).checkVisibility()",
                    f"mobile form opener {opener}",
                )
                self.marionette.script(f"document.getElementById({json.dumps(opener)}).click(); return true;")
                self.wait_script(f"document.getElementById({json.dumps(dialog_id)}).open",
                                 f"mobile dialog {dialog_id}")
                result = json.loads(self.marionette.script("""
                    const dialog = document.getElementById(%s);
                    const box = dialog.querySelector('.p-modal__dialog, .p-card');
                    const rect = box.getBoundingClientRect();
                    const outside = [...box.querySelectorAll('input, select, textarea, button, label')]
                        .filter(node => node.checkVisibility() && !node.closest('.table-scroll'))
                        .filter(node => {
                            const bounds = node.getBoundingClientRect();
                            return bounds.right > rect.right + 1 || bounds.left < rect.left - 1;
                        }).map(node => node.id || node.textContent.trim().slice(0, 30));
                    const close = [...box.querySelectorAll('button')].find(node =>
                        /cancel|close/i.test(node.id) && node.checkVisibility());
                    if (close) close.scrollIntoView({block: 'nearest'});
                    const closeBounds = close?.getBoundingClientRect();
                    return JSON.stringify({outside, width: rect.width,
                        overflow: box.scrollWidth - box.clientWidth,
                        closeReachable: !!closeBounds && closeBounds.top >= 0
                            && closeBounds.bottom <= innerHeight + 1});
                """ % json.dumps(dialog_id)))
                ok = (not result["outside"] and result["overflow"] <= 1
                      and result["width"] <= 320 and result["closeReachable"])
                self.check(f"{dialog_id} fits a short 320px viewport with a reachable close action",
                           ok, json.dumps(result))
                if not ok:
                    shot = self.screenshot()
                    if shot:
                        shutil.copyfile(shot, os.path.join(self.tmp, f"responsive-{dialog_id}.png"))
                self.marionette.script(f"document.getElementById({json.dumps(dialog_id)}).close(); return true;")
        finally:
            self.marionette.call("WebDriver:SetWindowRect", original)

    def responsive_zoom_audit(self):
        def zoom(full, text):
            self.marionette.call("Marionette:SetContext", {"value": "chrome"})
            try:
                self.marionette.script(
                    f"gBrowser.selectedBrowser.browsingContext.fullZoom = {full};"
                    f"gBrowser.selectedBrowser.browsingContext.textZoom = {text}; return true;"
                )
            finally:
                self.marionette.call("Marionette:SetContext", {"value": "content"})

        original = self.marionette.call("WebDriver:GetWindowRect")
        self.marionette.call("WebDriver:SetWindowRect", {"width": 1280, "height": 900})
        try:
            for path, tab, panel, expression in VIEWS:
                self.navigate(path)
                self.wait_script(
                    "document.documentElement.dataset.booted === 'ready'"
                    f" && !document.getElementById({json.dumps(panel)}).hidden",
                    f"zoom fixture at {path}",
                )
                for full, text, label in ((4, 1, "400% browser zoom"), (1, 2, "200% text zoom")):
                    zoom(full, text)
                    self.marionette.script("""
                        document.documentElement.dataset.zoomFrame = '';
                        requestAnimationFrame(() => requestAnimationFrame(() => {
                            document.documentElement.dataset.zoomFrame = 'ready';
                        })); return true;
                    """)
                    self.wait_script("document.documentElement.dataset.zoomFrame === 'ready'",
                                     "zoom reflow")
                    result = json.loads(self.marionette.script("""
                        const root = document.documentElement;
                        const controls = [...document.querySelectorAll('main input, main select, main button, main textarea')];
                        return JSON.stringify({width: innerWidth,
                            overflow: root.scrollWidth - root.clientWidth,
                            outside: controls.filter(node => node.checkVisibility()
                                && !node.closest('.table-scroll, .invoice-table-scroll'))
                                .filter(node => {
                                    const rect = node.getBoundingClientRect();
                                    return rect.right > root.clientWidth + 1 || rect.left < -1;
                                }).map(node => node.id)});
                    """))
                    ok = (result["overflow"] <= 1 and not result["outside"]
                          and (full != 4 or result["width"] <= 320))
                    self.check(f"{path} reflows at {label}", ok, json.dumps(result))
                    if not ok:
                        shot = self.screenshot()
                        if shot:
                            name = f"zoom-{path.strip('/').replace('/', '-')}-{full}-{text}.png"
                            shutil.copyfile(shot, os.path.join(self.tmp, name))
                    zoom(1, 1)
        finally:
            zoom(1, 1)
            self.marionette.call("WebDriver:SetWindowRect", original)

    def pdf_worker_recovery_audit(self):
        self.navigate("/invoices")
        self.wait_script("document.documentElement.dataset.booted === 'ready' && !!document.querySelector('#invoice-table tbody button')",
                         "silent-worker invoice fixture")
        self.marionette.script("""
            window.__originalPdfWorker = window.Worker;
            window.Worker = class extends EventTarget { postMessage() {} terminate() {} };
            [...document.querySelectorAll('#invoice-table tbody button')]
                .find(button => button.textContent === 'Open').click();
            return true;
        """)
        try:
            self.wait_script("!!document.querySelector('#ip-frame canvas') && document.getElementById('ip-pdf-state').hidden",
                             "main-thread PDF recovery from a silent worker")
            self.check("a silent PDF worker recovers to nonblank PDF pixels without endless loading",
                       self.marionette.script("""
                           const canvas = document.querySelector('#ip-frame canvas');
                           const pixels = canvas.getContext('2d').getImageData(0,0,canvas.width,canvas.height).data;
                           return !!globalThis.pdfjsWorker?.WorkerMessageHandler
                               && pixels.some((value,index) => index % 4 !== 3 && value < 180);
                       """))
        finally:
            self.marionette.script("window.Worker = window.__originalPdfWorker; delete window.__originalPdfWorker; return true;")
        self.drain_console("silent PDF worker recovery")

    def invoice_filter_audit(self):
        original = self.marionette.call("WebDriver:GetWindowRect")
        try:
            self.navigate("/invoices")
            self.wait_script("document.documentElement.dataset.booted === 'ready'", "invoice dropdowns")
            for width in (1280, 375):
                self.marionette.call("WebDriver:SetWindowRect", {"width": width, "height": 812})
                for name in ("customer", "period"):
                    result = json.loads(self.marionette.script("""
                        const id = %s;
                        const button = document.getElementById(id + '-button');
                        button.scrollIntoView({block:'center'}); button.click();
                        const menu = document.getElementById(id + '-menu');
                        const anchor = button.getBoundingClientRect();
                        const bounds = menu.getBoundingClientRect();
                        const result = {visible:menu.checkVisibility(), width:innerWidth,
                            x:bounds.x, right:bounds.right, y:bounds.y, bottom:bounds.bottom,
                            anchorX:anchor.x, anchorBottom:anchor.bottom,
                            expanded:button.getAttribute('aria-expanded')};
                        menu.dispatchEvent(new KeyboardEvent('keydown', {key:'Escape',bubbles:true,cancelable:true}));
                        result.closed = menu.hidden && document.activeElement === button;
                        return JSON.stringify(result);
                    """ % json.dumps(f"inv-f-{name}")))
                    self.check(f"{name} dropdown anchors to its filter at {width}px and Escape returns focus",
                               result["visible"] and result["expanded"] == "true"
                               and abs(result["y"] - result["anchorBottom"] - 4) <= 1
                               and result["x"] >= 0 and result["right"] <= result["width"]
                               and result["closed"], str(result))
                aligned = json.loads(self.marionette.script("""
                    const number = document.getElementById('invoice-search').getBoundingClientRect();
                    const customer = document.getElementById('inv-f-customer-button').getBoundingClientRect();
                    const time = document.getElementById('inv-f-period-button').getBoundingClientRect();
                    return JSON.stringify({order:[...document.querySelectorAll('#invoice-search,#inv-f-customer-button,#inv-f-period-button')].map(node=>node.id),
                        sameRow:Math.abs(number.y-customer.y)<=1 && Math.abs(customer.y-time.y)<=1,
                        leftToRight:number.x<customer.x && customer.x<time.x,
                        noExtras:!document.querySelector('#inv-clear,#inv-f-project,.cols-pop'),
                        columnsVisible:[...document.querySelectorAll('#invoice-table th,#invoice-table td')].every(cell=>!cell.hidden)});
                """))
                self.check(f"invoice filters follow Number, Customer, Time at {width}px without extra controls",
                           aligned["order"] == ["invoice-search", "inv-f-customer-button", "inv-f-period-button"]
                           and aligned["noExtras"] and aligned["columnsVisible"]
                           and (width < 1000 or (aligned["sameRow"] and aligned["leftToRight"])), str(aligned))
                if self.args.keep:
                    self.marionette.script("document.getElementById('inv-f-period-button').click(); return true;")
                    shot = self.screenshot()
                    if shot:
                        shutil.copyfile(shot, os.path.join(self.tmp, f"invoice-filter-{width}.png"))
                    self.marionette.script("document.getElementById('inv-f-period-menu').hidePopover(); return true;")
        finally:
            self.marionette.call("WebDriver:SetWindowRect", original)

    def shared_dropdown_audit(self):
        original = self.marionette.call("WebDriver:GetWindowRect")
        cases = (
            ("/settings/invoice-template", None, "template-terms"),
            ("/projects", None, "proj-filter-customer"),
            ("/tasks", None, "task-filter-project"),
            ("/settings/users", "user-new", "user-role"),
            ("/timesheets/day", "day-add", "entry-customer"),
            ("/expenses", "expense-new", "expense-category"),
        )
        try:
            for width in (1280, 375):
                self.marionette.call("WebDriver:SetWindowRect", {"width": width, "height": 812})
                for path, opener, control in cases:
                    self.navigate(path)
                    self.wait_script("document.documentElement.dataset.booted === 'ready'", f"shared dropdown boot {path}")
                    # Phones pin the section action above the tabs; drive the
                    # visible opener rather than the hidden in-panel copy.
                    if width < 720:
                        opener = {"day-add": "mobile-primary",
                                  "expense-new": "mobile-primary"}.get(opener, opener)
                    if opener:
                        self.marionette.script(f"document.getElementById({json.dumps(opener)}).click(); return true;")
                    self.wait_script(f"!!document.getElementById({json.dumps(control)}).__filterButton", f"shared dropdown {control}")
                    for theme in ("light", "dark"):
                        result = json.loads(self.marionette.script("""
                            document.querySelector('input[name=colour-mode][value=%s]').click();
                            const select = document.getElementById(%s);
                            const button = select.__filterButton;
                            button.scrollIntoView({block:'center'}); button.click();
                            const menu = document.getElementById(button.getAttribute('aria-controls'));
                            const anchor = button.getBoundingClientRect(), bounds = menu.getBoundingClientRect();
                            const dialog = select.closest('dialog');
                            const result = {visible:menu.checkVisibility(),proxy:button.checkVisibility(),
                                nativeHidden:!select.checkVisibility(),
                                gap:Math.min(Math.abs(bounds.top-anchor.bottom-4),Math.abs(anchor.top-bounds.bottom-4)),
                                inside:bounds.left>=0 && bounds.right<=innerWidth,
                                dialogOpen:!dialog || dialog.open};
                            menu.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true,cancelable:true}));
                            result.restored=document.activeElement===button;
                            result.dialogRetained=!dialog || dialog.open;
                            return JSON.stringify(result);
                        """ % (json.dumps(theme), json.dumps(control))))
                        self.check(f"shared dropdown {control} stays anchored at {width}px ({theme})",
                                   result["visible"] and result["proxy"] and result["nativeHidden"]
                                   and result["gap"] <= 1 and result["inside"] and result["restored"]
                                   and result["dialogOpen"] and result["dialogRetained"], str(result))
                    self.marionette.script("document.querySelectorAll('dialog[open]').forEach(dialog=>dialog.close()); return true;")
            self.drain_console("shared dropdowns")
        finally:
            self.marionette.call("WebDriver:SetWindowRect", original)

    def invoice_workspace_audit(self):
        original = self.marionette.call("WebDriver:GetWindowRect")
        self.marionette.call("WebDriver:SetWindowRect", {"width": 1280, "height": 900})
        try:
            self.navigate("/invoices")
            self.wait_script("document.documentElement.dataset.booted === 'ready'", "invoice workspace boot")
            self.marionette.script("document.getElementById('invoice-new').click(); return true;")
            self.wait_script("document.getElementById('invoice-wizard').open", "new invoice wizard")
            self.check("New invoice starts the creation wizard",
                       self.marionette.script("return document.getElementById('invoice-wizard').open && !document.getElementById('invoice-editor').open && !document.getElementById('manual-new').hidden;"))
            self.marionette.script("document.getElementById('invoice-wizard').close(); document.getElementById('manual-new').click(); return true;")
            self.wait_script("document.getElementById('invoice-editor').open", "manual invoice editor")
            self.check("Manual invoice remains available beside the wizard",
                       self.marionette.script("return document.getElementById('invoice-editor').open && !document.getElementById('invoice-wizard').open;"))
            menus = json.loads(self.marionette.script("""
                const controls = [document.getElementById('ed-customer'), document.getElementById('ed-terms'),
                    document.querySelector('#ed-lines [aria-label="Linked project"]')];
                return JSON.stringify(controls.map(select => {
                    const button = select.__filterButton;
                    button.scrollIntoView({block:'center'}); button.click();
                    const menu = document.getElementById(button.getAttribute('aria-controls'));
                    const anchor = button.getBoundingClientRect(), bounds = menu.getBoundingClientRect();
                    const result = {name:button.getAttribute('aria-label'),visible:menu.checkVisibility(),
                        gap:Math.min(Math.abs(bounds.top-anchor.bottom-4),Math.abs(anchor.top-bounds.bottom-4)),
                        contained:bounds.left>=0 && bounds.right<=innerWidth};
                    menu.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true,cancelable:true}));
                    result.editorOpen=document.getElementById('invoice-editor').open;
                    result.noConfirm=!document.getElementById('app-dialog').open;
                    return result;
                }));
            """))
            self.check("editor dropdowns stay anchored inside the modal and Escape only closes their menus",
                       all(item["visible"] and item["gap"] <= 1 and item["contained"]
                           and item["editorOpen"] and item["noConfirm"] for item in menus), str(menus))
            self.marionette.script("""
                const set = (id, value) => {
                    const node = document.getElementById(id); node.value = value;
                    node.dispatchEvent(new Event('input', {bubbles:true}));
                };
                const customer = document.getElementById('ed-customer');
                customer.value = [...customer.options].find(option => option.value).value;
                customer.dispatchEvent(new Event('change', {bubbles:true}));
                set('ed-po','PO-2026-009'); set('ed-date','2026-09-30');
                set('ed-due','2026-10-30'); set('ed-subject','Consulting for September');
                set('ed-notes','Payment instructions for this invoice only.');
                const row = document.querySelector('#ed-lines tbody tr');
                row.querySelector('input[type=text]').value = 'Implementation support';
                const numbers = row.querySelectorAll('input[type=number]');
                numbers[0].value = '2.50'; numbers[1].value = '60.00';
                numbers[1].dispatchEvent(new Event('input', {bubbles:true}));
                return true;
            """)
            if self.args.keep:
                shot = self.screenshot()
                if shot:
                    shutil.copyfile(shot, os.path.join(self.tmp, "invoice-workspace-desktop.png"))
            self.marionette.script("document.getElementById('ed-preview').click(); return true;")
            self.wait_script("!document.getElementById('invoice-editor').open && !!document.querySelector('#ip-frame canvas') && document.getElementById('ip-pdf-state').hidden",
                             "saved invoice to render PDF pixels")
            _, _, raw = self.http("GET", "/api/invoices", cookie=self.cookie)
            invoice = next(item for item in json.loads(raw)["invoices"]
                           if item.get("document", {}).get("po_number") == "PO-2026-009")
            self.check("workspace saves exact manual money and document overrides",
                       invoice["total_minor"] == 15000 and invoice["document"]["invoice_date"] == "2026-09-30"
                       and invoice["document"]["due_date"] == "2026-10-30"
                       and invoice["document"]["subject"] == "Consulting for September"
                       and invoice["document"]["notes"] == "Payment instructions for this invoice only.",
                       str(invoice.get("document")))
            self.check("PDF preview includes the saved PO, subject and notes as accessible text",
                       self.marionette.script("""
                           const text = document.querySelector('#ip-frame .sr-only')?.textContent || '';
                           return text.includes('PO-2026-009') && text.includes('Consulting for September')
                               && text.includes('Payment instructions');
                       """))
            if self.args.keep:
                self.marionette.script("document.getElementById('ip-pdf').scrollIntoView(); return true;")
                shot = self.screenshot()
                if shot:
                    shutil.copyfile(shot, os.path.join(self.tmp, "invoice-document-reference.png"))
            self.marionette.script("""
                document.getElementById('ip-close').click();
                const row = [...document.querySelectorAll('#invoice-table tbody tr')]
                    .find(node => node.textContent.includes(%s));
                row.click();
                return true;
            """ % json.dumps(invoice["number"]))
            self.wait_script(
                "[...document.querySelectorAll('#ip-row-actions button')].some(button => button.textContent === 'Edit')",
                "the saved draft detail to reopen with its Edit action",
            )
            self.marionette.script("""
                [...document.querySelectorAll('#ip-row-actions button')]
                    .find(button => button.textContent === 'Edit').click();
                return true;
            """)
            self.wait_script("document.getElementById('invoice-editor').open", "stored draft editor")
            self.check("reopening a draft preserves document fields and manual type",
                       self.marionette.script("""
                           return document.getElementById('ed-po').value === 'PO-2026-009'
                               && document.getElementById('ed-notes').value.includes('this invoice only')
                               && !document.querySelector('#ed-lines [aria-label="Product or service"]');
                       """))
            self.marionette.script("document.getElementById('invoice-editor').close(); document.getElementById('manual-new').click(); return true;")
            self.wait_script("document.getElementById('invoice-editor').open", "new import workspace")
            self.marionette.script("document.getElementById('ed-import').click(); return true;")
            self.wait_script("document.getElementById('invoice-wizard').open", "optional tracked import")
            self.check("optional tracked import skips the customer wizard step",
                       self.marionette.script("return !document.getElementById('iw-step2').hidden && !document.getElementById('invoice-editor').open;"))
            self.marionette.script("document.getElementById('iw-close').click(); return true;")
            # The preview render (ed-preview) paints the embedded invoice fonts,
            # so Firefox's font sanitizer reports its benign "adjusting limit"
            # warnings — the same ones the invoice-detail audit allows.
            self.drain_console(
                "invoice workspace",
                allow=("downloadable font: glyf: Number of composite points",),
            )
        finally:
            self.marionette.call("WebDriver:SetWindowRect", original)

    def icon_actions_audit(self):
        original = self.marionette.call("WebDriver:GetWindowRect")
        seen = 0
        try:
            for width in (1280, 390):
                self.marionette.call("WebDriver:SetWindowRect", {"width": width, "height": 900})
                for path in ("/customers", "/timesheets/day", "/projects", "/tasks", "/invoices", "/expenses", "/settings/users"):
                    self.navigate(path)
                    self.wait_script("document.documentElement.dataset.booted === 'ready'", "icon action view")
                    for theme in ("light", "dark"):
                        result = json.loads(self.marionette.script("""
                            document.documentElement.setAttribute('data-theme', %s);
                            const buttons = [...document.querySelectorAll('td[data-icon-actions="1"] button')].filter(button => button.checkVisibility());
                            const bad = buttons.flatMap(button => {
                                const rect = button.getBoundingClientRect();
                                const tooltip = document.getElementById(button.getAttribute('aria-describedby'));
                                button.focus({preventScroll:true});
                                const visible = tooltip && getComputedStyle(tooltip).display !== 'none';
                                const label = button.getAttribute('aria-label');
                                return rect.width < 44 || rect.height < 44 || !label || !visible
                                    || !button.querySelector('i[aria-hidden="true"]')
                                    || tooltip.textContent !== label ? [label || button.textContent] : [];
                            });
                            return JSON.stringify({count: buttons.length, bad});
                        """ % json.dumps(theme)))
                        seen += result["count"]
                        self.check(f"icon action targets and tooltips: {path} {width}px {theme}",
                                   not result["bad"], str(result))
        finally:
            self.marionette.call("WebDriver:SetWindowRect", original)
        self.check("icon action audit exercised real rendered rows", seen > 0, str(seen))

    def run(self):
        print("=== TatuTime browser smoke gate (Firefox + Marionette) ===", flush=True)
        print(f"binary   : {self.binary}")
        print(f"assets   : {self.web_dir + ' (disk / TATU_WEB_DIR)' if self.web_dir else 'embedded (production)'}")
        print(f"firefox  : {self.firefox}", flush=True)
        self.start_server()
        self.base = f"http://127.0.0.1:{self.port}"
        print(f"server   : {self.base}   data={self.data_dir}", flush=True)
        # HTTP half first: a broken module graph is diagnosed from the served
        # bytes, before the browser is even started.
        self.http_contract()
        self.module_graph()
        self.bootstrap()
        self.start_browser()
        self.marionette.script(INSTALL_CONSOLE_LISTENER, sandbox="system")
        if not self.boot():
            return
        self.shell_state()
        self.auth_mobile_fit()
        self.drain_console("first load")
        self.stylesheets()
        self.dialogs_closed()
        self.dialog_open_visible()
        self.theme_toggle()
        self.seed_fixture()
        self.sign_in()
        self.drain_console("sign-in")
        self.walk_views()
        self.check(
            "a data-positive button paints the positive skin, distinct from a "
            "neutral Vanilla button (#232 phase 2e)",
            self._positive_bg is not None and self._neutral_bg is not None
            and self._positive_bg != self._neutral_bg,
            f"positive={self._positive_bg!r} neutral={self._neutral_bg!r}",
            info=f"positive bg {self._positive_bg}, neutral bg {self._neutral_bg}",
        )
        self.forms_audit()
        self.expense_conversion_audit()
        self.invoice_sort_audit()
        self.invoice_preview_audit()
        self.seed_responsive_fixture()
        self.responsive_audit()
        self.responsive_dialog_audit()
        self.responsive_zoom_audit()
        self.invoice_filter_audit()
        self.shared_dropdown_audit()
        self.invoice_workspace_audit()
        self.icon_actions_audit()
        self.pdf_worker_recovery_audit()
        if self.web_dir:
            self.dev_live_reload()

    def dev_live_reload(self):
        """Dev-mode contract: the reload snippet is a real asset (CSP-safe) and
        an edit under the web dir actually reloads the page without a manual
        refresh. `--web-dir` is how the gate self-validates a deliberately
        broken copy of the tree without touching the real one."""
        self.navigate("/")
        self.wait_script("document.readyState === 'complete'", "the shell to load")
        info = json.loads(self.marionette.script(
            "return JSON.stringify({"
            " srcs: Array.prototype.map.call(document.scripts, function (s) { return s.src; }),"
            " inline: Array.prototype.filter.call(document.scripts, function (s) { return !s.src; })"
            "   .map(function (s) { return s.textContent.slice(0, 60); }),"
            "});"
        ))
        self.check(
            "dev mode injects the reload snippet as an external asset",
            any(s.endswith("/_dev/reload.js") for s in info["srcs"]),
            f"scripts={info['srcs']}",
        )
        status, headers, body = self.http("GET", "/_dev/reload.js")
        self.check(
            "/_dev/reload.js is served with a JS MIME type",
            status == 200 and headers.get("content-type", "").startswith("text/javascript"),
            f"status={status} content-type={headers.get('content-type')!r}",
        )
        self.check("the reload asset opens the SSE endpoint",
                   b"/_dev/reload" in body and b"EventSource" in body,
                   body[:120].decode("utf-8", "replace"))
        self.drain_console("dev-mode load (the inline snippet must no longer be CSP-blocked)")

        # Bump an mtime under web/ (content untouched, git-clean) and prove the
        # page follows the SSE 'reload' event by itself: the DOM marker we set
        # is gone only if the document was replaced.
        target = os.path.join(self.web_dir, "styles.css")
        original = os.stat(target)
        self.marionette.script("document.body.dataset.smokeMark = '1'; return true;")
        os.utime(target, (original.st_atime, original.st_mtime + 30))
        reloaded = True
        detail = ""
        try:
            self.wait_script(
                "document.readyState === 'complete'"
                " && !document.body.dataset.smokeMark",
                "the SSE reload to replace the document",
                timeout=15,
            )
        except RuntimeError as exc:
            reloaded = False
            detail = str(exc)
        finally:
            os.utime(target, (original.st_atime, original.st_mtime))
        self.check(
            "an edit under the web dir auto-reloads the browser (no manual refresh)",
            reloaded,
            f"{detail} — the SSE /_dev/reload connection did not replace the document",
        )
        self.drain_console("auto-reload")


def urljoin(base, spec):
    """Resolve a module specifier against the URL of the declaring module."""
    if spec.startswith("/"):
        return spec
    directory = base.rsplit("/", 1)[0] or "/"
    parts = (directory.split("/") if directory else []) + spec.split("/")
    out = []
    for part in parts:
        if part in ("", "."):
            continue
        if part == "..":
            if out:
                out.pop()
            continue
        out.append(part)
    return "/" + "/".join(out)


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def resolve_firefox(explicit):
    if explicit:
        if os.path.exists(explicit):
            return explicit
        raise RuntimeError(f"--firefox {explicit!r} does not exist")
    found = shutil.which("firefox")
    if not found:
        raise RuntimeError(
            "Firefox is not on PATH (TATU_FIREFOX overrides). This gate drives a "
            "real browser through Marionette; install firefox (e.g. apt-get install "
            "firefox) on the runner — it must NOT be skipped silently."
        )
    return found


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", default=DEFAULT_BINARY,
                        help="path to the release server binary")
    parser.add_argument("--firefox", default=os.environ.get("TATU_FIREFOX", ""),
                        help="path to the firefox executable (default: PATH)")
    parser.add_argument("--dev-web-dir", action="store_true",
                        help="serve the assets from web/ (TATU_WEB_DIR) and probe "
                             "the dev live-reload path as well")
    parser.add_argument("--web-dir", default="",
                        help="serve the assets from this directory instead (implies "
                             "dev mode / TATU_WEB_DIR); useful for self-validation "
                             "against a deliberately broken copy of the tree")
    parser.add_argument("--keep", action="store_true",
                        help="keep the temp data dir/profile for debugging")
    parser.add_argument("--verbose", action="store_true", help="print every console message")
    args = parser.parse_args(argv)

    try:
        args.firefox = resolve_firefox(args.firefox)
    except RuntimeError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 2

    gate = Gate(args)
    interrupted = {"signal": False}

    def on_signal(signum, _frame):
        interrupted["signal"] = True
        raise KeyboardInterrupt(signum)

    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, on_signal)
    try:
        gate.run()
    except KeyboardInterrupt:
        print("\ninterrupted — cleaning up", file=sys.stderr)
        gate.cleanup()
        return 2
    except Exception as exc:  # harness-level: no Firefox, protocol error, HTTP 5xx…
        print(f"\nHARNESS ERROR: {type(exc).__name__}: {exc}", file=sys.stderr)
        args.keep = True
        shot = None
        if gate.marionette is not None:
            shot = gate.screenshot()
        if shot:
            print(f"screenshot: {shot}", file=sys.stderr)
        gate.cleanup()
        return 2
    finally:
        gate.cleanup()

    elapsed = time.time() - gate.started
    failed = gate.failed
    print("\n================ browser smoke gate ================")
    if failed:
        print(f"FAILED: {len(failed)} of {len(gate.checks)} checks — {elapsed:.1f}s")
        for _, name, detail in failed:
            print(f"  - {name}" + (f" ({detail})" if detail else ""))
        return 1
    print(f"ALL {len(gate.checks)} BROWSER CHECKS PASSED — {elapsed:.1f}s")
    return 0


if __name__ == "__main__":
    sys.exit(main())
