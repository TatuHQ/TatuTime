# TatuTime documentation

Human documentation for operators, administrators and developers. Start with the
guide that matches what you are trying to do.

## Design decisions

- [Design decisions and invariants](design-decisions.md) — the normative register
  (D1–D39) every change preserves: architecture, data, API, security, code
  standards and change discipline.
- [Working with a model](model-playbook.md) — read order, non-negotiables,
  verification protocol and the failure modes to check before trusting output.

## Getting started

- [Getting started](getting-started.md) — what TatuTime does, first run, roles,
  the GUI map and your first timesheet/invoice.

## Configuration

- [Configuration](configuration.md) — every environment variable and
  `config.json` key, precedence, secret-file recipes and the credential vault.

## Operations

- [Operations](operations.md) — upgrades, backup and restore, bind mounts,
  container hardening, health, logs and the scheduler.
- [Unraid runbook](../deploy/unraid/README.md) — the canonical Unraid template
  and step-by-step runbook.

## Security

- [Security](security.md) — sessions, passwords, roles, SSO, the credential
  vault, audit logging, rate limiting and record locks.

## Storage and retention

- [Storage and retention](storage-and-retention.md) — the data layout, money and
  time invariants, invoice permanence and entry archival.

## API

- [API](api.md) — the `/api` mount, the OpenAPI contract, GUI routes, status
  conventions and pagination.

## Invoicing and expenses

- [Invoicing and expenses](invoicing-and-expenses.md) — the invoice lifecycle,
  expenses, claims, retainers, catalog, templates and accounting sync.
- [Harvest import status](harvest-import.md) — CSV/ZIP intake, protected
  financial history and remaining import workflow milestones.

## Notifications

- [Reminders](reminders.md) — per-user timesheet reminders, overdue-invoice
  reminders, the schedule and link settings, and the opt-in switches.

## Testing

- [Testing](testing.md) — unit, contract, GUI and browser suites, plus CI gates.

## Development

- [Development](development.md) — local workflow, live reload, contribution and
  release process, repository layout and licence.
- [Store access in async handlers](store-access.md) — **the standard** for
  `app.store` calls in async code: what must use `store_blocking`, examples,
  migration steps and enforcement.

## User management

- [User management](user-management.md) — accounts, roles, passwords and SSO
  provisioning.

## UI design record

- [Ubuntu/Vanilla design record](ubuntu-design.md) — the design rationale and
  component backlog for the current GUI.

## UI migration tracker (historical)

- [Ubuntu/Vanilla migration plan](ubuntu-migration-plan.md) — the page-by-page
  tracker kept as a historical record.

## Architecture decision records

- [Architecture decision records](architecture/README.md) — ADR index with
  status labels.

## Code style

- [Code style](coding-style.md) — the Rust documentation and style bar.
- [Frontend code standard](frontend-standards.md) — the normative GUI code
  standard: modules, DOM helpers, API access, state/races, dialogs, accessibility,
  modern JavaScript, tests and the no-visual-change rule.

## Historical reviews (frozen)

- [Review archives](reviews/README.md) — point-in-time reviews kept for the
  record and deliberately not updated.

---

Last verified against TatuTime 0.2.45.
