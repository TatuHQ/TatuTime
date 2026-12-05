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
| `bulk_mail_daily_limit` / `TATU_BULK_MAIL_DAILY_LIMIT` | `200` | Maximum reminder emails per server-local day across all kinds. |
| `bulk_mail_cooldown_hours` / `TATU_BULK_MAIL_COOLDOWN_HOURS` | `12` | Hours before the same recipient can receive another reminder (`0` disables). |
| `bulk_mail_dry_run` / `TATU_BULK_MAIL_DRY_RUN` | `false` | Log what would be sent without sending or counting it. |

## Safety

Bulk mail is opt-in and deduplicated: timesheet reminders are per-user and
default off, invoice reminders and month-end reminders are operator-enabled,
and each run sends at most one message per recipient. Every automated reminder
also passes a shared guard:

- **Daily budget** — `bulk_mail_daily_limit` (default 200) caps all reminder
  emails per server-local day; once reached, further sends are skipped and
  logged.
- **Per-recipient cooldown** — `bulk_mail_cooldown_hours` (default 12; `0`
  disables) skips an address that received any reminder within the window, so a
  bug cannot burst the same recipient.
- **Dry-run** — `bulk_mail_dry_run` (default off) logs what would be sent
  without sending or counting it.

The guard's state is `<data>/bulk_mail.json` (local date, send count, and the
last-sent time per recipient). A skipped send is retried on the next hourly tick
while the reminder is still due (a timesheet reminder until the day ends, a
month-end reminder within its six-hour window); a dry-run or a skip never
updates the per-user/month state. Successful and failed sends are written to the
audit log (recipient + kind + outcome, never a body or a secret).

## Deliverability

The app sends through the SMTP relay configured in *Settings → Email*; the
relay and the domain are the operator's responsibility. To keep reminders out of
spam folders and protect the domain's reputation:

- Send through a submission account you control — never an open relay — and
  keep its credentials in the vault or environment.
- Publish **SPF** for the sending domain (including the relay), **DKIM**-sign
  with the relay's selector, and a **DMARC** policy (start at `p=none`, then
  move to quarantine/reject once aligned mail passes).
- Prefer a **dedicated subdomain** (for example `time.example.com`) so reminder
  reputation is isolated from human mail.
- Keep `bulk_mail_daily_limit` modest for your volume and watch the relay's
  bounce and complaint reports. The app records failures but does not process
  bounces (it has no IMAP reader).
