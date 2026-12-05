# Reminders

TatuTime sends reminder email through the transport configured in
*Settings → Email*. With no SMTP host the transport reports `disabled`: the
job still runs, logs what it would send, and sends nothing.

## Timesheet reminders (per user)

Each user chooses their own schedule in the account menu (**Reminders**), or by
opening the link in a reminder email (`/timesheets/week#reminders`).

| Choice | When it fires |
| --- | --- |
| **Off** (default) | never |
| **Daily** | Monday to Friday, if the user has no entries that day |
| **Weekly** | on the chosen weekday, if the user has no entries in that week (Monday–Sunday) |

- Sent at `reminder_hour` (`TATU_REMINDER_HOUR`, default **16** = 4:00pm) in the
  **server's local time zone**.
- At most one email per user per day; the last sent date is kept in
  `<data>/timesheet_reminders.json`, so a restart or a second tick cannot
  resend.
- Links are absolute and require `public_url` (`TATU_PUBLIC_URL`). Without it
  the timesheet reminder is skipped (the job logs nothing user-visible).
- The email greets the user by first name and signs with the organisation name.

### The email

```text
Emanuele,

It's time to track time.

This is your reminder that you haven't tracked time today.

Track time: https://time.example.com/timesheets/day

TatuTime will remind you when you haven't tracked time by 4:00pm on Mondays, Tuesdays, Wednesdays, Thursdays, and Fridays. Update: https://time.example.com/timesheets/week#reminders
```

Weekly mode says "this week" and names the chosen day (for example
"on Fridays"). The `Update` link opens the Reminders dialog directly.

## Overdue invoice reminders

Already-present customer mail, now **opt-in**:

- `invoice_reminders_enabled` (`TATU_INVOICE_REMINDERS_ENABLED`, default
  **off**) must be enabled in *Settings → Configuration* or `config.json`.
- `reminder_days` (`TATU_REMINDER_DAYS`, default 7) is the minimum interval
  between reminders for the same invoice.
- The job chases issued/partly-paid balances past `due_date`, emails the
  customer's billing contact with the archived PDF, and records the last
  reminded date per invoice.
- The switch is read on every run, so it can be stopped without a restart.

## Month-end reminder (admins)

On the **last Monday–Friday of the month** (a weekend month-end falls back to
the preceding Friday), at `reminder_hour` in the server's local time zone, every
active **admin** gets an email to close the month. It sends on the first hourly
tick within six hours of that hour, so a restart much later does not send a
late-night reminder.

- Opt-in: `month_end_reminders_enabled` (`TATU_MONTH_END_REMINDERS_ENABLED`,
  default **off**).
- One attempt per admin per month; the month is kept in
  `<data>/month_end_reminders.json`. A failed send is audited and is not retried
  until the next month (the operator sees the failure in the log/audit).
- Links use `public_url`; without it, or if it is not an absolute `http(s)` URL,
  the job logs and skips.
- The body names the month and links to the invoices register.

## Settings

| Key / variable | Default | Meaning |
| --- | --- | --- |
| `public_url` / `TATU_PUBLIC_URL` | unset | Externally reachable base URL for links (for example `https://time.example.com`). Unset disables timesheet reminders. |
| `reminder_hour` / `TATU_REMINDER_HOUR` | `16` | Server-local hour (0–23) at which reminders are sent. |
| `invoice_reminders_enabled` / `TATU_INVOICE_REMINDERS_ENABLED` | `false` | Enable overdue-invoice reminders. |
| `reminder_days` / `TATU_REMINDER_DAYS` | `7` | Days between overdue-invoice reminders. |
| `month_end_reminders_enabled` / `TATU_MONTH_END_REMINDERS_ENABLED` | `false` | Email admins on the last working day of the month. |

## Safety

Bulk mail is opt-in and deduplicated: timesheet reminders are per-user and
default off, invoice reminders are operator-enabled, and each run sends at most
one message per recipient. Successful and failed sends are written to the audit
log (recipient + kind + outcome, never a body or a secret). The broader SMTP
anti-abuse policy is tracked in #551.
